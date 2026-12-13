//! Live Claude Code stream-json parsing, unified reply posting, tool rows, and helper tracking.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::db::Message;
use crate::markdown;
use crate::persona::retell_persona;
use crate::routine_run::SIDE_SESSION;
use crate::runner::{
    activity_for, add_event, add_simple, record_usage, set_activity, show_reply, usage_json, Code,
    Failure, TurnMode,
};
use crate::state::Shared;
use crate::util::{new_id, now_ms, preview, truncate_chars};

/// A helper (sub-agent) a Bot started with the Agent tool.
struct Helper {
    task: String,
    tool: String,
    name: String,
    step: String,
    state: &'static str,
    background: bool,
}

/// How a run ended.
#[derive(PartialEq)]
pub(crate) enum End {
    Finished,
    Stopped,
    Steered,
    Stuck,
}

/// A status line ("Checking the syllabus now."): a short bit of narration about what the Bot is
/// doing. Text that speaks to the user, a question, a list or anything long is a message for them.
pub(crate) fn is_note(t: &str) -> bool {
    !t.is_empty()
        && t.chars().count() <= 280
        && !t.contains("\n\n")
        && !t.lines().any(|l| {
            let l = l.trim_start();
            l.starts_with("- ")
                || l.starts_with("* ")
                || l.starts_with('|')
                || l.starts_with("```")
                || l.starts_with('#')
                || l.chars().next().is_some_and(|c| c.is_ascii_digit()) && l.contains(". ")
        })
        && !t.trim_end().ends_with('?')
        && !speaks_to_user(t)
}

fn speaks_to_user(t: &str) -> bool {
    t.split(|c: char| !c.is_alphanumeric())
        .any(|w| ["you", "your", "yours", "yourself"].iter().any(|y| w.eq_ignore_ascii_case(y)))
}

/// Claude Code couldn't reopen the Bot's saved conversation (its wording differs by version).
pub(crate) fn resume_failed(text: &str) -> bool {
    text.contains("No conversation found")
        || text.contains("--resume requires a valid session")
        || text.contains("does not match any session")
}

/// The tool didn't run because the user said no, or moved on, at its approval card.
fn was_declined(out: &str) -> bool {
    let out = out.trim_start();
    out.starts_with("The user said no")
        || out.starts_with("The user didn't allow")
        || out.contains("The user said no to this action.")
}

