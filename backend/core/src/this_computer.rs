//! This computer as a place where Bots that run on another computer can work
//! (Settings › Computer › "Let Bots work on this Mac"), plus the shared typed wire protocol
//! spoken with `user_computers.rs`.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Notify;

pub(crate) use crate::sandbox::PRIVATE_DOTS;
pub use crate::sandbox::{check_folder, has_sandbox, safe_folder_name};

use crate::jobs::{kill_pgroup, kill_pid_tree, kill_tree, run_to_log, tail, TAIL_LINES};
use crate::sandbox::{
    bot_folder, folder_to_add, open_inside, read_in_jail, resolve, roots as jail_roots,
    safe_rename_inside, sandbox_hint, shell_command, write_in_jail, Roots,
};
use crate::state::Shared;
use crate::util::{http_agent, http_agent_with_timeout, new_id, now_ms, safe_filename, truncate_chars, write_private_atomic};

/// The largest file a Bot may copy to or from this computer.
pub const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
const MAX_COMMAND_CHARS: usize = 20_000;
const DEFAULT_SECONDS: u64 = 120;
const MAX_SECONDS: u64 = 600;
const DEFAULT_JOB_MINUTES: u64 = 120;
const MAX_JOB_MINUTES: u64 = 24 * 60;
const HEAD_BYTES: usize = 10_000;
const TAIL_BYTES: usize = 20_000;
const RETAIN_JOB_MS: i64 = 24 * 3_600_000;
const MAX_RETAINED_JOBS: usize = 100;

static POLL_AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| http_agent_with_timeout(Duration::from_secs(10), Duration::from_secs(45)));
static TRANSFER_AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| http_agent_with_timeout(Duration::from_secs(10), Duration::from_secs(600)));

// ---------------------------------------------------------------- shared wire protocol

