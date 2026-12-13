//! Bot turn queue, worker lifecycle, `TurnMode` dispatch, `stop_and_wait`, usage accounting,
//! and Claude Code process driving.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use anyhow::anyhow;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, watch, Notify};

use crate::computer::find_claude;
use crate::db::Message;
use crate::persona::{cache_ms, obot_note, persona_used, retry_prompt, take_stuck_note, with_time, STUCK_NOTE};
use crate::routine_run::{run_routine, take_side_news, RoutineRun, SIDE_SESSION};
use crate::runner_sandbox::{build_command, interrupt, stdin_message, STUCK_MS};
use crate::runner_status::add_error;
use crate::runner_turn::{resume_failed, End, Turn};
use crate::state::{Job, RoutineJob, RunHandle, Shared};
use crate::util::{now_ms, truncate_chars};

pub use crate::persona::from_device_key;
pub use crate::routine_run::ROUTINE_LAST;
pub use crate::runner_status::{
    activity_for, add_event, add_simple, chat_model, model_label, new_usage, record_usage,
    restore_activity, routine_model, set_activity, usage_json, Code, Failure,
};
pub(crate) use crate::runner_status::show_reply;
pub use crate::runner_turn::tool_summary;

/// Explicit turn mode replacing the old boolean flags (`side`, `tidy`, `from_user`, `group`).
#[derive(Clone)]
pub(crate) enum TurnMode {
    Main { from_user: bool },
    Group { group_id: String },
    Routine(Arc<RoutineRun>),
    IdleCompact,
}

impl TurnMode {
    pub(crate) fn group_id(&self) -> Option<&str> {
        match self {
            Self::Group { group_id } => Some(group_id.as_str()),
            _ => None,
        }
    }

    pub(crate) fn is_routine(&self) -> bool {
        matches!(self, Self::Routine(_))
    }

    pub(crate) fn is_idle_compact(&self) -> bool {
        matches!(self, Self::IdleCompact)
    }

    pub(crate) fn is_from_user(&self) -> bool {
        matches!(self, Self::Main { from_user: true })
    }

    pub(crate) fn routine(&self) -> Option<&Arc<RoutineRun>> {
        match self {
            Self::Routine(rt) => Some(rt),
            _ => None,
        }
    }

    pub(crate) fn chat_id<'a>(&'a self, bot_id: &'a str) -> &'a str {
        self.group_id().unwrap_or(bot_id)
    }
}

// ---------------------------------------------------------------- run completion watch

type RunWatchMap = HashMap<(usize, String), watch::Receiver<bool>>;

static RUN_DONE: LazyLock<std::sync::Mutex<RunWatchMap>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

fn run_key(state: &Shared, bot_id: &str) -> (usize, String) {
    (Arc::as_ptr(state) as usize, bot_id.to_string())
}

struct RunDoneGuard {
    key: (usize, String),
    tx: watch::Sender<bool>,
}

impl RunDoneGuard {
    fn register(state: &Shared, bot_id: &str) -> Self {
        let key = run_key(state, bot_id);
        let (tx, rx) = watch::channel(false);
        RUN_DONE.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone(), rx);
        Self { key, tx }
    }
}

impl Drop for RunDoneGuard {
    fn drop(&mut self) {
        let _ = self.tx.send(true);
        let mut map = RUN_DONE.lock().unwrap_or_else(|e| e.into_inner());
        if map.get(&self.key).is_some_and(|rx| *rx.borrow()) {
            map.remove(&self.key);
        }
    }
}

/// Stop any running turn for `bot_id` and wait until its worker has finished cleaning up.
pub async fn stop_and_wait(state: &Shared, bot_id: &str) {
    let rx = RUN_DONE.lock().unwrap_or_else(|e| e.into_inner()).get(&run_key(state, bot_id)).cloned();
    stop(state, bot_id).await;
    if let Some(mut rx) = rx {
        let _ = tokio::time::timeout(Duration::from_secs(15), rx.wait_for(|done| *done)).await;
    }
}

// ---------------------------------------------------------------- queue

pub async fn enqueue(state: &Shared, bot_id: &str, prompt: String) {
    push(state, bot_id, prompt, None, None, false, false, None).await;
}

pub async fn enqueue_routine(state: &Shared, bot_id: &str, routine_id: &str, test: bool) {
    push(state, bot_id, String::new(), None, None, false, true, Some(RoutineJob { id: routine_id.to_string(), test })).await;
}

pub async fn enqueue_reply(state: &Shared, m: &Message, prompt: String) {
    match m.meta.get("speaker").and_then(Value::as_str) {
        Some(bot) => push(state, bot, prompt, None, Some(m.bot_id.clone()), false, false, None).await,
        None => push(state, &m.bot_id, prompt, None, None, false, false, None).await,
    };
}

