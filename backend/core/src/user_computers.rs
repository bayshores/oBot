//! The user's own computers as places a Bot can work: the Mac or PC they chat from, when its oBot
//! app has "Let Bots work on this Mac" turned on (the other side of this is `this_computer.rs`).
//!
//! That computer can't be reached from here, so it polls `/api/my-computer/poll`, runs typed
//! `ComputerRequest` actions, and posts `ComputerReply` / `JobDoneNotice` back.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::{oneshot, Notify};

use crate::review::Place;
use crate::db::Bot;
use crate::jobs::{format_wakeup, status_verb_kind};
use crate::state::Shared;
use crate::this_computer::{
    ComputerAction, ComputerHello, ComputerReply, ComputerRequest, JobDoneNotice, PollResponse,
    MAX_FILE_BYTES,
};
use crate::util::{
    json_str, new_id, now_ms, resolve_bot_path, resolve_in_workdir, safe_filename, truncate_chars,
};

/// A computer counts as online while it asked for work this recently.
const ONLINE_MS: i64 = 40_000;
/// How long a request may wait to be picked up before the Bot is told the computer didn't answer.
const PICKUP: Duration = Duration::from_secs(20);
const DENIED: &str = "The user said no to this action. Don't retry it; ask them in the chat if you're unsure what to do.";

/// What a computer said about itself (`/api/my-computer/hello`).
#[derive(Clone, Debug, Default)]
pub struct Info {
    pub name: String,
    /// "Mac", "Windows PC", "Linux PC"
    pub platform: String,
    pub enabled: bool,
    /// The Bots' own folder there; each Bot works in `<home>/<its name>`.
    pub home: String,
    pub folders: Vec<String>,
    /// Its commands can't leave the folders (macOS). Without it every command asks first.
    pub sandbox: bool,
}

struct Slot {
    info: Info,
    last_poll: i64,
    queue: VecDeque<ComputerRequest>,
    cancels: Vec<String>,
    wake: Arc<Notify>,
}

/// A file being copied with a request, and the Bot's working folder it must stay in.
enum FileJob {
    ToBot { path: PathBuf, workdir: PathBuf },
    FromBot { path: PathBuf, workdir: PathBuf },
}

fn check_workdir_file(workdir: &Path, p: &Path) -> Result<PathBuf, String> {
    let outside = || format!("{} isn't in your working folder ({}). my_computer_copy copies from and to your working folder only.", p.display(), workdir.display());
    if p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(outside());
    }
    resolve_in_workdir(workdir, &p.to_string_lossy()).map_err(|_| outside())
}

struct Pending {
    device: String,
    reply: oneshot::Sender<(bool, String)>,
    file: Option<FileJob>,
}