fn is_false(b: &bool) -> bool { !*b }

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub(crate) struct ComputerHello {
    pub name: String, pub platform: String, pub os: String, pub enabled: bool,
    pub home: String, pub folders: Vec<String>, pub sandbox: bool, pub version: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(crate) enum ComputerAction {
    Run {
        command: String,
        #[serde(default)] cwd: String,
        #[serde(default)] timeout_s: Option<u64>,
        #[serde(default)] background: bool,
        #[serde(default)] name: String,
        #[serde(default)] max_minutes: Option<u64>,
    },
    Read { path: String, #[serde(default)] offset: Option<u64>, #[serde(default)] limit: Option<u64> },
    Write { path: String, content: String },
    Send { path: String },
    Receive { path: String, #[serde(default)] name: String },
    Job { job_id: String, #[serde(default)] stop: bool },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct ComputerRequest {
    pub id: String, pub bot: String, pub bot_id: String,
    #[serde(flatten)]
    pub action: ComputerAction,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub(crate) struct PollResponse {
    #[serde(skip_serializing_if = "is_false")]
    pub hello: bool,
    pub requests: Vec<ComputerRequest>,
    pub cancel: Vec<String>,
}

/// Wire batch accepted by `poll` so one unknown action kind never drops the whole batch.
#[derive(Deserialize, Default)]
#[serde(default)]
struct PollBatch { hello: bool, requests: Vec<Value>, cancel: Vec<String> }

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct ComputerReply { pub id: String, pub ok: bool, pub text: String }

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub(crate) struct JobDoneNotice {
    pub bot_id: String, pub job_id: String, pub name: String, pub command: String,
    pub status: String, pub exit_code: Option<i64>, pub tail: String,
}

// ---------------------------------------------------------------- settings & helper state

/// Settings › Computer › "Let Bots work on this Mac" (saved in this computer's config.json).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Share {
    pub enabled: bool,
    /// The Bots' own folder here: each Bot works in `<home>/<its name>` unless it names another folder.
    pub home: String,
    /// Other folders the user lets Bots use.
    pub folders: Vec<String>,
}

impl Default for Share {
    fn default() -> Self {
        Self { enabled: false, home: default_home(), folders: vec![] }
    }
}

pub fn default_home() -> String {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join("oBot").to_string_lossy().into_owned()
}

/// The helper's live state.
#[derive(Default)]
pub struct Helper {
    pub changed: Notify,
    said: Mutex<String>,
    status: Mutex<String>,
}

impl Helper {
    pub fn status(&self) -> String { self.status.lock().unwrap_or_else(|e| e.into_inner()).clone() }
    fn set_status(&self, s: &str) { *self.status.lock().unwrap_or_else(|e| e.into_inner()) = s.to_string(); }
}

fn roots(share: &Share) -> Result<Roots, String> {
    jail_roots(&share.home, &share.folders)
}

// ---------------------------------------------------------------- running commands & jobs

type RunningMap = HashMap<String, (Arc<Notify>, Option<u32>)>;
static RUNNING: LazyLock<Mutex<RunningMap>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static JOBS: LazyLock<Mutex<HashMap<String, Job>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Serializes `report_jobs` so concurrent poll ticks and job-exit tasks never double-report.
static REPORT_LOCK: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

fn stop_all() {
    for (stop, _) in RUNNING.lock().unwrap_or_else(|e| e.into_inner()).values() {
        stop.notify_one();
    }
}

/// The app is quitting: what is running ends now, with nothing left to wait for it.
pub fn kill_all() {
    for pid in RUNNING.lock().unwrap_or_else(|e| e.into_inner()).values().filter_map(|(_, pid)| *pid) {
        kill_pid_tree(pid);
    }
}

fn started_at(pid: u32) -> Option<u64> {
    let mut sys = sysinfo::System::new();
    let pid = sysinfo::Pid::from_u32(pid);
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    sys.process(pid).map(|p| p.start_time())
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Job {
    id: String, bot_id: String, name: String, command: String, log: String, status: String,
    exit_code: Option<i64>, pid: Option<u32>,
    #[serde(default)] started: Option<u64>,
    #[serde(default)] finished_at: Option<i64>,
    reported: bool,
}

fn jobs_file(data_dir: &Path) -> PathBuf { data_dir.join("this-computer").join("jobs.json") }

fn evict_old_jobs(jobs: &mut HashMap<String, Job>, now: i64) {
    jobs.retain(|_, j| j.status == "running" || !j.reported || j.finished_at.is_none_or(|t| now - t < RETAIN_JOB_MS));
    let mut done: Vec<(String, i64)> = jobs.iter().filter(|(_, j)| j.status != "running" && j.reported).map(|(id, j)| (id.clone(), j.finished_at.unwrap_or(0))).collect();
    if done.len() > MAX_RETAINED_JOBS {
        done.sort_by_key(|(_, ts)| *ts);
        for (id, _) in done.into_iter().take(jobs.len().saturating_sub(MAX_RETAINED_JOBS)) { jobs.remove(&id); }
    }
}

fn save_jobs(data_dir: &Path) {
    let list: Vec<Job> = {
        let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
        evict_old_jobs(&mut jobs, now_ms());
        jobs.values().filter(|j| j.status == "running" || !j.reported).cloned().collect()
    };
    let _ = write_private_atomic(&jobs_file(data_dir), &serde_json::to_vec(&list).unwrap_or_default());
}

fn recover_jobs(data_dir: &Path) {
    let Ok(text) = std::fs::read(jobs_file(data_dir)) else { return };
    let list: Vec<Job> = serde_json::from_slice(&text).unwrap_or_default();
    let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    for mut j in list {
        if j.status == "running" {
            if let Some(pid) = j.pid.filter(|p| j.started.is_some() && started_at(*p) == j.started) { kill_pid_tree(pid); }
            j.status = "interrupted".into();
            j.finished_at = Some(now_ms());
        }
        jobs.insert(j.id.clone(), j);
    }
}

#[derive(Default)]
struct Capture { head: Vec<u8>, tail: VecDeque<u8>, dropped: usize }

impl Capture {
    fn add(&mut self, mut data: &[u8]) {
        let room = HEAD_BYTES.saturating_sub(self.head.len());
        if room > 0 {
            let n = room.min(data.len());
            self.head.extend_from_slice(&data[..n]);
            data = &data[n..];
        }
        for b in data {
            if self.tail.len() == TAIL_BYTES { self.tail.pop_front(); self.dropped += 1; }
            self.tail.push_back(*b);
        }
    }
    fn text(&self) -> String {
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        let mut s = String::from_utf8_lossy(&self.head).into_owned();
        if self.dropped > 0 { s.push_str(&format!("\n[… {} bytes of output left out …]\n", self.dropped)); }
        s.push_str(&String::from_utf8_lossy(&tail));
        s
    }
}

async fn capture(mut pipe: impl tokio::io::AsyncRead + Unpin, into: Arc<Mutex<Capture>>) {
    let mut buf = vec![0u8; 8192];
    while let Ok(n) = pipe.read(&mut buf).await {
        if n == 0 { break; }
        into.lock().unwrap_or_else(|e| e.into_inner()).add(&buf[..n]);
    }
}

fn this_name() -> String {
    let name = sysinfo::System::host_name().unwrap_or_default();
    let name = name.trim().trim_end_matches(".local");
    if name.is_empty() { "this computer".into() } else { name.to_string() }
}

#[allow(clippy::too_many_arguments)]
async fn run_command(
    st: &Shared, r: &Roots, id: &str, bot: &str, bot_id: &str, command: &str,
    cwd_arg: &str, timeout_s: Option<u64>, background: bool, job_name: &str, max_minutes: Option<u64>,
) -> Result<String, String> {
    let command = command.trim();
    if command.is_empty() { return Err("Give a command.".into()); }
    if command.chars().count() > MAX_COMMAND_CHARS {
        return Err("That command is too long. Split it into smaller steps, or write a script file and run that.".into());
    }
    let cwd = if cwd_arg.trim().is_empty() { bot_folder(r, bot)? } else { resolve(r, bot, cwd_arg)? };
    if !cwd.is_dir() { return Err(format!("There is no folder {}.", cwd.display())); }
    let mut cmd = shell_command(command, &cwd, &r.home, &r.all, &st.data_dir);
    if background { return start_job(st, cmd, bot_id, job_name, command, max_minutes, &cwd); }
    let secs = timeout_s.unwrap_or(DEFAULT_SECONDS).clamp(1, MAX_SECONDS);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start the command: {e}"))?;
    let out = Arc::new(Mutex::new(Capture::default()));
    let readers = [child.stdout.take().map(|p| tokio::spawn(capture(p, out.clone()))), child.stderr.take().map(|p| tokio::spawn(capture(p, out.clone())))];
    let stop = Arc::new(Notify::new());
    let pid = child.id();
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), (stop.clone(), pid));
    let (status, how) = tokio::select! {
        s = child.wait() => (s.ok(), ""),
        _ = stop.notified() => { kill_tree(pid, &mut child).await; (None, "stopped") }
        _ = tokio::time::sleep(Duration::from_secs(secs)) => { kill_tree(pid, &mut child).await; (None, "timeout") }
    };
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    kill_pgroup(pid);
    for r in readers.into_iter().flatten() { let _ = tokio::time::timeout(Duration::from_secs(3), r).await; }
    let output = out.lock().unwrap_or_else(|e| e.into_inner()).text();
    let output = if output.trim().is_empty() { "(no output)".to_string() } else { output };
    let first = match (how, status.and_then(|s| s.code())) {
        ("stopped", _) => "Stopped before it finished.".to_string(),
        ("timeout", _) => format!("Stopped: it was still running after {secs} seconds. For long commands use background: true."),
        (_, Some(code)) => format!("Exit code: {code}"),
        _ => "The command ended without an exit code.".to_string(),
    };
    Ok(format!("On {}, in {}\n{first}\n{output}{}", this_name(), cwd.display(), sandbox_hint(&output)))
}

fn start_job(st: &Shared, mut cmd: Command, bot_id: &str, job_name: &str, command: &str, max_minutes: Option<u64>, cwd: &Path) -> Result<String, String> {
    if JOBS.lock().unwrap_or_else(|e| e.into_inner()).values().filter(|j| j.status == "running").count() >= 5 {
        return Err("5 background commands are already running on this computer. Wait for one to end or stop one.".into());
    }
    let id = new_id()[..8].to_string();
    let dir = st.data_dir.join("this-computer").join("jobs");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let log = dir.join(format!("{id}.log"));
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(false);
    let child = cmd.spawn().map_err(|e| format!("Couldn't start the command: {e}"))?;
    let name = if job_name.trim().is_empty() { truncate_chars(command, 40) } else { truncate_chars(job_name.trim(), 80) };
    let pid = child.id();
    let job = Job {
        id: id.clone(), bot_id: bot_id.trim().to_string(), name: name.clone(),
        command: truncate_chars(command, 500), log: log.to_string_lossy().into_owned(),
        status: "running".into(), exit_code: None, pid, started: pid.and_then(started_at),
        finished_at: None, reported: false,
    };
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), job);
    save_jobs(&st.data_dir);
    let stop = Arc::new(Notify::new());
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), (stop.clone(), pid));
    let minutes = max_minutes.unwrap_or(DEFAULT_JOB_MINUTES).clamp(1, MAX_JOB_MINUTES);
    let (st, jid) = (st.clone(), id.clone());
    tokio::spawn(async move {
        let (status, code) = run_to_log(child, &log, stop, Duration::from_secs(minutes * 60)).await;
        RUNNING.lock().unwrap_or_else(|e| e.into_inner()).remove(&jid);
        if let Some(j) = JOBS.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&jid) {
            j.status = status;
            j.exit_code = code;
            j.finished_at = Some(now_ms());
        }
        save_jobs(&st.data_dir);
        report_jobs(&st).await;
    });
    Ok(format!("Started in the background on {}, in {} (job {id}: \"{name}\"). You'll be woken up when it ends; my_computer_job shows its output so far or stops it.", this_name(), cwd.display()))
}