pub async fn enqueue_group(state: &Shared, bot_id: &str, group_id: &str, winding_down: bool) {
    push(state, bot_id, String::new(), None, Some(group_id.to_string()), winding_down, false, None).await;
}

pub async fn enqueue_user(state: &Shared, bot_id: &str, prompt: String, msg_id: &str) -> bool {
    push(state, bot_id, prompt, Some(msg_id.to_string()), None, false, false, None).await
}

type WorkerStart = (Shared, String, mpsc::UnboundedReceiver<Job>);
static SPAWNER: std::sync::OnceLock<mpsc::UnboundedSender<WorkerStart>> = std::sync::OnceLock::new();

pub fn start_workers() {
    SPAWNER.get_or_init(|| {
        let (tx, mut rx) = mpsc::unbounded_channel::<WorkerStart>();
        tokio::spawn(async move {
            while let Some((state, bot_id, jobs)) = rx.recv().await {
                tokio::spawn(worker(state, bot_id, jobs));
            }
        });
        tx
    });
}

#[allow(clippy::too_many_arguments)]
async fn push(
    state: &Shared,
    bot_id: &str,
    prompt: String,
    user_msg: Option<String>,
    group: Option<String>,
    winding_down: bool,
    side: bool,
    routine: Option<RoutineJob>,
) -> bool {
    if state.db.get_bot(bot_id).ok().flatten().is_some_and(|b| b.is_group()) {
        tracing::warn!("ignored a turn queued for group chat {bot_id}");
        return false;
    }
    let finishing = state.finishing.lock().map(|f| f.contains(bot_id)).unwrap_or(false);
    let busy = state.runs.lock().await.contains_key(bot_id) && !finishing;
    let mut queues = state.queues.lock().await;
    let needs_worker = queues.get(bot_id).is_none_or(|tx| tx.is_closed());
    if needs_worker {
        let (tx, rx) = mpsc::unbounded_channel();
        queues.insert(bot_id.to_string(), tx);
        match SPAWNER.get() {
            Some(s) => {
                let _ = s.send((state.clone(), bot_id.to_string(), rx));
            }
            None => tracing::error!("Bot queues aren't running (start_workers wasn't called)"),
        }
    }
    if let Some(tx) = queues.get(bot_id) {
        if let (true, Some(id)) = (busy, user_msg.as_deref()) {
            mark_queued(state, id, true, false);
        }
        let _ = tx.send(Job { prompt, user_msg, while_busy: busy, group, winding_down, side, routine });
    }
    busy
}

fn mark_queued(state: &Shared, msg_id: &str, queued: bool, dropped: bool) {
    if let Ok(Some(mut m)) = state.db.get_message(msg_id) {
        if !m.meta.is_object() {
            m.meta = json!({});
        }
        m.meta["queued"] = json!(queued);
        if dropped {
            m.meta["not_sent"] = json!(true);
        }
        let _ = state.db.upsert_message(&m);
        state.emit_message(false, &m);
    }
}

fn split_turn(jobs: Vec<Job>) -> (Vec<Job>, Vec<Job>) {
    let mut jobs = jobs.into_iter();
    let Some(first) = jobs.next() else { return (vec![], vec![]) };
    let alone = first.routine.is_some();
    let (group, side) = (first.group.clone(), first.side);
    let (mut now, mut later) = (vec![first], vec![]);
    for j in jobs {
        if !alone && j.routine.is_none() && j.group == group && j.side == side {
            now.push(j);
        } else {
            later.push(j);
        }
    }
    (now, later)
}

fn merge(jobs: &[Job], steered: bool) -> String {
    let mut out = String::new();
    let mut said_busy = false;
    for j in jobs {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        if j.user_msg.is_some() && (j.while_busy || steered) && !said_busy {
            out.push_str(&obot_note(if steered {
                "The user sent this while you were working (with \"Send now\", or while a card of yours waited \
                 for their answer), so your previous turn was stopped partway. A card that was waiting was skipped, not \
                 answered: ask again only if it still matters. Take this message into account, then finish whatever still \
                 matters from before."
            } else {
                "The user sent this while you were working on the previous request."
            }));
            said_busy = true;
        }
        out.push_str(&j.prompt);
    }
    out
}

const LAST_PROMPT: &str = "last_prompt:";
const LAST_ROUTINE: &str = "last_routine:";
const CONTEXT: &str = "context:";
const IDLE_SUMMARY_GROWTH: u64 = 30_000;
const USUAL_START: u64 = 45_000;
const IDLE_SUMMARY_LEAD_MS: i64 = 75_000;
const IDLE_SUMMARY_LATEST_MS: i64 = 30_000;

fn saved_context(state: &Shared, bot_id: &str) -> (u64, i64, u64) {
    let saved = state.db.kv_get(&format!("{CONTEXT}{bot_id}")).unwrap_or_default();
    let mut parts = saved.split(' ');
    let mut next = || parts.next().unwrap_or("");
    (next().parse().unwrap_or(0), next().parse().unwrap_or(0), next().parse().unwrap_or(0))
}