pub fn tool_summary(name: &str, input: &Value, past: bool) -> String {
    let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let short = |p: String| {
        let parts: Vec<&str> = p.split(['/', '\\']).filter(|x| !x.is_empty()).collect();
        if parts.len() <= 2 { p } else { parts[parts.len() - 2..].join("/") }
    };
    let verb = |past_v: &str, now_v: &str| if past { past_v.to_string() } else { now_v.to_string() };
    match name {
        "Bash" | "PowerShell" => {
            let c = truncate_chars(&s("command").replace('\n', " "), 90);
            format!("{} `{c}`", verb("Ran", "Run"))
        }
        "Read" => format!("{} {}", verb("Read", "Read"), short(s("file_path"))),
        "Write" => format!("{} {}", verb("Wrote", "Write"), short(s("file_path"))),
        "Edit" | "MultiEdit" => format!("{} {}", verb("Edited", "Edit"), short(s("file_path"))),
        "NotebookEdit" => format!("{} {}", verb("Edited", "Edit"), short(s("notebook_path"))),
        "Glob" => format!("{} files matching {}", verb("Looked for", "Look for"), s("pattern")),
        "Grep" => format!("{} “{}”", verb("Searched for", "Search for"), truncate_chars(&s("pattern"), 60)),
        "WebFetch" => format!("{} {}", verb("Opened", "Open"), truncate_chars(&s("url"), 80)),
        "WebSearch" => format!("{} the web for “{}”", verb("Searched", "Search"), truncate_chars(&s("query"), 60)),
        "TodoWrite" => verb("Updated its to-do list", "Update its to-do list"),
        "Task" | "Agent" => format!("{} a helper: {}", verb("Started", "Start"), truncate_chars(&s("description"), 60)),
        "Skill" => format!("{} the {} skill", verb("Used", "Use"), crate::skills::display_name(&s("skill"))),
        n if n.starts_with("mcp__obot__my_computer") => {
            let on = if s("computer").is_empty() { "your computer".to_string() } else { truncate_chars(&s("computer"), 40) };
            match n {
                "mcp__obot__my_computer_run" => format!("{} `{}` on {on}", verb("Ran", "Run"), truncate_chars(&s("command").replace('\n', " "), 90)),
                "mcp__obot__my_computer_read" => format!("{} {} on {on}", verb("Read", "Read"), short(s("path"))),
                "mcp__obot__my_computer_write" => format!("{} {} on {on}", verb("Wrote", "Write"), short(s("path"))),
                "mcp__obot__my_computer_copy" if s("to") == "bot" => format!("{} {} from {on}", verb("Copied", "Copy"), short(s("source"))),
                "mcp__obot__my_computer_copy" => format!("{} {} to {on}", verb("Copied", "Copy"), short(s("source"))),
                "mcp__obot__my_computer_job" => format!("{} a background command on {on}", verb("Checked", "Check")),
                _ => verb("Looked at your computers", "Look at your computers"),
            }
        }
        "mcp__obot__message_bot" => format!("{} {}", verb("Messaged", "Message"), truncate_chars(&s("bot"), 40)),
        "mcp__obot__react" => format!("{} {}", verb("Reacted", "React"), truncate_chars(&s("emoji"), 8)),
        "mcp__obot__calendar_list" => verb("Looked at the calendars", "Look at the calendars"),
        "mcp__obot__calendar_events" | "mcp__obot__calendar_get" => verb("Checked the calendar", "Check the calendar"),
        "mcp__obot__calendar_free_time" => verb("Looked for free time", "Look for free time"),
        "mcp__obot__calendar_create" => format!("{} “{}” to the calendar", verb("Added", "Add"), truncate_chars(&s("title"), 60)),
        "mcp__obot__calendar_update" => verb("Changed an event", "Change an event"),
        "mcp__obot__calendar_delete" => verb("Deleted an event", "Delete an event"),
        "mcp__obot__calendar_respond" => verb("Replied to an invitation", "Reply to an invitation"),
        "mcp__obot__drive_search" if !s("query").is_empty() => format!("{} Google Drive for “{}”", verb("Searched", "Search"), truncate_chars(&s("query"), 60)),
        "mcp__obot__drive_search" | "mcp__obot__drive_list" => verb("Looked in Google Drive", "Look in Google Drive"),
        "mcp__obot__drive_download" => verb("Downloaded a file from Google Drive", "Download a file from Google Drive"),
        "mcp__obot__drive_upload" => format!("{} {} to Google Drive", verb("Uploaded", "Upload"), short(s("path"))),
        "mcp__obot__drive_create_folder" => format!("{} the folder {} in Google Drive", verb("Made", "Make"), truncate_chars(&s("path"), 60)),
        "mcp__obot__drive_move" => verb("Moved a file in Google Drive", "Move a file in Google Drive"),
        "mcp__obot__drive_copy" => verb("Copied a file in Google Drive", "Copy a file in Google Drive"),
        "mcp__obot__drive_trash" => verb("Moved a file in Google Drive to the trash", "Move a file in Google Drive to the trash"),
        "mcp__obot__drive_share" => verb("Shared a file in Google Drive", "Share a file in Google Drive"),
        "mcp__obot__github_repos" => verb("Looked at your GitHub repos", "Look at your GitHub repos"),
        "mcp__obot__github_read" => format!("{} {} on GitHub", verb("Read", "Read"), truncate_chars(&[s("repo"), s("path")].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join("/"), 60)),
        "mcp__obot__github_issues" => format!("{} issues in {}", verb("Looked at", "Look at"), truncate_chars(&s("repo"), 60)),
        "mcp__obot__github_issue" => format!("{} {} #{}", verb("Read", "Read"), truncate_chars(&s("repo"), 60), input.get("number").and_then(|v| v.as_u64()).unwrap_or(0)),
        "mcp__obot__github_comment" => format!("{} on {} #{}", verb("Commented", "Comment"), truncate_chars(&s("repo"), 60), input.get("number").and_then(|v| v.as_u64()).unwrap_or(0)),
        "mcp__obot__github_create_issue" => format!("{} an issue in {}", verb("Opened", "Open"), truncate_chars(&s("repo"), 60)),
        "mcp__obot__github_clone" => format!("{} {} from GitHub", verb("Got", "Get"), truncate_chars(&s("repo"), 60)),
        "mcp__obot__github_push" => verb("Pushed commits to GitHub", "Push commits to GitHub"),
        "mcp__obot__github_api" => format!("{} GitHub ({} {})", verb("Used", "Use"), s("method"), truncate_chars(&s("path"), 60)),
        n if n.starts_with("mcp__") => {
            let mut p = n.splitn(3, "__").skip(1);
            let server = match p.next().unwrap_or("") {
                "obot" => "oBot",
                other => other,
            };
            let tool = p.next().unwrap_or("").replace('_', " ");
            format!("{} {server} › {tool}", verb("Used", "Use"))
        }
        n => format!("{} {n}", verb("Used", "Use")),
    }
}

fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|it| match it.get("type").and_then(Value::as_str) {
                Some("text") => it.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
                Some("image") => "[image]".to_string(),
                _ => String::new(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

pub(crate) struct Turn {
    state: Shared,
    bot_id: String,
    chat: String,
    mode: TurnMode,
    asked: i64,
    pub(crate) context: Option<(u64, i64)>,
    pub(crate) fresh: bool,
    pub(crate) start: Option<u64>,
    cur_api_msg: String,
    blocks: HashMap<u64, String>,
    live: HashMap<String, Message>,
    held: Vec<String>,
    waiting: Vec<Message>,
    passed: bool,
    ack_due: bool,
    streamed_api_msgs: HashSet<String>,
    synthetic: Vec<String>,
    tools: HashMap<String, Message>,
    tool_inputs: HashMap<String, Value>,
    pub(crate) got_result: bool,
    saw_init: bool,
    pub(crate) resume_failed: bool,
    pub(crate) cutting: bool,
    pub(crate) error: Option<String>,
    helpers: Vec<Helper>,
    other_work: usize,
    resting: bool,
    shown_done: bool,
}

impl Turn {
    pub(crate) fn new(state: Shared, bot_id: String, mode: TurnMode) -> Self {
        let chat = mode.chat_id(&bot_id).to_string();
        let ack_due = matches!(mode, TurnMode::Main { from_user: true });
        Self {
            state,
            bot_id,
            chat,
            mode,
            asked: 0,
            context: None,
            fresh: false,
            start: None,
            cur_api_msg: String::new(),
            blocks: HashMap::new(),
            live: HashMap::new(),
            held: Vec::new(),
            waiting: Vec::new(),
            passed: false,
            ack_due,
            streamed_api_msgs: HashSet::new(),
            synthetic: Vec::new(),
            tools: HashMap::new(),
            tool_inputs: HashMap::new(),
            got_result: false,
            saw_init: false,
            resume_failed: false,
            cutting: false,
            error: None,
            helpers: Vec::new(),
            other_work: 0,
            resting: false,
            shown_done: false,
        }
    }

    fn new_msg(&self, role: &str, text: &str, status: &str, mut meta: Value) -> Message {
        if self.mode.group_id().is_some() && meta.is_object() {
            meta["speaker"] = json!(self.bot_id);
        }
        Message {
            id: new_id(),
            bot_id: self.chat.clone(),
            role: role.into(),
            text: text.into(),
            html: if role == "bot" { markdown::render(text) } else { String::new() },
            status: status.into(),
            meta,
            created_at: now_ms(),
        }
    }

    pub(crate) async fn handle(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        if v.get("parent_tool_use_id").is_some_and(|p| !p.is_null()) {
            return;
        }
        match v.get("type").and_then(Value::as_str).unwrap_or("") {
            "system" => match v.get("subtype").and_then(Value::as_str) {
                Some("init") => {
                    self.saw_init = true;
                    self.set_session(&v);
                    self.working_again().await;
                }
                Some("task_started") => self.helper_started(&v).await,
                Some("task_progress") => self.helper_step(&v).await,
                Some("task_notification") => self.helper_ended(&v).await,
                Some("background_tasks_changed") => self.background_changed(&v).await,
                Some("compact_boundary") => {
                    if !self.mode.is_routine() {
                        retell_persona(&self.state, &self.bot_id, self.mode.group_id());
                    }
                    self.context = Some((0, now_ms()));
                    self.fresh = true;
                    let text = if self.mode.is_idle_compact() {
                        let tokens = |k: &str| v.pointer(&format!("/compact_metadata/{k}")).and_then(Value::as_u64).unwrap_or(0);
                        tracing::info!(
                            "bot {}: summarized its idle conversation ({} to {} tokens)",
                            self.bot_id,
                            tokens("pre_tokens"),
                            tokens("post_tokens")
                        );
                        "Summarized older messages while the Bot was idle, so the next message costs less. The Bot still has its memory."
                    } else {
                        "Summarized older messages to make room. The Bot still has its memory."
                    };
                    add_event(&self.state, &self.chat, text, json!({"kind": "compacted"}));
                }
                _ => {}
            },
            "stream_event" | "assistant" | "user" if self.mode.is_idle_compact() => {}
            "stream_event" => self.stream_event(&v["event"]).await,
            "assistant" => self.assistant(&v["message"]).await,
            "user" => {
                self.tool_results(&v["message"]);
                set_activity(&self.state, &self.bot_id, Some(("thinking", "Thinking"))).await;
                self.show_helpers().await;
            }
            "rate_limit_event" => self.rate_limit(&v["rate_limit_info"]),
            "result" => self.result(&v).await,
            _ => {}
        }
    }

    fn set_session(&self, v: &Value) {
        let Some(sid) = v.get("session_id").and_then(Value::as_str) else { return };
        match &self.mode {
            TurnMode::Group { group_id } => {
                self.state.db.kv_set(&crate::group::session_key(group_id, &self.bot_id), sid);
            }
            TurnMode::Routine(_) => {
                self.state.db.kv_set(&format!("{SIDE_SESSION}{}", self.bot_id), sid);
            }
            TurnMode::Main { .. } | TurnMode::IdleCompact => {
                if let Ok(Some(mut b)) = self.state.db.get_bot(&self.bot_id) {
                    if b.session_id != sid {
                        b.session_id = sid.to_string();
                        let _ = self.state.db.upsert_bot(&b);
                    }
                }
            }
        }
    }

    async fn stream_event(&mut self, ev: &Value) {
        let idx = ev.get("index").and_then(Value::as_u64).unwrap_or(0);
        match ev.get("type").and_then(Value::as_str).unwrap_or("") {
            "message_start" => {
                self.working_again().await;
                self.asked = now_ms();
                self.flush_held().await;
                self.cur_api_msg = ev.pointer("/message/id").and_then(Value::as_str).unwrap_or("").to_string();
                self.blocks.clear();
            }
            "message_stop" => self.flush_held().await,
            "message_delta" => {
                if ev.pointer("/delta/stop_reason").and_then(Value::as_str) == Some("end_turn") {
                    self.resting = true;
                    self.show_helpers().await;
                }
            }
            "content_block_start" => {
                let bt = ev.pointer("/content_block/type").and_then(Value::as_str).unwrap_or("");
                if bt == "thinking" {
                    set_activity(&self.state, &self.bot_id, Some(("thinking", "Thinking"))).await;
                } else if bt == "tool_use" {
                    let name = ev.pointer("/content_block/name").and_then(Value::as_str).unwrap_or("");
                    let (kind, label) = activity_for(name);
                    let note = self.notes_before_tool().await;
                    let label = note.map(|n| truncate_chars(&n, 90)).unwrap_or(label);
                    set_activity(&self.state, &self.bot_id, Some((kind, &label))).await;
                }
                if bt == "text" {
                    set_activity(&self.state, &self.bot_id, Some(("thinking", "Writing"))).await;
                    let m = self.new_msg("bot", "", "done", json!({}));
                    self.blocks.insert(idx, m.id.clone());
                    self.live.insert(m.id.clone(), m);
                    self.streamed_api_msgs.insert(self.cur_api_msg.clone());
                }
            }
            "content_block_delta" => {
                if ev.pointer("/delta/type").and_then(Value::as_str) != Some("text_delta") {
                    return;
                }
                let delta = ev.pointer("/delta/text").and_then(Value::as_str).unwrap_or("");
                let Some(id) = self.blocks.get(&idx).cloned() else { return };
                if let Some(m) = self.live.get_mut(&id) {
                    m.text.push_str(delta);
                }
            }
            "content_block_stop" => {
                if let Some(id) = self.blocks.remove(&idx) {
                    self.held.push(id);
                    set_activity(&self.state, &self.bot_id, Some(("thinking", "Thinking"))).await;
                }
            }
            _ => {}
        }
    }

    async fn flush_held(&mut self) {
        for id in std::mem::take(&mut self.held) {
            self.finalize(&id).await;
        }
    }

    async fn notes_before_tool(&mut self) -> Option<String> {
        let mut last = None;
        let ack = std::mem::take(&mut self.ack_due);
        for (i, id) in std::mem::take(&mut self.held).into_iter().enumerate() {
            let Some(m) = self.live.get(&id) else { continue };
            let t = m.text.trim().to_string();
            if is_note(&t) && !(ack && i == 0) {
                let mut m = self.live.remove(&id).unwrap_or_else(|| self.new_msg("note", "", "done", json!({})));
                m.role = "note".into();
                m.text = t.clone();
                m.html = String::new();
                let _ = self.state.db.upsert_message(&m);
                self.state.emit_message(true, &m);
                last = Some(t);
            } else {
                if let Some(m) = self.live.get_mut(&id) {
                    m.meta["update"] = json!(true);
                }
                self.finalize(&id).await;
            }
        }
        last
    }

    async fn finalize(&mut self, id: &str) {
        let Some(mut m) = self.live.remove(id) else { return };
        m.text = self.routine_text(&m.text);
        if m.text.trim().is_empty() || self.passes(&m.text) {
            return;
        }
        if self.mode.is_routine() {
            self.waiting.push(m);
            return;
        }
        self.post_reply(m).await;
    }

    fn passes(&mut self, text: &str) -> bool {
        if self.mode.is_routine() {
            self.passed = crate::routines::stays_quiet(text);
            return self.passed;
        }
        match self.mode.group_id() {
            Some(g) if crate::group::is_pass(text) => {
                crate::group::note_pass(&self.state, g, &self.bot_id);
                true
            }
            _ => false,
        }
    }

    /// Unified reply posting path: saves pictures, renders markdown, persists, emits, and updates unread/preview.
    async fn post_reply(&mut self, m: Message) {
        let m = show_reply(&self.state, &self.bot_id, m).await;
        self.bump_bot(&m.text, 1).await;
    }

    /// Post a finished reply that wasn't streamed live (or came from `send_message`).
    async fn post_text(&mut self, text: &str, update: bool) {
        let text = self.routine_text(text);
        if text.trim().is_empty() || self.passes(&text) {
            return;
        }
        let meta = if update { json!({"update": true}) } else { json!({}) };
        let m = self.new_msg("bot", &text, "done", meta);
        if self.mode.is_routine() {
            self.waiting.push(m);
            return;
        }
        self.post_reply(m).await;
    }

    fn routine_text(&self, text: &str) -> String {
        let Some(rt) = self.mode.routine() else { return text.to_string() };
        let (text, playbook) = crate::routines::take_block(text, "playbook");
        let (text, seen) = crate::routines::take_block(&text, "seen");
        let mut log = rt.log();
        if playbook.is_some() {
            log.playbook = playbook;
        }
        log.seen.extend(seen);
        if !text.trim().is_empty() {
            log.replies.push(text.clone());
        }
        text
    }

    async fn post_waiting(&mut self) {
        let mut waiting = std::mem::take(&mut self.waiting);
        if std::mem::take(&mut self.passed) {
            return;
        }
        let update = |m: &Message| m.meta.get("update") == Some(&json!(true));
        if waiting.iter().any(|m| !update(m)) {
            waiting.retain(|m| !update(m));
        }
        if let Some(rt) = self.mode.routine().filter(|rt| rt.hold) {
            rt.log().held.extend(waiting);
            return;
        }
        for mut m in waiting {
            m.created_at = now_ms();
            self.post_reply(m).await;
        }
    }

    fn preview_of(&self, text: &str) -> String {
        match self.mode.group_id() {
            Some(_) => {
                let name = self.state.db.get_bot(&self.bot_id).ok().flatten().map(|b| b.name).unwrap_or_default();
                preview(&format!("{name}: {text}"))
            }
            None => preview(text),
        }
    }

    async fn bump_bot(&self, text: &str, unread: i64) {
        if let Ok(Some(mut b)) = self.state.db.get_bot(&self.chat) {
            b.last_preview = self.preview_of(text);
            b.updated_at = now_ms();
            b.unread += unread;
            let _ = self.state.db.upsert_bot(&b);
            self.state.emit_bot(&self.chat).await;
        }
    }

    async fn assistant(&mut self, msg: &Value) {
        let api_id = msg.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let used = |k: &str| msg.pointer(&format!("/usage/{k}")).and_then(Value::as_u64).unwrap_or(0);
        let size = used("input_tokens") + used("cache_read_input_tokens") + used("cache_creation_input_tokens") + used("output_tokens");
        if size > 0 {
            if std::mem::take(&mut self.fresh) {
                self.start = Some(size);
            }
            self.context = Some((size, if self.asked > 0 { self.asked } else { now_ms() }));
        }
        let Some(blocks) = msg.get("content").and_then(Value::as_array) else { return };
        let synthetic = msg.get("model").and_then(Value::as_str) == Some("<synthetic>");
        for b in blocks {
            match b.get("type").and_then(Value::as_str).unwrap_or("") {
                "text" => {
                    if self.streamed_api_msgs.contains(&api_id) {
                        continue;
                    }
                    let text = b.get("text").and_then(Value::as_str).unwrap_or("").trim();
                    if text.is_empty() {
                        continue;
                    }
                    if synthetic {
                        self.synthetic.push(text.to_string());
                        continue;
                    }
                    self.post_text(text, false).await;
                }
                "tool_use" => {
                    let id = b.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                    let name = b.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                    if id.is_empty() || self.tools.contains_key(&id) || name == "mcp__obot__approve" {
                        continue;
                    }
                    let input = b.get("input").cloned().unwrap_or(json!({}));
                    if let Some(rt) = self.mode.routine() {
                        rt.log().calls.push((name.clone(), input.clone()));
                    }
                    if name == "mcp__obot__send_message" {
                        if self.tool_inputs.insert(id, json!({})).is_none() {
                            let text = input.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
                            if !text.is_empty() {
                                self.post_text(&text, true).await;
                            }
                        }
                        continue;
                    }
                    let summary = tool_summary(&name, &input, true);
                    let m = self.new_msg(
                        "tool",
                        &summary,
                        "running",
                        json!({ "tool_use_id": id, "name": name, "summary": summary, "output": "" }),
                    );
                    let _ = self.state.db.upsert_message(&m);
                    self.state.emit_message(true, &m);
                    self.tool_inputs.insert(id.clone(), input);
                    self.tools.insert(id, m);
                }
                _ => {}
            }
        }
    }

    fn tool_results(&mut self, msg: &Value) {
        let Some(blocks) = msg.get("content").and_then(Value::as_array) else { return };
        for b in blocks {
            if b.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("");
            let is_error = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            let helper = self.helpers.iter_mut().find(|h| h.tool == id && h.state == "working");
            if helper.as_ref().is_some_and(|h| h.background) && !is_error {
                continue;
            }
            let Some(m) = self.tools.get_mut(id) else { continue };
            let out = result_text(b.get("content").unwrap_or(&Value::Null));
            m.status = match (is_error, self.cutting) {
                _ if was_declined(&out) => "declined",
                (false, _) => "ok",
                (true, true) => "stopped",
                (true, false) => "failed",
            }
            .into();
            if m.status == "declined" {
                let name = m.meta.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                let now = tool_summary(&name, self.tool_inputs.get(id).unwrap_or(&Value::Null), false);
                m.text = now.clone();
                m.meta["summary"] = json!(now);
            }
            m.meta["output"] = json!(truncate_chars(&out, 4000));
            let _ = self.state.db.upsert_message(m);
            self.state.emit_message(false, m);
            if let Some(h) = helper {
                h.step.clear();
                h.state = match m.status.as_str() {
                    "ok" => "done",
                    "failed" => "failed",
                    _ => "stopped",
                };
            }
        }
    }

    async fn working_again(&mut self) {
        let rested = std::mem::take(&mut self.resting);
        let done = std::mem::take(&mut self.shown_done);
        if !rested && !done {
            return;
        }
        if done {
            self.state.finishing.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.bot_id);
        }
        set_activity(&self.state, &self.bot_id, Some(("thinking", "Thinking"))).await;
        self.state.emit_bot(&self.bot_id).await;
    }

    async fn helper_started(&mut self, v: &Value) {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("");
        let nested = v.get("parent_task_id").is_some_and(|p| !p.is_null())
            || v.get("spawn_depth").and_then(Value::as_u64).unwrap_or(1) > 1;
        if s("task_type") != "local_agent" || s("task_id").is_empty() || nested {
            return;
        }
        let background = v.get("is_backgrounded").and_then(Value::as_bool).unwrap_or(false);
        let tool = match self.helpers.iter_mut().find(|h| h.task == s("task_id")) {
            Some(h) => {
                h.state = "working";
                h.step.clear();
                h.background |= background;
                h.tool.clone()
            }
            None => {
                let tool = if self.tools.contains_key(s("tool_use_id")) { s("tool_use_id").to_string() } else { String::new() };
                let name = truncate_chars(s("description"), 60);
                self.helpers.push(Helper { task: s("task_id").into(), tool: tool.clone(), name, step: String::new(), state: "working", background });
                tool
            }
        };
        if let Some(m) = self.tools.get_mut(&tool).filter(|m| m.status != "running") {
            m.status = "running".into();
            let _ = self.state.db.upsert_message(m);
            self.state.emit_message(false, m);
        }
        self.show_helpers().await;
    }

    async fn helper_step(&mut self, v: &Value) {
        let task = v.get("task_id").and_then(Value::as_str).unwrap_or("");
        let Some(h) = self.helpers.iter_mut().find(|h| h.task == task) else { return };
        h.state = "working";
        h.step = activity_for(v.get("last_tool_name").and_then(Value::as_str).unwrap_or("")).1;
        self.show_helpers().await;
    }

    async fn helper_ended(&mut self, v: &Value) {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("");
        let Some(h) = self.helpers.iter_mut().find(|h| h.task == s("task_id") && h.background) else { return };
        h.step.clear();
        h.state = match s("status") {
            "completed" => "done",
            "failed" => "failed",
            _ => "stopped",
        };
        if let Some(m) = self.tools.get_mut(&h.tool) {
            m.status = match h.state {
                "done" => "ok",
                other => other,
            }
            .into();
            m.meta["output"] = json!(truncate_chars(s("summary"), 4000));
            let _ = self.state.db.upsert_message(m);
            self.state.emit_message(false, m);
        }
        self.show_helpers().await;
    }

    async fn background_changed(&mut self, v: &Value) {
        let tasks: Vec<&Value> = v
            .get("tasks")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter(|t| t.get("parent_task_id").is_none_or(Value::is_null)).collect())
            .unwrap_or_default();
        let is_helper = |t: &Value| t.get("task_type").and_then(Value::as_str) == Some("local_agent");
        self.other_work = tasks.iter().filter(|t| !is_helper(t)).count();
        for h in self.helpers.iter_mut().filter(|h| h.background && h.state == "working") {
            if !tasks.iter().any(|t| t.get("task_id").and_then(Value::as_str) == Some(h.task.as_str())) {
                h.state = "stopped";
                h.step.clear();
            }
        }
        self.show_helpers().await;
    }

    fn waiting_for(&self) -> Option<String> {
        match self.helpers.iter().filter(|h| h.state == "working").count() {
            0 if self.other_work > 0 => Some("Waiting for a background command".into()),
            0 => None,
            1 => Some("A helper is working".into()),
            n => Some(format!("{n} helpers working")),
        }
    }

    async fn show_helpers(&mut self) {
        let list: Vec<Value> = self
            .helpers
            .iter()
            .map(|h| json!({ "name": crate::vault::redact(&h.name), "step": h.step, "state": h.state }))
            .collect();
        let changed = {
            let mut map = self.state.helpers.lock().unwrap_or_else(|e| e.into_inner());
            let list = json!(list);
            if self.helpers.is_empty() || map.get(&self.bot_id) == Some(&list) {
                false
            } else {
                map.insert(self.bot_id.clone(), list);
                true
            }
        };
        if self.resting {
            let label = self.waiting_for();
            let a = label.as_deref().map_or(("thinking", "Thinking"), |l| ("working", l));
            set_activity(&self.state, &self.bot_id, Some(a)).await;
        }
        if changed {
            self.state.emit_bot(&self.bot_id).await;
        }
    }

    fn rate_limit(&self, info: &Value) {
        if info.is_null() {
            return;
        }
        let rl = json!({
            "utilization": info.get("utilization").and_then(Value::as_f64).unwrap_or(0.0),
            "resets_at": info.get("resetsAt").and_then(Value::as_i64).unwrap_or(0),
            "window": info.get("rateLimitType").and_then(Value::as_str).unwrap_or(""),
            "status": info.get("status").and_then(Value::as_str).unwrap_or(""),
        });
        self.state.db.kv_set("rate_limit", &rl.to_string());
        let usage = usage_json(&self.state);
        self.state.emit("usage.updated", json!({ "usage": usage }));
    }

    async fn result(&mut self, v: &Value) {
        self.got_result = true;
        self.set_session(v);

        let (kind, model) = match self.mode.routine() {
            Some(rt) => ("routine", rt.model.as_str()),
            None => ("chat", ""),
        };
        let cost = record_usage(&self.state, &self.bot_id, v, kind, model, true);
        if let Some(rt) = self.mode.routine() {
            rt.log().cost += cost;
        }

        let is_error = v.get("is_error").and_then(Value::as_bool).unwrap_or(false)
            || v.get("subtype").and_then(Value::as_str).is_some_and(|s| s != "success");
        for t in std::mem::take(&mut self.synthetic) {
            if !is_error {
                self.post_text(&t, false).await;
            }
        }
        if is_error {
            let text = v
                .get("result")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    v.get("errors")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"))
                })
                .unwrap_or_default();
            if resume_failed(&text) {
                self.resume_failed = true;
                return;
            }
            self.error = Some(if text.trim().is_empty() {
                format!("The run ended early ({}).", v.get("subtype").and_then(Value::as_str).unwrap_or("error"))
            } else {
                text
            });
        } else {
            self.flush_held().await;
            self.post_waiting().await;
            if self.waiting_for().is_some() {
                self.resting = true;
                self.show_helpers().await;
                return;
            }
            self.shown_done = true;
            self.state.finishing.lock().unwrap_or_else(|e| e.into_inner()).insert(self.bot_id.clone());
            self.state.emit_bot(&self.bot_id).await;
        }
    }

    pub(crate) fn cleanup(&mut self) {
        self.live.clear();
    }

    pub(crate) async fn finish(&mut self, end: End, success: bool, stderr: &str) -> Option<Failure> {
        if !self.got_result {
            for t in std::mem::take(&mut self.synthetic) {
                self.post_text(&t, false).await;
            }
        }
        self.flush_held().await;
        let ids: Vec<String> = self.live.keys().cloned().collect();
        for id in ids {
            self.finalize(&id).await;
        }
        self.post_waiting().await;
        let cut_off = if matches!(end, End::Stopped | End::Steered | End::Stuck) { "stopped" } else { "failed" };
        for (id, m) in self.tools.iter_mut() {
            if m.status == "running" {
                m.status = cut_off.into();
                let name = m.meta.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                let now = tool_summary(&name, self.tool_inputs.get(id).unwrap_or(&Value::Null), false);
                m.text = now.clone();
                m.meta["summary"] = json!(now);
                let _ = self.state.db.upsert_message(m);
                self.state.emit_message(false, m);
            }
        }
        match end {
            End::Stuck => {
                add_event(
                    &self.state,
                    &self.chat,
                    "Stopped: no progress for 15 minutes. Send a message to try again.",
                    json!({"kind": "stuck"}),
                );
                None
            }
            End::Stopped | End::Steered if self.mode.group_id().is_some() => None,
            End::Stopped => {
                add_simple(&self.state, &self.chat, "system", "Stopped");
                None
            }
            End::Steered => {
                add_event(&self.state, &self.chat, "Stopped to read your new message", json!({"kind": "steered"}));
                None
            }
            End::Finished => {
                if let Some(e) = self.error.take() {
                    Some(Failure::from_text(&e, false))
                } else if !self.got_result && !success {
                    let tail = truncate_chars(stderr.trim(), 1500);
                    let msg = if tail.is_empty() {
                        "Claude Code stopped unexpectedly.".to_string()
                    } else {
                        format!("Claude Code stopped unexpectedly:\n\n{tail}")
                    };
                    let mut f = Failure::from_text(&msg, false);
                    if f.code == Code::Other {
                        f.code = if self.saw_init { Code::Crashed } else { Code::Setup };
                    }
                    Some(f)
                } else {
                    None
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narration_is_status_and_text_for_the_user_is_a_message() {
        for status in [
            "Checking the Vault for a Discord login.",
            "The open didn't navigate; trying again via the address bar.",
            "Four files. Opening them one at a time, starting with the first.",
            "Fresh page, empty field. Typing the email and pressing Next once more.",
            "YouTube loads. Opening the search box.",
        ] {
            assert!(is_note(status), "{status}");
        }
        for message in [
            "Re-reading each file one at a time with your new rules: 100% cotton, under $100, heavyweight.",
            "Yep, you can watch my screen live in the app. I'll try a different way in.",
            "Everything matches what you approved, just $8 cheaper. Placing the order.",
            "Got it, you'll get only items that check out.",
            "Which size should I pick?",
            "- Found two tees",
            "Found it.\n\nOpening it.",
            "",
        ] {
            assert!(!is_note(message), "{message}");
        }
        assert!(!is_note(&"a".repeat(281)));
    }
}