fn job_tool(bot_id: &str, job_id: &str, stop: bool) -> Result<String, String> {
    let id = job_id.trim();
    let Some(j) = JOBS.lock().unwrap_or_else(|e| e.into_inner()).get(id).filter(|j| j.bot_id == bot_id).cloned() else {
        return Err(format!("No background command with the id \"{id}\" on {}.", this_name()));
    };
    if stop {
        return match RUNNING.lock().unwrap_or_else(|e| e.into_inner()).get(id) {
            Some((n, _)) => { n.notify_one(); Ok(format!("Stopping \"{}\".", j.name)) }
            None => Err(format!("\"{}\" isn't running ({}).", j.name, j.status)),
        };
    }
    let exit = j.exit_code.map(|c| format!(", exit code {c}")).unwrap_or_default();
    Ok(format!("\"{}\" on {}: {}{exit}\nCommand: {}\nLatest output:\n{}", j.name, this_name(), j.status, j.command, tail(&j.log, TAIL_LINES)))
}

// ---------------------------------------------------------------- file transfers

fn send_file(r: &Roots, conn: &Conn, id: &str, bot: &str, path_arg: &str) -> Result<String, String> {
    let path = resolve(r, bot, path_arg)?;
    if !path.exists() { return Err(format!("There is no file {} on {}.", path.display(), this_name())); }
    if path.is_dir() { return Err(format!("{} is a folder. Copy files one at a time, or zip the folder with a command first.", path.display())); }
    let file = open_inside(r, &path, false)?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!("{} is too big to copy ({} bytes; the limit is {} MB).", path.display(), meta.len(), MAX_FILE_BYTES / 1024 / 1024));
    }
    TRANSFER_AGENT
        .post(&format!("{}/api/my-computer/file/{id}", conn.url))
        .set("Authorization", &format!("Bearer {}", conn.token))
        .set("Content-Type", "application/octet-stream")
        .set("Content-Length", &meta.len().to_string())
        .send(file)
        .map_err(|e| format!("The copy didn't get through: {}", http_error(e)))?;
    Ok(format!("{} ({} bytes) from {}", path.display(), meta.len(), this_name()))
}