fn idle_summary_in(size: u64, start: u64, asked: i64, now: i64, cache_ms: i64) -> Option<i64> {
    let start = if start == 0 { USUAL_START } else { start };
    let ends = asked + cache_ms;
    (size >= start + IDLE_SUMMARY_GROWTH && now <= ends - IDLE_SUMMARY_LATEST_MS)
        .then(|| (ends - IDLE_SUMMARY_LEAD_MS - now).max(0))
}

async fn idle_summary_due(state: &Shared, bot_id: &str) {
    let (size, asked, start) = saved_context(state, bot_id);
    let has_conversation = state.db.get_bot(bot_id).ok().flatten().is_some_and(|b| !b.session_id.is_empty());
    let cache = cache_ms(&*state.config.read().await);
    let wait = idle_summary_in(size, start, asked, now_ms(), cache).filter(|_| has_conversation);
    match wait {
        Some(ms) => tokio::time::sleep(Duration::from_millis(ms as u64)).await,
        None => std::future::pending().await,
    }
}

async fn summarize_idle(state: &Shared, bot_id: &str, rx: &mut mpsc::UnboundedReceiver<Job>) -> Vec<Job> {
    let stop = Arc::new(Notify::new());
    let steer = Arc::new(AtomicBool::new(false));
    let _done_guard = RunDoneGuard::register(state, bot_id);
    state.finishing.lock().unwrap_or_else(|e| e.into_inner()).insert(bot_id.to_string());
    state.runs.lock().await.insert(bot_id.to_string(), RunHandle { stop: stop.clone(), steer: steer.clone() });
    let mut arrived = vec![];
    {
        let run = drive(
            state,
            bot_id,
            TurnMode::IdleCompact,
            "/compact",
            stop.clone(),
            Arc::new(AtomicBool::new(false)),
            steer,
            true,
        );
        tokio::pin!(run);
        loop {
            tokio::select! {
                done = &mut run => {
                    if let Err(e) = done {
                        tracing::warn!("bot {bot_id}: the idle summary didn't run: {e}");
                    }
                    break;
                }
                job = rx.recv() => {
                    let for_main = job.as_ref().is_none_or(|j| j.group.is_none() && !j.side);
                    arrived.extend(job);
                    if for_main {
                        stop.notify_one();
                        let _ = (&mut run).await;
                        break;
                    }
                }
            }
        }
    }
    state.runs.lock().await.remove(bot_id);
    state.finishing.lock().unwrap_or_else(|e| e.into_inner()).remove(bot_id);
    arrived
}