#[derive(Default)]
pub struct Registry {
    computers: Mutex<HashMap<String, Slot>>,
    pending: Mutex<HashMap<String, Pending>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn online(s: &Slot) -> bool {
    now_ms() - s.last_poll < ONLINE_MS
}

/// `<home>/<Bot name>` on a computer whose kind of paths we only know from the text.
fn bot_folder(info: &Info, bot: &str) -> String {
    let sep = if info.home.contains('\\') && !info.home.contains('/') { '\\' } else { '/' };
    format!("{}{sep}{}", info.home.trim_end_matches(['/', '\\']), crate::this_computer::safe_folder_name(bot))
}

// ---------------------------------------------------------------- the computer's side (routes in api.rs)

/// The computer says whether Bots may work on it, and where.
pub async fn hello(st: &Shared, device: &str, body: &Value) {
    let msg: ComputerHello = serde_json::from_value(body.clone()).unwrap_or_default();
    let info = Info {
        name: truncate_chars(msg.name.trim(), 60),
        platform: truncate_chars(msg.platform.trim(), 30),
        enabled: msg.enabled,
        home: truncate_chars(msg.home.trim(), 400),
        folders: msg.folders.into_iter().take(30).map(|f| truncate_chars(&f, 400)).collect(),
        sandbox: msg.sandbox,
    };
    let platform = info.platform.clone();
    let dev = device.to_string();
    if !platform.is_empty() {
        let _ = st
            .update_config(move |cfg| {
                if let Some(d) = cfg.devices.iter_mut().find(|d| d.id == dev && d.platform != platform) {
                    d.platform = platform;
                }
                Ok(())
            })
            .await;
    }
    {
        let mut all = lock(&st.user_computers.computers);
        match all.get_mut(device) {
            Some(slot) => slot.info = info,
            None => {
                all.insert(device.to_string(), Slot { info, last_poll: 0, queue: VecDeque::new(), cancels: vec![], wake: Arc::new(Notify::new()) });
            }
        }
    }
    st.emit("devices.updated", json!({}));
}

/// The computer asks for work: answers at once when there is some, else after `wait` seconds.
pub async fn poll(st: &Shared, device: &str, wait: u64) -> Value {
    let take = |slot: &mut Slot| {
        slot.last_poll = now_ms();
        PollResponse { hello: false, requests: slot.queue.drain(..).collect(), cancel: std::mem::take(&mut slot.cancels) }
    };
    let wake = {
        let mut all = lock(&st.user_computers.computers);
        let Some(slot) = all.get_mut(device) else {
            return serde_json::to_value(PollResponse { hello: true, ..Default::default() }).unwrap_or_default();
        };
        if !slot.queue.is_empty() || !slot.cancels.is_empty() {
            return serde_json::to_value(take(slot)).unwrap_or_default();
        }
        slot.last_poll = now_ms();
        slot.wake.clone()
    };
    tokio::select! {
        _ = wake.notified() => {}
        _ = tokio::time::sleep(Duration::from_secs(wait.clamp(1, 30))) => {}
    }
    let resp = match lock(&st.user_computers.computers).get_mut(device) {
        Some(slot) => take(slot),
        None => PollResponse { hello: true, ..Default::default() },
    };
    serde_json::to_value(resp).unwrap_or_default()
}

/// The computer's answer to a request.
pub fn reply(st: &Shared, device: &str, body: &Value) {
    let Ok(r) = serde_json::from_value::<ComputerReply>(body.clone()) else { return };
    let mut pending = lock(&st.user_computers.pending);
    if pending.get(&r.id).is_some_and(|p| p.device == device) {
        if let Some(p) = pending.remove(&r.id) {
            let _ = p.reply.send((r.ok, r.text));
        }
    }
}

/// The computer sends the bytes of a file a Bot is copying into its own folder.
pub async fn file_in(st: &Shared, device: &str, id: &str, bytes: &[u8]) -> Result<(), String> {
    let dest = match lock(&st.user_computers.pending).get(id) {
        Some(Pending { device: d, file: Some(FileJob::ToBot { path, workdir }), .. }) if d == device => check_workdir_file(workdir, path)?,
        _ => return Err("No copy is waiting for this file.".into()),
    };
    tokio::fs::write(&dest, bytes).await.map_err(|e| e.to_string())
}

/// The computer fetches the bytes of a file a Bot is copying to it.
pub async fn file_out(st: &Shared, device: &str, id: &str) -> Result<Vec<u8>, String> {
    let src = match lock(&st.user_computers.pending).get(id) {
        Some(Pending { device: d, file: Some(FileJob::FromBot { path, workdir }), .. }) if d == device => check_workdir_file(workdir, path)?,
        _ => return Err("No copy is waiting for this file.".into()),
    };
    tokio::fs::read(&src).await.map_err(|e| e.to_string())
}

/// A background command on the computer ended: tell the chat and wake its Bot.
pub async fn job_done(st: &Shared, device: &str, body: &Value) {
    let notice: JobDoneNotice = serde_json::from_value(body.clone()).unwrap_or_default();
    let Ok(Some(bot)) = st.db.get_bot(&notice.bot_id) else { return };
    let name = lock(&st.user_computers.computers).get(device).map(|c| c.info.name.clone()).unwrap_or_else(|| "the user's computer".into());
    let (verb, kind) = status_verb_kind(&notice.status, "was interrupted because the oBot app there was closed");
    let job_name = truncate_chars(&notice.name, 80);
    crate::runner::add_event(st, &bot.id, &format!("Background command on {name} {verb}: {job_name}"), json!({"kind": kind, "job_id": notice.job_id}));
    let headline = format!("Your background command \"{job_name}\" (job {}) on the user's computer {name} {verb}.", truncate_chars(&notice.job_id, 20));
    let redacted_tail = crate::vault::redact(&truncate_chars(&notice.tail, 6000));
    let prompt = format_wakeup(
        "my_computer_job",
        &headline,
        notice.exit_code,
        &notice.command,
        "",
        &redacted_tail,
        "Carry on with what you started it for. If it failed, look at the output and decide whether to fix and retry.",
    );
    crate::runner::enqueue(st, &bot.id, prompt).await;
}

/// The paired device was removed: its computer goes with it.
pub fn forget(st: &Shared, device: &str) {
    lock(&st.user_computers.computers).remove(device);
    lock(&st.user_computers.pending).retain(|_, p| p.device != device);
}

/// For Settings › Paired devices: device id -> `{enabled, online, home, folders}`.
pub fn views(st: &Shared) -> HashMap<String, Value> {
    lock(&st.user_computers.computers)
        .iter()
        .map(|(id, s)| (id.clone(), json!({ "enabled": s.info.enabled, "online": s.info.enabled && online(s), "home": s.info.home, "folders": s.info.folders })))
        .collect()
}

/// What a Bot is told when the user writes from this device: whether it can work there, and where.
pub fn note_for(st: &Shared, device: &str, bot_name: &str) -> String {
    match lock(&st.user_computers.computers).get(device).map(|s| s.info.clone()) {
        Some(i) if i.enabled => {
            let others = if i.folders.is_empty() { String::new() } else { format!(" Other folders there: {}.", i.folders.join(", ")) };
            format!(" You can work there with the my_computer tools. Your folder there: {}.{others} Another folder there: use its full path, and oBot asks the user to open it.", bot_folder(&i, bot_name))
        }
        Some(_) => " You can't work there: \"Let Bots work on this computer\" is off in its oBot app (Settings › Computer).".into(),
        None => String::new(),
    }
}

// ---------------------------------------------------------------- the Bot's side: tools

pub fn tool_definitions() -> Vec<Value> {
    let computer = json!({"type": "string", "description": "Its name, when the user has several"});
    vec![
        json!({"name": "my_computers",
               "description": "List the user's own computers you can work on with the my_computer tools: name, system, online or not, and the folders you may use there.",
               "inputSchema": {"type": "object", "properties": {}}}),
        json!({"name": "my_computer_run",
               "description": "Run a shell command on the user's own computer (not yours), for work that belongs there: their files and projects on their Mac or PC. Runs in your folder on that computer unless you give cwd. Returns the exit code and output. For anything over a couple of minutes use background: true (you're woken up when it ends).",
               "inputSchema": {"type": "object", "properties": {
                   "command": {"type": "string"},
                   "cwd": {"type": "string", "description": "Folder to run in (full path). A folder not open to you yet: oBot asks the user to open it"},
                   "timeout_s": {"type": "integer", "description": "Default 120, max 600"},
                   "background": {"type": "boolean"},
                   "name": {"type": "string", "description": "Short name for a background command"},
                   "max_minutes": {"type": "integer", "description": "Stop a background command after this long (default 120, max 1440)"},
                   "computer": computer
               }, "required": ["command"]}}),
        json!({"name": "my_computer_read",
               "description": "Read a text file, or list a folder, on the user's own computer.",
               "inputSchema": {"type": "object", "properties": {
                   "path": {"type": "string", "description": "Full path, or relative to your folder there"},
                   "offset": {"type": "integer", "description": "First line to read (default 1)"},
                   "limit": {"type": "integer", "description": "How many lines (default and max 2000)"},
                   "computer": computer
               }, "required": ["path"]}}),
        json!({"name": "my_computer_write",
               "description": "Create or replace a text file on the user's own computer.",
               "inputSchema": {"type": "object", "properties": {
                   "path": {"type": "string", "description": "Full path, or relative to your folder there"},
                   "content": {"type": "string"},
                   "computer": computer
               }, "required": ["path", "content"]}}),
        json!({"name": "my_computer_copy",
               "description": "Copy one file (any type, up to 100 MB) between your working folder and the user's own computer.",
               "inputSchema": {"type": "object", "properties": {
                   "to": {"type": "string", "enum": ["computer", "bot"], "description": "computer: from your working folder to their computer. bot: from their computer to your working folder."},
                   "source": {"type": "string"},
                   "destination": {"type": "string", "description": "A file path, or a folder to keep the file's name"},
                   "computer": computer
               }, "required": ["to", "source", "destination"]}}),
        json!({"name": "my_computer_job",
               "description": "Show the latest output of a background command you started on the user's computer, or stop it.",
               "inputSchema": {"type": "object", "properties": {
                   "job_id": {"type": "string"},
                   "stop": {"type": "boolean"},
                   "computer": computer
               }, "required": ["job_id"]}}),
    ]
}

pub fn is_tool(name: &str) -> bool {
    name == "my_computers" || name.starts_with("my_computer_")
}

pub fn waits_for_user(name: &str) -> bool {
    name.starts_with("my_computer_")
}

fn ago(ms: i64) -> String {
    let mins = (now_ms() - ms) / 60_000;
    match mins {
        _ if ms == 0 => "not since oBot started here".into(),
        0 => "under a minute ago".into(),
        1 => "a minute ago".into(),
        m if m < 120 => format!("{m} minutes ago"),
        m => format!("{} hours ago", m / 60),
    }
}

const NONE_SHARED: &str = "The user hasn't let Bots work on any of their own computers. They can turn it on in the oBot app on that \
                           computer (Settings › Computer › \"Let Bots work on this Mac\"). Until then, do the work on your own computer \
                           and send them files with send_file.";

fn pick(st: &Shared, bot: &Bot, args: &Value) -> Result<(String, Info), String> {
    let all = lock(&st.user_computers.computers);
    let shared: Vec<(&String, &Slot)> = all.iter().filter(|(_, c)| c.info.enabled).collect();
    if shared.is_empty() { return Err(NONE_SHARED.into()); }
    let names = || shared.iter().map(|(_, c)| c.info.name.clone()).collect::<Vec<_>>().join(", ");
    let want = json_str(args, "computer");
    let found = if !want.is_empty() {
        shared.iter().find(|(id, c)| c.info.name.eq_ignore_ascii_case(want) || id.as_str() == want).ok_or_else(|| format!("No computer called \"{want}\". The user's computers you can work on: {}.", names()))?
    } else {
        let from = st.db.kv_get(&crate::runner::from_device_key(&st.chat_of(&bot.id).0)).unwrap_or_default();
        match shared.iter().find(|(id, _)| **id == from) {
            Some(x) => x,
            None if shared.len() == 1 => &shared[0],
            None => return Err(format!("Say which computer: {}.", names())),
        }
    };
    let (id, slot) = *found;
    if !online(slot) {
        return Err(format!(
            "{} is offline: the oBot app there isn't open, or it has no connection (last seen {}). Nothing was done. \
             Tell the user, or do it on your own computer if that works for what they asked.",
            slot.info.name, ago(slot.last_poll)
        ));
    }
    Ok((id.clone(), slot.info.clone()))
}

struct Cancel {
    st: Shared,
    device: String,
    id: String,
    done: bool,
}

impl Drop for Cancel {
    fn drop(&mut self) {
        if self.done { return; }
        lock(&self.st.user_computers.pending).remove(&self.id);
        if let Some(slot) = lock(&self.st.user_computers.computers).get_mut(&self.device) {
            let before = slot.queue.len();
            slot.queue.retain(|r| r.id != self.id);
            if slot.queue.len() == before {
                slot.cancels.push(self.id.clone());
                slot.wake.notify_one();
            }
        }
    }
}

async fn request(st: &Shared, device: &str, info: &Info, bot: &Bot, action: ComputerAction, wait: Duration, file: Option<FileJob>) -> Result<String, String> {
    let id = new_id();
    let req = ComputerRequest { id: id.clone(), bot: bot.name.clone(), bot_id: bot.id.clone(), action };
    let (tx, mut rx) = oneshot::channel();
    lock(&st.user_computers.pending).insert(id.clone(), Pending { device: device.to_string(), reply: tx, file });
    let mut guard = Cancel { st: st.clone(), device: device.to_string(), id: id.clone(), done: false };
    {
        let mut all = lock(&st.user_computers.computers);
        let Some(slot) = all.get_mut(device) else { return Err(format!("{} is no longer paired with oBot.", info.name)) };
        slot.queue.push_back(req);
        slot.wake.notify_one();
    }
    let answer = tokio::select! {
        r = &mut rx => Some(r),
        _ = tokio::time::sleep(PICKUP) => None,
    };
    let answer = match answer {
        Some(r) => r,
        None => {
            let waiting = lock(&st.user_computers.computers).get(device).is_some_and(|slot| slot.queue.iter().any(|r| r.id == id));
            if waiting {
                return Err(format!("{} didn't answer, so nothing was done. The oBot app there may have just closed or lost its connection. Tell the user, or do it on your own computer.", info.name));
            }
            match tokio::time::timeout(wait, &mut rx).await {
                Ok(r) => r,
                Err(_) => return Err(format!("{} took too long to answer and was told to stop. Check what was done before trying again.", info.name)),
            }
        }
    };
    guard.done = true;
    match answer {
        Ok((true, text)) => Ok(crate::vault::redact(&text)),
        Ok((false, text)) => Err(crate::vault::redact(&text)),
        Err(_) => Err("The request was stopped.".into()),
    }
}

fn place(info: &Info, bot: &Bot, open: Option<String>) -> Place {
    let mut folders = vec![bot_folder(info, &bot.name)];
    folders.extend(info.folders.iter().cloned());
    Place { name: info.name.clone(), kind: if info.platform.is_empty() { "computer".into() } else { info.platform.clone() }, folders, open }
}

fn needs_folder(info: &Info, path: &str, is_file: Option<bool>) -> Option<String> {
    let windows = path.contains('\\');
    let plain = path.trim().replace("\\\\?\\UNC\\", "\\\\").replace("\\\\?\\", "").replace('\\', "/");
    let unix = plain.starts_with('/');
    let drive = plain.as_bytes().get(1) == Some(&b':') && plain.as_bytes()[0].is_ascii_alphabetic() && matches!(plain.as_bytes().get(2), Some(b'/') | None);
    if !unix && !drive { return None; }
    let parts = |p: &str| -> Option<Vec<String>> {
        let mut out: Vec<String> = vec![];
        for c in p.split('/').filter(|c| !c.is_empty() && *c != ".") {
            if c == ".." { out.pop()?; } else { out.push(c.to_string()); }
        }
        Some(out)
    };
    let mut want = parts(&plain)?;
    let fold = |v: &[String]| -> Vec<String> { if info.platform.starts_with("Linux") { v.to_vec() } else { v.iter().map(|c| c.to_lowercase()).collect() } };
    let open = std::iter::once(&info.home).chain(&info.folders).filter_map(|f| parts(&f.replace("\\\\?\\UNC\\", "\\\\").replace("\\\\?\\", "").replace('\\', "/")));
    let target = fold(&want);
    if open.into_iter().any(|f| !f.is_empty() && target.starts_with(&fold(&f))) { return None; }
    let file = is_file.unwrap_or_else(|| !path.trim_end().ends_with(['/', '\\']) && want.last().is_some_and(|n| n.contains('.')));
    if file { want.pop(); }
    if want.len() < if drive { 2 } else { 1 } { return None; }
    Some(if windows { want.join("\\") } else if drive { want.join("/") } else { format!("/{}", want.join("/")) })
}

/// Ask permission for an action on the user's computer. Does NOT optimistically add `open` to
/// `slot.info.folders`: the remote computer's own `hello` reports the folder once `add_folder` succeeds.
async fn allowed(st: &Shared, bot: &Bot, info: &Info, tool: &str, input: &Value, is_command: bool, open: Option<String>) -> Result<(), String> {
    let place = place(info, bot, open);
    let ok = crate::review::check_permission_at(st, &bot.id, &format!("mcp__obot__{tool}"), input, is_command && !info.sandbox, Some(&place))
        .await
        .map_err(|e| e.to_string())?;
    if !ok { return Err(DENIED.into()); }
    Ok(())
}

pub async fn tool(st: &Shared, bot: &Bot, name: &str, args: &Value) -> Result<String, String> {
    if name == "my_computers" {
        let all = lock(&st.user_computers.computers);
        let rows: Vec<String> = all
            .values()
            .filter(|c| c.info.enabled)
            .map(|c| {
                let others = if c.info.folders.is_empty() { String::new() } else { format!("; other folders: {}", c.info.folders.join(", ")) };
                let state = if online(c) { "online".to_string() } else { format!("offline, last seen {}", ago(c.last_poll)) };
                format!("- {} ({}, {state}): your folder {}{others}", c.info.name, c.info.platform, bot_folder(&c.info, &bot.name))
            })
            .collect();
        return if rows.is_empty() { Ok(NONE_SHARED.into()) } else { Ok(rows.join("\n")) };
    }
    let (device, info) = pick(st, bot, args)?;
    match name {
        "my_computer_run" => {
            let command = json_str(args, "command");
            if command.is_empty() { return Err("Give a command.".into()); }
            let background = args.get("background").and_then(Value::as_bool) == Some(true);
            let secs = args.get("timeout_s").and_then(Value::as_u64).unwrap_or(120).clamp(1, 600);
            let max_minutes = args.get("max_minutes").and_then(Value::as_u64);
            let cwd = json_str(args, "cwd");
            let mut input = json!({ "command": command, "computer": info.name });
            if !cwd.is_empty() { input["cwd"] = json!(cwd); }
            if background { input["background"] = json!(true); }
            allowed(st, bot, &info, name, &input, true, needs_folder(&info, cwd, Some(false))).await?;
            let action = ComputerAction::Run {
                command: command.to_string(),
                cwd: cwd.to_string(),
                timeout_s: Some(secs),
                background,
                name: json_str(args, "name").to_string(),
                max_minutes,
            };
            request(st, &device, &info, bot, action, Duration::from_secs(if background { 60 } else { secs + 30 }), None).await
        }
        "my_computer_read" => {
            let path = json_str(args, "path");
            if let Some(open) = needs_folder(&info, path, None) {
                allowed(st, bot, &info, name, &json!({ "path": path, "computer": info.name }), false, Some(open)).await?;
            }
            let action = ComputerAction::Read {
                path: path.to_string(),
                offset: args.get("offset").and_then(Value::as_u64),
                limit: args.get("limit").and_then(Value::as_u64),
            };
            request(st, &device, &info, bot, action, Duration::from_secs(60), None).await
        }
        "my_computer_write" => {
            let (path, content) = (json_str(args, "path"), args.get("content").and_then(Value::as_str).unwrap_or(""));
            if path.is_empty() { return Err("Give a path.".into()); }
            let input = json!({ "path": path, "content": content, "computer": info.name });
            allowed(st, bot, &info, name, &input, false, needs_folder(&info, path, Some(true))).await?;
            let action = ComputerAction::Write { path: path.to_string(), content: content.to_string() };
            request(st, &device, &info, bot, action, Duration::from_secs(60), None).await
        }
        "my_computer_copy" => copy(st, bot, &device, &info, args).await,
        "my_computer_job" => {
            let action = ComputerAction::Job {
                job_id: json_str(args, "job_id").to_string(),
                stop: args.get("stop").and_then(Value::as_bool) == Some(true),
            };
            request(st, &device, &info, bot, action, Duration::from_secs(30), None).await
        }
        _ => Err(format!("Unknown tool {name}")),
    }
}

async fn copy(st: &Shared, bot: &Bot, device: &str, info: &Info, args: &Value) -> Result<String, String> {
    let (source, destination) = (json_str(args, "source"), json_str(args, "destination"));
    if source.is_empty() || destination.is_empty() { return Err("Give a source and a destination.".into()); }
    let workdir = PathBuf::from(&bot.workdir);
    match json_str(args, "to") {
        "computer" => {
            let src = resolve_bot_path(&workdir, source);
            let meta = std::fs::metadata(&src).map_err(|_| format!("There is no file {} on your computer.", src.display()))?;
            let src = check_workdir_file(&workdir, &src)?;
            if !meta.is_file() { return Err(format!("{} is a folder. Copy files one at a time, or zip the folder first.", src.display())); }
            if meta.len() > MAX_FILE_BYTES {
                return Err(format!("{} is too big to copy ({} bytes; the limit is {} MB).", src.display(), meta.len(), MAX_FILE_BYTES / 1024 / 1024));
            }
            let input = json!({ "to": "computer", "source": src.to_string_lossy(), "destination": destination, "computer": info.name });
            allowed(st, bot, info, "my_computer_copy", &input, false, needs_folder(info, destination, None)).await?;
            let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let action = ComputerAction::Receive { path: destination.to_string(), name };
            let saved = request(st, device, info, bot, action, Duration::from_secs(600), Some(FileJob::FromBot { path: src.clone(), workdir })).await?;
            Ok(format!("Copied {} to {saved}.", src.display()))
        }
        "bot" => {
            let mut dest = resolve_bot_path(&workdir, destination);
            if destination.ends_with(['/', '\\']) || dest.is_dir() {
                dest = dest.join(safe_filename(source));
            }
            // Validate inside working folder via `util::resolve_in_workdir` BEFORE creating any directories.
            let dest = resolve_in_workdir(&workdir, &dest.to_string_lossy()).map_err(|_| "The destination must be inside your working folder.".to_string())?;
            let dir = dest.parent().ok_or("That destination has no folder.")?.to_path_buf();
            std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't make {}: {e}", dir.display()))?;
            let dest = check_workdir_file(&workdir, &dest)?;
            if let Some(open) = needs_folder(info, source, Some(true)) {
                let input = json!({ "to": "bot", "path": source, "source": source, "destination": dest.to_string_lossy(), "computer": info.name });
                allowed(st, bot, info, "my_computer_copy", &input, false, Some(open)).await?;
            }
            let action = ComputerAction::Send { path: source.to_string() };
            let got = request(st, device, info, bot, action, Duration::from_secs(600), Some(FileJob::ToBot { path: dest.clone(), workdir })).await?;
            Ok(format!("Copied {got} to {} in your working folder.", dest.display()))
        }
        _ => Err("\"to\" must be \"computer\" or \"bot\".".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bots_folder_uses_the_computers_own_kind_of_path() {
        let mac = Info { home: "/Users/sam/oBot".into(), ..Default::default() };
        assert_eq!(bot_folder(&mac, "Life Admin"), "/Users/sam/oBot/Life Admin");
        let pc = Info { home: "C:\\Users\\sam\\oBot\\".into(), ..Default::default() };
        assert_eq!(bot_folder(&pc, "../Life Admin"), "C:\\Users\\sam\\oBot\\Life Admin");
    }

    #[cfg(unix)]
    #[test]
    fn copies_stay_in_the_working_folder() {
        use std::os::unix::fs::symlink;
        let d = std::env::temp_dir().join(format!("obot-uc-copy-{}", new_id()));
        let (work, other) = (d.join("work"), d.join("other"));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(work.join("a.txt"), "a").unwrap();
        std::fs::write(other.join("secret"), "s").unwrap();
        assert!(check_workdir_file(&work, &work.join("a.txt")).is_ok());
        assert!(check_workdir_file(&work, &work.join("new.txt")).is_ok());
        assert!(check_workdir_file(&work, &other.join("secret")).is_err());
        symlink(other.join("secret"), work.join("link")).unwrap();
        assert!(check_workdir_file(&work, &work.join("link")).is_err());
        symlink(&other, work.join("dir")).unwrap();
        assert!(check_workdir_file(&work, &work.join("dir/secret")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_full_path_outside_the_open_folders_names_the_folder_to_open() {
        let mac = Info { platform: "Mac".into(), home: "/Users/sam/oBot".into(), folders: vec!["/Users/sam/Code/site".into()], ..Default::default() };
        assert_eq!(needs_folder(&mac, "/Users/sam/oBot/Life Admin/a.md", Some(true)), None);
        assert_eq!(needs_folder(&mac, "/users/SAM/code/site/x/y.md", Some(true)), None);
        assert_eq!(needs_folder(&mac, "/Users/sam/Other/../Code/site/a.md", Some(true)), None);
        for p in ["notes/a.md", "~/Code/x.md", "/../x", "/", ""] {
            assert_eq!(needs_folder(&mac, p, None), None, "{p}");
        }
        assert_eq!(needs_folder(&mac, "/Users/sam/Code/TESCstuff/plan.md", Some(true)).as_deref(), Some("/Users/sam/Code/TESCstuff"));
        assert_eq!(needs_folder(&mac, "/Users/sam/Code/TESCstuff", Some(false)).as_deref(), Some("/Users/sam/Code/TESCstuff"));
        assert_eq!(needs_folder(&mac, "/Users/sam/Code/sitemap", Some(false)).as_deref(), Some("/Users/sam/Code/sitemap"));
        assert_eq!(needs_folder(&mac, "/Users/sam/Docs/tax.pdf", None).as_deref(), Some("/Users/sam/Docs"));
        assert_eq!(needs_folder(&mac, "/Users/sam/Docs", None).as_deref(), Some("/Users/sam/Docs"));
        assert_eq!(needs_folder(&mac, "/Users/sam/proj.v2/", None).as_deref(), Some("/Users/sam/proj.v2"));
        let pc = Info { platform: "Windows PC".into(), home: "\\\\?\\C:\\Users\\sam\\oBot".into(), folders: vec!["\\\\?\\C:\\Users\\sam\\Code".into()], ..Default::default() };
        assert_eq!(needs_folder(&pc, "C:\\Users\\Sam\\Code\\x.txt", Some(true)), None);
        assert_eq!(needs_folder(&pc, "C:/Users/sam/oBot/a.txt", Some(true)), None);
        assert_eq!(needs_folder(&pc, "C:\\Users\\sam\\Docs\\a.txt", Some(true)).as_deref(), Some("C:\\Users\\sam\\Docs"));
        assert_eq!(needs_folder(&pc, "C:\\a.txt", Some(true)), None);
    }

    #[tokio::test]
    async fn opening_a_folder_waits_for_remote_hello_confirmation() {
        let d = std::env::temp_dir().join(format!("obot-uc-open-{}", new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        st.config.write().await.permission_mode = "allow_all".into();
        let info = Info { name: "proled".into(), platform: "Mac".into(), enabled: true, home: "/Users/sam/oBot".into(), ..Default::default() };
        lock(&st.user_computers.computers).insert("dev".into(), Slot { info: info.clone(), last_poll: now_ms(), queue: VecDeque::new(), cancels: vec![], wake: Arc::new(Notify::new()) });
        let cfg = crate::config::Config { workspace_root: d.join("bots").to_string_lossy().into(), ..Default::default() };
        let bot = crate::bots::build(&st.db, &cfg, &crate::bots::NewBot { name: "Life Admin".into(), ..Default::default() }).unwrap();
        let answer = {
            let st = st.clone();
            tokio::spawn(async move {
                loop {
                    let id = st.approvals.lock().await.keys().next().cloned();
                    if let Some(id) = id {
                        let p = st.approvals.lock().await.remove(&id).unwrap();
                        let card = st.db.get_message(&p.message_id).unwrap().unwrap();
                        let _ = p.reply.send(true);
                        return card.meta;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
        };
        let input = json!({ "path": "/Users/sam/Code/TESCstuff/plan.md", "computer": "proled" });
        let open = needs_folder(&info, "/Users/sam/Code/TESCstuff/plan.md", Some(true));
        allowed(&st, &bot, &info, "my_computer_write", &input, false, open.clone()).await.unwrap();
        let meta = tokio::time::timeout(Duration::from_secs(2), answer).await.expect("a card was shown").unwrap();
        assert_eq!(meta["where"]["open"], "/Users/sam/Code/TESCstuff");
        assert_eq!(meta["proposed_rule"], "", "no \"Always allow\" on a folder card");
        // Must NOT optimistically add folder before the remote computer confirms via `hello`.
        assert!(lock(&st.user_computers.computers)["dev"].info.folders.is_empty());
        // Once remote `add_folder` succeeds and sends `hello`, the folder is known.
        hello(&st, "dev", &json!({
            "name": "proled", "platform": "Mac", "enabled": true, "home": "/Users/sam/oBot",
            "folders": ["/Users/sam/Code/TESCstuff"], "sandbox": true
        })).await;
        let known = lock(&st.user_computers.computers)["dev"].info.clone();
        assert_eq!(known.folders, vec!["/Users/sam/Code/TESCstuff".to_string()]);
        assert_eq!(needs_folder(&known, "/Users/sam/Code/TESCstuff/b.md", Some(true)), None);
        // "Never allow" still says no, without a card.
        st.config.write().await.permission_mode = "never".into();
        assert!(allowed(&st, &bot, &info, "my_computer_write", &input, false, open).await.is_err());
        assert!(st.approvals.lock().await.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn only_my_computer_tools_are_claimed() {
        assert!(is_tool("my_computers") && is_tool("my_computer_run") && !is_tool("computer_click") && !is_tool("my_computerx"));
        assert!(waits_for_user("my_computer_run") && !waits_for_user("my_computers"));
    }
}