fn receive_file(r: &Roots, conn: &Conn, id: &str, bot: &str, path_arg: &str, name_arg: &str) -> Result<String, String> {
    let mut path = resolve(r, bot, path_arg)?;
    if path.is_dir() {
        let name = safe_filename(name_arg);
        path = resolve(r, bot, &path.join(name).to_string_lossy())?;
    }
    let dir = path.parent().ok_or("That path has no folder.")?.to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't make {}: {e}", dir.display()))?;
    let resp = TRANSFER_AGENT
        .get(&format!("{}/api/my-computer/file/{id}", conn.url))
        .set("Authorization", &format!("Bearer {}", conn.token))
        .call()
        .map_err(|e| format!("The copy didn't get through: {}", http_error(e)))?;
    let part = dir.join(format!(".obot-copy-{id}"));
    let result = (|| {
        let mut out = open_inside(r, &part, true)?;
        let mut reader = std::io::Read::take(resp.into_reader(), MAX_FILE_BYTES + 1);
        let n = std::io::copy(&mut reader, &mut out).map_err(|e| e.to_string())?;
        if n > MAX_FILE_BYTES {
            return Err(format!("The file is too big to copy (the limit is {} MB).", MAX_FILE_BYTES / 1024 / 1024));
        }
        drop(out);
        let final_path = safe_rename_inside(r, &part, &path)?;
        Ok((n, final_path))
    })();
    match result {
        Ok((n, final_path)) => Ok(format!("{} ({n} bytes) on {}", final_path.display(), this_name())),
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(format!("Couldn't save {}: {e}", path.display()))
        }
    }
}

// ---------------------------------------------------------------- talking to the other computer

#[derive(Clone)]
struct Conn {
    url: String,
    token: String,
}