async fn worker(state: Shared, bot_id: String, mut rx: mpsc::UnboundedReceiver<Job>) {
    let mut steered = false;
    let mut carry: Vec<Job> = vec![];
    loop {
        let mut jobs = std::mem::take(&mut carry);
        if jobs.is_empty() {
            tokio::select! {
                job = rx.recv() => match job {
                    Some(j) => jobs.push(j),
                    None => break,
                },
                _ = idle_summary_due(&state, &bot_id) => {
                    jobs = summarize_idle(&state, &bot_id, &mut rx).await;
                    if jobs.is_empty() {
                        continue;
                    }
                }
            }
        }
        while let Ok(more) = rx.try_recv() {
            jobs.push(more);
        }
        let (jobs, later) = split_turn(jobs);
        carry.extend(later);
        let Some(group) = jobs.first().map(|j| j.group.clone()) else { continue };
        if let Some(g) = &group {
            let winding_down = jobs.iter().all(|j| j.winding_down);
            let notes: Vec<&str> = jobs.iter().map(|j| j.prompt.as_str()).filter(|p| !p.is_empty()).collect();
            let said = crate::group::turn_prompt(&state, g, &bot_id, winding_down && notes.is_empty());
            let prompt = match (said, notes.is_empty()) {
                (None, true) => continue,
                (said, _) => [said.unwrap_or_default(), notes.join("\n\n")]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            };
            let stopped = Arc::new(AtomicBool::new(false));
            let steer = Arc::new(AtomicBool::new(false));
            run_turn(&state, &bot_id, TurnMode::Group { group_id: g.clone() }, &prompt, stopped.clone(), steer.clone()).await;
            steered = false;
            if stopped.load(Ordering::SeqCst) && !steer.load(Ordering::SeqCst) {
                while let Ok(j) = rx.try_recv() {
                    carry.push(j);
                }
                carry.retain(|j| j.group.as_ref() != Some(g));
            }
            continue;
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let steer = Arc::new(AtomicBool::new(false));
        if let Some(r) = &jobs[0].routine {
            state.db.kv_set(&format!("{LAST_ROUTINE}{bot_id}"), &r.id);
            run_routine(&state, &bot_id, &r.id, r.test, stopped.clone(), steer.clone()).await;
        } else {
            for id in jobs.iter().filter_map(|j| j.user_msg.as_deref()) {
                mark_queued(&state, id, false, false);
            }
            let prompt = format!("{}{}{}", take_stuck_note(&state, &bot_id), take_side_news(&state, &bot_id), merge(&jobs, steered));
            let from_user = jobs.iter().any(|j| j.user_msg.is_some());
            state.db.kv_set(&format!("{LAST_PROMPT}{bot_id}"), &prompt);
            state.db.kv_set(&format!("{LAST_ROUTINE}{bot_id}"), "");
            run_turn(&state, &bot_id, TurnMode::Main { from_user }, &prompt, stopped.clone(), steer.clone()).await;
        }
        steered = steer.load(Ordering::SeqCst);
        if stopped.load(Ordering::SeqCst) && !steered {
            while let Ok(j) = rx.try_recv() {
                match j.user_msg {
                    Some(id) => mark_queued(&state, &id, false, true),
                    None => carry.push(j),
                }
            }
        }
    }
}

pub fn recover_queued(state: &Shared) {
    for mut m in state.db.queued_messages().unwrap_or_default() {
        m.meta["queued"] = json!(false);
        m.meta["not_sent"] = json!(true);
        let _ = state.db.upsert_message(&m);
    }
}

pub async fn retry(state: &Shared, bot_id: &str) -> Result<(), String> {
    if state.runs.lock().await.contains_key(bot_id) {
        return Err("The Bot is already working on it.".into());
    }
    let routine = state.db.kv_get(&format!("{LAST_ROUTINE}{bot_id}")).filter(|r| !r.is_empty());
    let prompt = state.db.kv_get(&format!("{LAST_PROMPT}{bot_id}"));
    if routine.is_none() && prompt.is_none() {
        return Err("There's nothing to try again yet.".into());
    }
    add_event(state, bot_id, "Trying again", json!({"kind": "retry"}));
    match routine {
        Some(r) => enqueue_routine(state, bot_id, &r, true).await,
        None => {
            push(state, bot_id, retry_prompt(&prompt.unwrap_or_default()), None, None, false, false, None).await;
        }
    }
    Ok(())
}

pub async fn stop(state: &Shared, bot_id: &str) {
    if let Some(h) = state.runs.lock().await.get(bot_id) {
        h.stop.notify_one();
    }
    deny_pending(state, bot_id, "skipped").await;
}

pub async fn skip_card_for(state: &Shared, bot_id: &str, msg_id: &str) {
    if state.approvals.lock().await.values().any(|p| p.bot_id == bot_id) {
        steer(state, bot_id, msg_id).await;
    }
}

pub async fn cut_short(state: &Shared, bot_id: &str) {
    let runs = state.runs.lock().await;
    let Some(h) = runs.get(bot_id) else { return };
    h.steer.store(true, Ordering::SeqCst);
    h.stop.notify_one();
    drop(runs);
    deny_pending(state, bot_id, "skipped").await;
}

pub async fn steer(state: &Shared, bot_id: &str, msg_id: &str) -> bool {
    let waiting = matches!(state.db.get_message(msg_id), Ok(Some(m))
        if m.bot_id == bot_id && m.meta.get("queued").and_then(Value::as_bool) == Some(true));
    if !waiting {
        return false;
    }
    let runs = state.runs.lock().await;
    let Some(h) = runs.get(bot_id) else { return false };
    h.steer.store(true, Ordering::SeqCst);
    h.stop.notify_one();
    drop(runs);
    deny_pending(state, bot_id, "skipped").await;
    true
}

async fn deny_pending(state: &Shared, bot_id: &str, status: &str) {
    let mut approvals = state.approvals.lock().await;
    let ids: Vec<String> = approvals.iter().filter(|(_, p)| p.bot_id == bot_id).map(|(k, _)| k.clone()).collect();
    for id in ids {
        if let Some(p) = approvals.remove(&id) {
            let _ = p.reply.send(false);
            if let Ok(Some(mut m)) = state.db.get_message(&p.message_id) {
                m.status = status.into();
                let _ = state.db.upsert_message(&m);
                state.emit_message(false, &m);
            }
        }
    }
}

// ---------------------------------------------------------------- one turn

const RETRY_WAITS: [u64; 3] = [5, 20, 60];

enum Outcome {
    Done,
    ResumeFailed,
    Failed(Failure),
}

pub(crate) async fn run_turn(
    state: &Shared,
    bot_id: &str,
    mode: TurnMode,
    prompt: &str,
    stopped: Arc<AtomicBool>,
    steer: Arc<AtomicBool>,
) {
    let chat = mode.chat_id(bot_id).to_string();
    let group = mode.group_id().map(str::to_string);
    let started = now_ms();
    if mode.is_routine() {
        state.db.kv_set(&format!("{SIDE_SESSION}{bot_id}"), "");
    }
    if let Some(g) = &group {
        state.group_turns.lock().unwrap_or_else(|e| e.into_inner()).insert(bot_id.to_string(), g.clone());
    }
    let _done_guard = RunDoneGuard::register(state, bot_id);
    let stop = Arc::new(Notify::new());
    state.runs.lock().await.insert(bot_id.to_string(), RunHandle { stop: stop.clone(), steer: steer.clone() });
    set_activity(state, bot_id, Some(("thinking", "Thinking"))).await;
    state.emit_bot(bot_id).await;

    let mut resume = true;
    let mut attempt = 0;
    let mut current = prompt.to_string();
    let failure = loop {
        let outcome = match drive(state, bot_id, mode.clone(), &current, stop.clone(), stopped.clone(), steer.clone(), resume).await {
            Ok(o) => o,
            Err(e) => Outcome::Failed(Failure::from_text(&e.to_string(), true)),
        };
        match outcome {
            Outcome::Done => break None,
            Outcome::ResumeFailed if mode.is_routine() => {
                state.db.kv_set(&format!("{SIDE_SESSION}{bot_id}"), "");
                resume = false;
            }
            Outcome::ResumeFailed => {
                if let Some(g) = &group {
                    state.db.kv_set(&crate::group::session_key(g, bot_id), "");
                } else if let Ok(Some(mut b)) = state.db.get_bot(bot_id) {
                    b.session_id.clear();
                    let _ = state.db.upsert_bot(&b);
                }
                add_event(
                    state,
                    &chat,
                    "Started a new conversation because the old one couldn't be found. Memory, files and routines are kept.",
                    json!({"kind": "conversation-reset"}),
                );
                resume = false;
            }
            Outcome::Failed(f) => {
                if !f.code.retryable() || attempt >= RETRY_WAITS.len() || stopped.load(Ordering::SeqCst) {
                    break Some(f);
                }
                let wait = RETRY_WAITS[attempt];
                attempt += 1;
                let label = format!("{} Retrying in {wait}s (try {} of {})", f.code.short(), attempt + 1, RETRY_WAITS.len() + 1);
                set_activity(state, bot_id, Some(("retrying", &label))).await;
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                    _ = stop.notified() => {
                        stopped.store(true, Ordering::SeqCst);
                        if !steer.load(Ordering::SeqCst) && group.is_none() {
                            add_simple(state, &chat, "system", "Stopped");
                        }
                        break None;
                    }
                }
                set_activity(state, bot_id, Some(("thinking", "Thinking"))).await;
                current = retry_prompt(prompt);
            }
        }
    };
    if let Some(f) = failure {
        if let Some(rt) = mode.routine() {
            rt.log().failed = true;
        }
        match mode.routine().filter(|rt| rt.hold && f.code.redo_helps()) {
            Some(rt) => rt.log().held_failure = Some(f.text),
            None => add_error(state, &chat, group.as_ref().map(|_| bot_id), &f, attempt, mode.is_from_user()),
        }
        if let Some(g) = &group {
            crate::group::rewind(state, g, bot_id);
        }
    }

    state.runs.lock().await.remove(bot_id);
    state.finishing.lock().unwrap_or_else(|e| e.into_inner()).remove(bot_id);
    if let Ok(mut map) = state.activity.lock() {
        map.remove(bot_id);
    }
    deny_pending(state, bot_id, "expired").await;
    state.emit_bot(bot_id).await;
    if let Some(g) = &group {
        state.group_turns.lock().unwrap_or_else(|e| e.into_inner()).remove(bot_id);
        state.emit_bot(g).await;
        crate::group::after_turn(state, g, bot_id, started).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn drive(
    state: &Shared,
    bot_id: &str,
    mode: TurnMode,
    prompt: &str,
    stop: Arc<Notify>,
    stopped: Arc<AtomicBool>,
    steer: Arc<AtomicBool>,
    resume: bool,
) -> anyhow::Result<Outcome> {
    let bot = state.db.get_bot(bot_id)?.ok_or_else(|| anyhow!("This bot was deleted."))?;
    let cfg = state.config.read().await.clone();
    let in_wsl = cfg!(windows) && cfg.runner == "wsl";
    let claude = if in_wsl { Some(PathBuf::from("wsl.exe")) } else { find_claude(&cfg.claude_path) }.ok_or_else(|| {
        anyhow!(
            "Claude Code isn't installed on this computer. Install it (https://claude.com/claude-code), \
             then open a terminal, run `claude` once and log in."
        )
    })?;

    let (mut cmd, change_note) = build_command(state, &bot, &mode, &cfg, &claude, resume)?;
    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow!("Couldn't start Claude Code ({}): {e}", claude.display()))?;
    let pid = child.id();

    if let Some(mut stdin) = child.stdin.take() {
        let text = if mode.is_idle_compact() { prompt.to_string() } else { with_time(&format!("{change_note}{prompt}")) };
        let _ = stdin.write_all(stdin_message(&text).as_bytes()).await;
        stdin.shutdown().await.ok();
        drop(stdin);
    }

    let stderr_buf = Arc::new(tokio::sync::Mutex::new(String::new()));
    if let Some(mut err) = child.stderr.take() {
        let buf = stderr_buf.clone();
        tokio::spawn(async move {
            let mut chunk = vec![0u8; 4096];
            while let Ok(n) = err.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                let mut b = buf.lock().await;
                b.push_str(&String::from_utf8_lossy(&chunk[..n]));
                if b.len() > 8000 {
                    let cut = b.len() - 4000;
                    let cut = (cut..b.len()).find(|i| b.is_char_boundary(*i)).unwrap_or(b.len());
                    *b = b[cut..].to_string();
                }
            }
        });
    }

    let stdout = child.stdout.take().ok_or_else(|| anyhow!("no output from Claude Code"))?;
    let mut lines = BufReader::new(stdout).lines();
    let mut turn = Turn::new(state.clone(), bot_id.to_string(), mode.clone());
    let (old_size, _, old_start) = saved_context(state, bot_id);
    turn.fresh = old_size == 0 || !resume || bot.session_id.is_empty();
    let mut deadline: Option<tokio::time::Instant> = None;
    let mut last_line = tokio::time::Instant::now();
    let mut stuck = false;

    loop {
        let grace = async {
            match deadline {
                Some(d) => tokio::time::sleep_until(d).await,
                None => std::future::pending::<()>().await,
            }
        };
        let quiet = tokio::time::sleep_until(last_line + Duration::from_millis(STUCK_MS));
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(l)) => {
                    if !(l.starts_with(r#"{"type":"tool_progress""#) && l.contains(r#""heartbeat":true"#)) {
                        last_line = tokio::time::Instant::now();
                    }
                    turn.handle(&l).await
                }
                _ => break,
            },
            _ = stop.notified(), if deadline.is_none() => {
                stopped.store(true, Ordering::SeqCst);
                turn.cutting = true;
                interrupt(pid);
                deadline = Some(tokio::time::Instant::now() + Duration::from_secs(5));
            },
            _ = quiet, if deadline.is_none() => {
                if state.approvals.lock().await.values().any(|p| p.bot_id == bot_id) {
                    last_line = tokio::time::Instant::now();
                } else {
                    stuck = true;
                    stopped.store(true, Ordering::SeqCst);
                    turn.cutting = true;
                    interrupt(pid);
                    deadline = Some(tokio::time::Instant::now() + Duration::from_secs(5));
                }
            },
            _ = grace => {
                let _ = child.start_kill();
                break;
            }
        }
    }
    if stuck {
        tracing::warn!("bot {bot_id}: no output for {} seconds, stopped the run", STUCK_MS / 1000);
        if matches!(mode, TurnMode::Main { .. }) {
            state.db.kv_set(&format!("{STUCK_NOTE}{bot_id}"), "1");
        }
    }

    let status = match tokio::time::timeout(Duration::from_secs(10), child.wait()).await {
        Ok(Ok(s)) => Some(s),
        _ => {
            let _ = child.start_kill();
            None
        }
    };
    let stderr = stderr_buf.lock().await.clone();
    state.helpers.lock().unwrap_or_else(|e| e.into_inner()).remove(bot_id);
    if !mode.is_routine() {
        persona_used(state, bot_id, mode.group_id());
    }
    if matches!(mode, TurnMode::Main { .. } | TurnMode::IdleCompact) {
        let context = if mode.is_idle_compact() { turn.context.or(Some((old_size, 0))) } else { turn.context };
        if let Some((size, asked)) = context {
            let start = turn.start.unwrap_or(old_start);
            state.db.kv_set(&format!("{CONTEXT}{bot_id}"), &format!("{size} {asked} {start}"));
        }
    }
    if mode.is_idle_compact() {
        if let Some(e) = turn.error.as_deref().filter(|_| !stopped.load(Ordering::SeqCst)) {
            tracing::warn!("bot {bot_id}: the idle summary failed: {}", truncate_chars(e, 300));
        }
        return Ok(Outcome::Done);
    }

    if resume && (turn.resume_failed || (!turn.got_result && resume_failed(&stderr))) {
        turn.cleanup();
        return Ok(Outcome::ResumeFailed);
    }
    let end = if stuck {
        End::Stuck
    } else if steer.load(Ordering::SeqCst) {
        End::Steered
    } else if stopped.load(Ordering::SeqCst) {
        End::Stopped
    } else {
        End::Finished
    };
    match turn.finish(end, status.map(|s| s.success()).unwrap_or(false), &stderr).await {
        Some(f) => Ok(Outcome::Failed(f)),
        None => Ok(Outcome::Done),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::db::Routine;
    use crate::util::new_id;

    fn queued(routine: Option<&str>, user: bool) -> Job {
        Job {
            prompt: "p".into(),
            user_msg: user.then(|| "m".to_string()),
            while_busy: false,
            group: None,
            winding_down: false,
            side: routine.is_some(),
            routine: routine.map(|id| RoutineJob { id: id.into(), test: false }),
        }
    }

    #[test]
    fn each_routine_run_is_a_turn_of_its_own() {
        let (now, later) = split_turn(vec![queued(Some("a"), false), queued(Some("b"), false), queued(None, true)]);
        assert_eq!(now.len(), 1);
        assert_eq!(now[0].routine.as_ref().unwrap().id, "a");
        assert_eq!(later.len(), 2);
        let (now, later) = split_turn(vec![queued(None, true), queued(Some("a"), false), queued(None, true)]);
        assert_eq!((now.len(), later.len()), (2, 1));
        assert!(now.iter().all(|j| j.routine.is_none()));
    }

    #[test]
    fn usage_saves_only_the_new_part_of_each_models_running_total() {
        let mu = |cost: f64, inp: u64, out: u64| json!({"inputTokens": inp, "outputTokens": out, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0, "costUSD": cost});
        let first = json!({"total_cost_usd": 0.3, "modelUsage": {"claude-opus-5-5": mu(0.2, 100, 10), "claude-haiku-5-5": mu(0.1, 50, 5)}});
        let rows = new_usage(&first, &Value::Null, None, "chat", "");
        assert_eq!(rows.iter().map(|r| (r.model.as_str(), r.input, r.output)).collect::<Vec<_>>(), [("claude-haiku-5-5", 50, 5), ("claude-opus-5-5", 100, 10)]);
        let second = json!({"total_cost_usd": 0.5, "modelUsage": {"claude-opus-5-5": mu(0.4, 130, 25), "claude-haiku-5-5": mu(0.1, 50, 5)}});
        let rows = new_usage(&second, &first, None, "chat", "");
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].model.as_str(), rows[0].input, rows[0].output), ("claude-opus-5-5", 30, 15));
        let restarted = json!({"modelUsage": {"claude-opus-5-5": mu(0.05, 20, 2)}});
        assert_eq!(new_usage(&restarted, &second, None, "chat", "")[0].input, 20);
        let rows = new_usage(&second, &Value::Null, Some(0.45), "routine", "claude-haiku-5-5");
        assert!((rows[0].cost_usd - 0.05).abs() < 1e-9, "{rows:?}");
        let old = json!({"total_cost_usd": 0.02, "usage": {"input_tokens": 7, "output_tokens": 3}});
        assert_eq!(
            new_usage(&old, &Value::Null, None, "routine", "claude-haiku-5-5"),
            [crate::db::Usage { kind: "routine".into(), model: "claude-haiku-5-5".into(), cost_usd: 0.02, input: 7, output: 3, runs: 1, ..Default::default() }]
        );
    }

    #[test]
    fn a_routine_model_is_only_used_when_it_differs_from_the_bots() {
        let mut cfg = Config::default();
        let db = crate::db::Db::open(std::path::Path::new(":memory:")).unwrap();
        let root = std::env::temp_dir().join(format!("obot-model-test-{}", new_id()));
        let bot = crate::bots::build(&db, &Config { workspace_root: root.to_string_lossy().into(), ..Config::default() }, &crate::bots::NewBot { name: "M".into(), ..Default::default() }).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let mut r = Routine::default();
        assert_eq!(routine_model(&r, &bot, &cfg), None);
        cfg.routine_model = "claude-haiku-5-5".into();
        assert_eq!(routine_model(&r, &bot, &cfg).as_deref(), Some("claude-haiku-5-5"));
        r.model = "claude-fable-5-2".into();
        assert_eq!(routine_model(&r, &bot, &cfg).as_deref(), Some("claude-fable-5-2"));
        r.model = crate::config::DEFAULT_MODEL.into();
        assert_eq!(routine_model(&r, &bot, &cfg), None);
    }

    #[test]
    fn model_labels_and_errors_and_idle_summary_and_merge() {
        assert_eq!(model_label("claude-haiku-5-5"), "Haiku 5.5");
        assert_eq!(model_label("claude-sonnet-5-5"), "Sonnet 5.5");
        assert_eq!(model_label("haiku"), "Haiku");

        let code = |t: &str| Failure::from_text(t, false).code;
        assert_eq!(code("You've hit your weekly limit · resets Nov 9, 2am"), Code::UsageLimit);
        assert_eq!(code("API Error: 529 {\"type\":\"overloaded_error\"}"), Code::Overloaded);
        assert_eq!(code("API Error: 429 rate_limit_error"), Code::RateLimit);
        assert_eq!(code("Prompt is too long"), Code::TooLong);
        assert_eq!(code("Invalid API key · Please run /login"), Code::Auth);
        assert_eq!(code("Something odd"), Code::Other);
        assert_eq!(Failure::from_text("Claude Code isn't installed on this computer.", true).code, Code::Setup);
        assert!(Code::Overloaded.retryable() && !Code::UsageLimit.retryable() && !Code::TooLong.retryable());

        let (min, five) = (60_000, 5 * 60_000);
        assert_eq!(idle_summary_in(80_000, 40_000, 0, 0, five), Some(225_000));
        assert_eq!(idle_summary_in(80_000, 40_000, 0, 4 * min + 40_000, five), None);
        assert_eq!(idle_summary_in(USUAL_START + IDLE_SUMMARY_GROWTH, 0, 0, 0, five), Some(225_000));
        assert_eq!(idle_summary_in(80_000, 40_000, 0, 0, 60 * min), Some(58 * min + 45_000));

        let job = |p: &str, user: bool, busy: bool| Job {
            prompt: p.into(), user_msg: user.then(|| "m".to_string()), while_busy: busy,
            group: None, winding_down: false, side: false, routine: None,
        };
        assert_eq!(merge(&[job("hi", true, false)], false), "hi");
        let busy = merge(&[job("a", true, true), job("b", true, true)], false);
        assert!(busy.starts_with("<obot_note>The user sent this while you were working"));
        assert_eq!(busy.matches("<obot_note>").count(), 1);
        assert!(merge(&[job("now", true, true)], true).contains("Send now"));
        assert_eq!(merge(&[job("<obot_routine>", false, true)], false), "<obot_routine>");
    }

    #[tokio::test]
    async fn stop_and_wait_waits_for_running_turn_cleanup() {
        let d = std::env::temp_dir().join(format!("obot-stop-wait-{}", new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        let stop = Arc::new(Notify::new());
        let cleaned = Arc::new(AtomicBool::new(false));
        let guard = RunDoneGuard::register(&st, "b1");
        st.runs.lock().await.insert("b1".into(), RunHandle { stop: stop.clone(), steer: Arc::new(AtomicBool::new(false)) });
        let (st2, stop2, cleaned2) = (st.clone(), stop.clone(), cleaned.clone());
        tokio::spawn(async move {
            let _g = guard;
            stop2.notified().await;
            tokio::time::sleep(Duration::from_millis(40)).await;
            st2.runs.lock().await.remove("b1");
            cleaned2.store(true, Ordering::SeqCst);
        });
        stop_and_wait(&st, "b1").await;
        assert!(cleaned.load(Ordering::SeqCst));
        assert!(!st.runs.lock().await.contains_key("b1"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_that_prints_nothing_is_stopped() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("obot-stuck-{}", new_id()));
        std::fs::create_dir_all(d.join("data")).unwrap();
        let d = d.canonicalize().unwrap();
        let fake = d.join("claude");
        let beat = r#"{"type":"tool_progress","tool_use_id":"t1-heartbeat-0","tool_name":"mcp__x__wait","heartbeat":true}"#;
        std::fs::write(
            &fake,
            format!("#!/bin/sh\ncat >/dev/null\necho '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s1\"}}'\ni=0\nwhile [ $i -lt 100 ]; do echo '{beat}'; sleep 0.3; i=$((i+1)); done\n"),
        ).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let st = crate::state::test_state(&d.join("data"));
        {
            let mut cfg = st.config.write().await;
            cfg.workspace_root = d.join("bots").to_string_lossy().into();
            cfg.claude_path = fake.to_string_lossy().into();
        }
        let bot = crate::bots::create(&st, &crate::bots::NewBot { name: "Hung".into(), ..Default::default() }).await.unwrap();
        let r = Routine { id: "r1".into(), bot_id: bot.id.clone(), name: "Check".into(), prompt: "Check".into(), schedule: json!({"kind":"daily","time":"08:00"}), enabled: true, ..Default::default() };
        st.db.upsert_routine(&r).unwrap();
        let started = std::time::Instant::now();
        run_routine(&st, &bot.id, "r1", false, Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false))).await;
        assert!(started.elapsed() < Duration::from_secs(15));
        let events: Vec<String> = st.db.list_messages(&bot.id, None, 50).unwrap().into_iter().filter(|m| m.role == "event").map(|m| m.text).collect();
        assert!(events.iter().any(|e| e.starts_with("Stopped: no progress")), "{events:?}");
        assert_eq!(take_stuck_note(&st, &bot.id), "");

        run_turn(&st, &bot.id, TurnMode::Main { from_user: true }, "hi", Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false))).await;
        assert!(take_stuck_note(&st, &bot.id).starts_with("<obot_note>oBot stopped your previous turn"));
        assert_eq!(take_stuck_note(&st, &bot.id), "");
        let _ = std::fs::remove_dir_all(&d);
    }
}