impl Conn {
    fn post<T: Serialize>(&self, path: &str, body: &T) -> Result<Value, String> {
        let val = serde_json::to_value(body).map_err(|e| e.to_string())?;
        http_agent()
            .post(&format!("{}{path}", self.url))
            .set("Authorization", &format!("Bearer {}", self.token))
            .send_json(val)
            .map_err(http_error)?
            .into_json::<Value>()
            .map_err(|e| e.to_string())
    }
    fn poll(&self, path: &str) -> Result<PollBatch, String> {
        POLL_AGENT
            .get(&format!("{}{path}", self.url))
            .set("Authorization", &format!("Bearer {}", self.token))
            .call()
            .map_err(http_error)?
            .into_json::<PollBatch>()
            .map_err(|e| e.to_string())
    }
}

fn http_error(e: ureq::Error) -> String {
    match e {
        ureq::Error::Status(code, r) => {
            let msg = r.into_json::<Value>().ok().and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string)).unwrap_or_default();
            if msg.is_empty() { format!("the other computer answered {code}") } else { format!("{msg} ({code})") }
        }
        other => other.to_string(),
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

fn hello_body(share: &Share) -> ComputerHello {
    ComputerHello {
        name: this_name(),
        platform: crate::util::platform_name().into(),
        os: sysinfo::System::long_os_version().unwrap_or_default(),
        enabled: share.enabled,
        home: share.home.clone(),
        folders: share.folders.clone(),
        sandbox: has_sandbox(),
        version: crate::VERSION.into(),
    }
}

fn signature(conn: &Conn, share: &Share) -> String {
    let body = serde_json::to_string(&hello_body(share)).unwrap_or_default();
    format!("{}|{}|{body}", conn.url, crate::security::sha256_hex(&conn.token))
}

async fn hello(st: &Shared, conn: &Conn, share: &Share) -> Result<(), String> {
    let (c, body, sig) = (conn.clone(), hello_body(share), signature(conn, share));
    blocking(move || c.post("/api/my-computer/hello", &body)).await?;
    *st.this_computer.said.lock().unwrap_or_else(|e| e.into_inner()) = sig;
    Ok(())
}

async fn connection(st: &Shared) -> Result<(Conn, Share), &'static str> {
    let cfg = st.config.read().await;
    let c = &cfg.connection;
    if c.mode != "remote" || c.url.trim().is_empty() { return Err("not_remote"); }
    if !c.token.starts_with("obd_") { return Err("needs_pairing"); }
    Ok((Conn { url: c.url.trim().trim_end_matches('/').to_string(), token: c.token.clone() }, cfg.this_computer.clone()))
}

pub fn settings_changed(st: &Shared) {
    let st = st.clone();
    tokio::spawn(async move {
        if let Ok((conn, share)) = connection(&st).await {
            let _ = hello(&st, &conn, &share).await;
        }
        st.this_computer.changed.notify_one();
    });
}

async fn report_jobs(st: &Shared) {
    let Ok((conn, _)) = connection(st).await else { return };
    report_jobs_with(&st.data_dir, |notice| {
        let c = conn.clone();
        async move { blocking(move || c.post("/api/my-computer/job-done", &notice)).await.map(|_| ()) }
    })
    .await;
}

async fn report_jobs_with<F, Fut>(data_dir: &Path, post: F)
where
    F: Fn(JobDoneNotice) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let _guard = REPORT_LOCK.lock().await;
    let waiting: Vec<Job> = JOBS.lock().unwrap_or_else(|e| e.into_inner()).values().filter(|j| j.status != "running" && !j.reported).cloned().collect();
    if waiting.is_empty() {
        return;
    }
    for j in waiting {
        let notice = JobDoneNotice {
            bot_id: j.bot_id,
            job_id: j.id.clone(),
            name: j.name,
            command: j.command,
            status: j.status,
            exit_code: j.exit_code,
            tail: tail(&j.log, TAIL_LINES),
        };
        if post(notice).await.is_ok() {
            if let Some(x) = JOBS.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&j.id) {
                x.reported = true;
            }
        }
    }
    save_jobs(data_dir);
}

async fn handle(st: Shared, conn: Conn, raw: Value) {
    let fallback_id = crate::util::json_str(&raw, "id").to_string();
    let fallback_kind = crate::util::json_str(&raw, "kind").to_string();
    let parsed: Result<ComputerRequest, _> = serde_json::from_value(raw);
    let share = st.config.read().await.this_computer.clone();
    let (id, result) = match parsed {
        Err(_) => (fallback_id, Err(format!("This version of oBot on {} can't do \"{fallback_kind}\". Update the oBot app there.", this_name()))),
        Ok(req) => {
            let id = req.id.clone();
            let res = if !share.enabled {
                Err(format!("The user turned off \"Let Bots work on this computer\" on {}. Nothing was done.", this_name()))
            } else {
                match roots(&share) {
                    Err(e) => Err(e),
                    Ok(r) => match req.action {
                        ComputerAction::Run { command, cwd, timeout_s, background, name, max_minutes } => {
                            run_command(&st, &r, &id, &req.bot, &req.bot_id, &command, &cwd, timeout_s, background, &name, max_minutes).await
                        }
                        ComputerAction::Job { job_id, stop } => job_tool(&req.bot_id, &job_id, stop),
                        ComputerAction::Read { path, offset, limit } => {
                            let (bot, host) = (req.bot, this_name());
                            blocking(move || read_in_jail(&r, &bot, &host, &path, offset, limit, MAX_FILE_BYTES)).await
                        }
                        ComputerAction::Write { path, content } => {
                            let (bot, host) = (req.bot, this_name());
                            blocking(move || write_in_jail(&r, &bot, &host, &path, &content)).await
                        }
                        ComputerAction::Send { path } => {
                            let (c, i, bot) = (conn.clone(), id.clone(), req.bot);
                            blocking(move || send_file(&r, &c, &i, &bot, &path)).await
                        }
                        ComputerAction::Receive { path, name } => {
                            let (c, i, bot) = (conn.clone(), id.clone(), req.bot);
                            blocking(move || receive_file(&r, &c, &i, &bot, &path, &name)).await
                        }
                    },
                }
            };
            (id, res)
        }
    };
    let reply = match result {
        Ok(text) => ComputerReply { id, ok: true, text },
        Err(text) => ComputerReply { id, ok: false, text },
    };
    for wait in [0, 2, 5, 10] {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        let (c, b) = (conn.clone(), reply.clone());
        if blocking(move || c.post("/api/my-computer/reply", &b)).await.is_ok() {
            return;
        }
    }
}

pub fn spawn(st: Shared) {
    tokio::spawn(async move {
        recover_jobs(&st.data_dir);
        let mut backoff = 2;
        loop {
            let (conn, share) = match connection(&st).await {
                Ok(x) => x,
                Err(why) => {
                    st.this_computer.set_status(why);
                    st.this_computer.said.lock().unwrap_or_else(|e| e.into_inner()).clear();
                    st.this_computer.changed.notified().await;
                    continue;
                }
            };
            let said = st.this_computer.said.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if said != signature(&conn, &share) {
                if let Err(e) = hello(&st, &conn, &share).await {
                    st.this_computer.set_status(&format!("error: {e}"));
                    tokio::select! { _ = tokio::time::sleep(Duration::from_secs(backoff)) => {} _ = st.this_computer.changed.notified() => {} }
                    backoff = (backoff * 2).min(30);
                    continue;
                }
            }
            if !share.enabled {
                st.this_computer.set_status("off");
                st.this_computer.changed.notified().await;
                continue;
            }
            st.this_computer.set_status("connected");
            report_jobs(&st).await;
            let c = conn.clone();
            match blocking(move || c.poll("/api/my-computer/poll?wait=25")).await {
                Ok(batch) => {
                    backoff = 2;
                    if batch.hello {
                        st.this_computer.said.lock().unwrap_or_else(|e| e.into_inner()).clear();
                    }
                    for id in &batch.cancel {
                        if let Some((n, _)) = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).get(id) {
                            n.notify_one();
                        }
                    }
                    for req in batch.requests {
                        tokio::spawn(handle(st.clone(), conn.clone(), req));
                    }
                }
                Err(e) => {
                    st.this_computer.set_status(&format!("error: {e}"));
                    tokio::select! { _ = tokio::time::sleep(Duration::from_secs(backoff)) => {} _ = st.this_computer.changed.notified() => {} }
                    backoff = (backoff * 2).min(30);
                }
            }
        }
    });
}

/// `GET /api/this-computer`: the settings and whether the helper is connected.
pub async fn view(st: &Shared) -> Value {
    let share = st.config.read().await.this_computer.clone();
    json!({
        "enabled": share.enabled, "home": share.home, "default_home": default_home(),
        "folders": share.folders, "sandbox": has_sandbox(), "name": this_name(), "status": st.this_computer.status(),
    })
}

/// `PUT /api/this-computer` `{enabled?, home?, folders?, add_folder?}`.
pub async fn update(st: &Shared, body: &Value) -> Result<Value, String> {
    let mut share = st.config.read().await.this_computer.clone();
    let was_on = share.enabled;
    if let Some(on) = body.get("enabled").and_then(Value::as_bool) { share.enabled = on; }
    if let Some(home) = body.get("home").and_then(Value::as_str) {
        let home = if home.trim().is_empty() { default_home() } else { home.trim().to_string() };
        std::fs::create_dir_all(&home).map_err(|e| format!("Couldn't make {home}: {e}"))?;
        share.home = check_folder(&home, &st.data_dir)?.to_string_lossy().into_owned();
    }
    let mut list: Option<Vec<String>> = body.get("folders").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect());
    if let Some(add) = body.get("add_folder").and_then(Value::as_str) {
        let folder = folder_to_add(add, &st.data_dir)?;
        list.get_or_insert_with(|| share.folders.clone()).push(folder);
    }
    if let Some(list) = list {
        let mut folders: Vec<String> = vec![];
        for f in &list {
            let real = check_folder(f, &st.data_dir)?.to_string_lossy().into_owned();
            if real != share.home && !folders.contains(&real) { folders.push(real); }
        }
        if folders.len() > 30 { return Err("That's more than 30 folders.".into()); }
        share.folders = folders;
    }
    if share.enabled {
        std::fs::create_dir_all(&share.home).map_err(|e| format!("Couldn't make {}: {e}", share.home))?;
        check_folder(&share.home, &st.data_dir)?;
    }
    match (share.enabled, st.this_computer.status().as_str()) {
        (true, "off") => st.this_computer.set_status("connecting"),
        (false, "connected" | "connecting") => st.this_computer.set_status("off"),
        _ => {}
    }
    let off = was_on && !share.enabled;
    st.update_config(move |cfg| { cfg.this_computer = share; Ok(()) }).await.map_err(|e| e.to_string())?;
    if off { stop_all(); }
    settings_changed(st);
    Ok(view(st).await)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("obot-this-{name}-{}", new_id()));
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    #[test]
    fn typed_wire_protocol_roundtrips_including_max_minutes() {
        let req = ComputerRequest {
            id: "r1".into(),
            bot: "Builder".into(),
            bot_id: "b1".into(),
            action: ComputerAction::Run {
                command: "cargo test".into(),
                cwd: "/tmp".into(),
                timeout_s: Some(300),
                background: true,
                name: "Tests".into(),
                max_minutes: Some(45),
            },
        };
        let poll = PollResponse { hello: false, requests: vec![req.clone()], cancel: vec!["old".into()] };
        let v = serde_json::to_value(&poll).unwrap();
        assert_eq!(v["requests"][0]["kind"], "run");
        assert_eq!(v["requests"][0]["max_minutes"], 45);
        assert_eq!(serde_json::from_value::<PollResponse>(v).unwrap(), poll);

        let hello = ComputerHello { name: "mac".into(), platform: "Mac".into(), os: "macOS".into(), enabled: true, home: "/h".into(), folders: vec!["/f".into()], sandbox: true, version: "1".into() };
        assert_eq!(serde_json::from_value::<ComputerHello>(serde_json::to_value(&hello).unwrap()).unwrap(), hello);
        let reply = ComputerReply { id: "r1".into(), ok: true, text: "done".into() };
        assert_eq!(serde_json::from_value::<ComputerReply>(serde_json::to_value(&reply).unwrap()).unwrap(), reply);
        let done = JobDoneNotice { bot_id: "b1".into(), job_id: "j1".into(), name: "Tests".into(), command: "cargo test".into(), status: "done".into(), exit_code: Some(0), tail: "ok".into() };
        assert_eq!(serde_json::from_value::<JobDoneNotice>(serde_json::to_value(&done).unwrap()).unwrap(), done);
    }

    #[tokio::test]
    async fn a_card_opens_its_folder_here() {
        let d = scratch("add");
        let (data, work) = (d.join("data"), d.join("work"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(work.join("project")).unwrap();
        std::fs::write(work.join("project/notes.md"), "x").unwrap();
        let st = crate::state::test_state(&data);
        let add = |p: PathBuf| {
            let st = st.clone();
            async move { update(&st, &json!({ "add_folder": p.to_string_lossy() })).await }
        };
        let folders = |v: Value| v["folders"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().to_string()).collect::<Vec<_>>();
        let project = work.join("project").to_string_lossy().into_owned();
        assert_eq!(folders(add(work.join("project/notes.md")).await.unwrap()), vec![project.clone()]);
        assert_eq!(folders(add(work.join("project")).await.unwrap()), vec![project.clone()]);
        let fresh = work.join("TESCstuff");
        assert_eq!(folders(add(fresh.clone()).await.unwrap()), vec![project.clone(), fresh.to_string_lossy().into_owned()]);
        assert!(fresh.is_dir());
        assert!(add(work.join("nope/deeper")).await.is_err());
        assert!(add(data.join("new")).await.is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn evict_old_jobs_drops_stale_reported_only() {
        let now = 10_000_000_000i64;
        let mk = |id: &str, status: &str, reported: bool, finished: Option<i64>| Job {
            id: id.into(), bot_id: "b".into(), name: "n".into(), command: "echo".into(), log: String::new(),
            status: status.into(), exit_code: None, pid: None, started: None, finished_at: finished, reported,
        };
        let mut map = HashMap::new();
        map.insert("run".into(), mk("run", "running", false, None));
        map.insert("unrep".into(), mk("unrep", "done", false, Some(now - RETAIN_JOB_MS * 2)));
        map.insert("fresh".into(), mk("fresh", "done", true, Some(now - 1000)));
        map.insert("stale".into(), mk("stale", "done", true, Some(now - RETAIN_JOB_MS - 1)));
        evict_old_jobs(&mut map, now);
        assert!(map.contains_key("run") && map.contains_key("unrep") && map.contains_key("fresh") && !map.contains_key("stale"));
    }

    #[tokio::test]
    async fn report_jobs_is_serialized_against_double_reporting() {
        let d = scratch("report");
        let jid = format!("rep-{}", new_id());
        JOBS.lock().unwrap().insert(jid.clone(), Job {
            id: jid.clone(), bot_id: "b1".into(), name: "job".into(), command: "true".into(), log: String::new(),
            status: "done".into(), exit_code: Some(0), pid: None, started: None, finished_at: Some(now_ms()), reported: false,
        });
        let sent = Arc::new(AtomicUsize::new(0));
        let run_one = || {
            let (d, sent, jid) = (d.clone(), sent.clone(), jid.clone());
            tokio::spawn(async move {
                report_jobs_with(&d, move |n| {
                    let (sent, jid) = (sent.clone(), jid.clone());
                    async move {
                        if n.job_id == jid {
                            tokio::time::sleep(Duration::from_millis(40)).await;
                            sent.fetch_add(1, Ordering::SeqCst);
                        }
                        Ok(())
                    }
                })
                .await;
            })
        };
        let (a, b) = (run_one(), run_one());
        a.await.unwrap();
        b.await.unwrap();
        assert_eq!(sent.load(Ordering::SeqCst), 1, "concurrent report_jobs must only report each job once");
        JOBS.lock().unwrap().remove(&jid);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn turning_the_switch_off_stops_what_is_running() {
        let d = scratch("off");
        std::fs::create_dir_all(d.join("data")).unwrap();
        let st = crate::state::test_state(&d.join("data"));
        update(&st, &json!({ "enabled": true, "home": d.join("oBot") })).await.unwrap();
        let share = st.config.read().await.this_computer.clone();
        let r = roots(&share).unwrap();
        let started = run_command(&st, &r, "off-job", "B", "b1", "sleep 300", "", None, true, "", None).await.unwrap();
        let job = started.split("(job ").nth(1).unwrap()[..8].to_string();
        let waiting = {
            let (st, r) = (st.clone(), roots(&share).unwrap());
            tokio::spawn(async move { run_command(&st, &r, "off-fg", "B", "b1", "sleep 300", "", None, false, "", None).await })
        };
        tokio::time::sleep(Duration::from_millis(400)).await;
        update(&st, &json!({ "enabled": false })).await.unwrap();
        let out = tokio::time::timeout(Duration::from_secs(10), waiting).await.expect("command kept running").unwrap().unwrap();
        assert!(out.contains("Stopped before it finished"), "{out}");
        for _ in 0..100 {
            if JOBS.lock().unwrap().get(&job).is_some_and(|j| j.status == "stopped") {
                let _ = std::fs::remove_dir_all(&d);
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("background command kept running");
    }

    #[test]
    fn long_output_keeps_its_start_and_end() {
        let mut c = Capture::default();
        c.add(b"start\n");
        c.add(&vec![b'x'; HEAD_BYTES + TAIL_BYTES + 500]);
        c.add(b"\nend");
        let t = c.text();
        assert!(t.starts_with("start\n") && t.ends_with("\nend") && t.contains("bytes of output left out"));
    }
}
