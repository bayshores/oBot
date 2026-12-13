//! Bot screens: every bot can have its own 1280 x 800 screen with a browser.
//!
//! - One persistent per-bot `browser.js` CDP daemon handles all bot tool calls (`computer_*`,
//!   `page_inspect`, `page_fill`, protected-site shielding) and macOS live viewer streams (`proxy_cdp`).
//! - macOS runs Chrome in `--headless=new` mode directly; Linux/WSL runs headed Chrome inside Xvfb
//!   (+ openbox + x11vnc for VNC viewing) while routing all bot actions/screenshots over the same CDP daemon.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{broadcast, oneshot, watch, Mutex};

use crate::config::Config;
use crate::state::Shared;
use crate::util::{hide_console, now_ms};

pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 800;
const FIRST_DISPLAY: u16 = 101;
const IDLE_STOP_MS: i64 = 30 * 60 * 1000;
const MAX_TABS: usize = 6;
const START_TABS: usize = 3;
const APT_PACKAGES: &str = "xvfb x11vnc openbox x11-xserver-utils fonts-liberation fonts-dejavu-core fonts-noto-color-emoji";
const NEEDED: &[&str] = &["Xvfb", "x11vnc", "openbox", "xsetroot", "node"];
const BROWSER_JS: &str = include_str!("browser.js");

const NODE_SCRIPT: &str = r#"[ -s "$HOME/.nvm/nvm.sh" ] && . "$HOME/.nvm/nvm.sh" >/dev/null 2>&1
export DISPLAY=":$OB_DISPLAY"
command -v node >/dev/null || { echo "Bot screens need Node.js inside Linux. Open Settings › Computer › Bot screens and choose Set up again." >&2; exit 1; }
exec node -e "$OB_JS""#;

const FIND_BROWSER: &str = r#"B=$(ls -d "$HOME"/.cache/ms-playwright/chromium-*/chrome-linux*/chrome 2>/dev/null | sort -V | tail -1)
[ -z "$B" ] && B=$(command -v google-chrome || command -v google-chrome-stable || true)
[ -z "$B" ] && [ -x /usr/lib/chromium/chromium ] && B=/usr/lib/chromium/chromium
OBDIR="$HOME/.obot/screens/$OB_BOT"; OBPROF="$OBDIR/profile"
ob_browser_close() { pkill -TERM -f -- "--user-data-dir=$OBPROF" 2>/dev/null || return 0; for i in $(seq 30); do pgrep -f -- "--user-data-dir=$OBPROF" >/dev/null || return 0; sleep 0.1; done; pkill -KILL -f -- "--user-data-dir=$OBPROF" 2>/dev/null; sleep 0.3; }
ob_killgroup() { kill -TERM -- -"$1" 2>/dev/null || return 0; for i in $(seq 60); do kill -0 -- -"$1" 2>/dev/null || return 0; sleep 0.1; done; kill -KILL -- -"$1" 2>/dev/null; sleep 0.2; }
"#;

const START_SCRIPT: &str = r#"set -u
N="$OB_DISPLAY"; P="$OB_PORT"; DIR="$HOME/.obot/screens/$OB_BOT"; PGF="$DIR/screen.pgid"
mkdir -p "$DIR/profile"; chmod 700 "$HOME/.obot" "$HOME/.obot/screens" "$DIR" 2>/dev/null
__FIND_BROWSER__
[ -f "$PGF" ] && ob_killgroup "$(cat "$PGF")"; ob_browser_close
L="/tmp/.X$N-lock"; if [ -f "$L" ] && [ -d "/proc/$(tr -dc 0-9 < "$L")" ]; then echo BUSY; exit 0; fi
rm -f "$L" "/tmp/.X11-unix/X$N"; echo $$ > "$PGF"
trap 'trap - EXIT INT TERM HUP; ob_browser_close; kill -- -$$ 2>/dev/null; exit 0' EXIT INT TERM HUP
export DISPLAY=":$N"; unset WAYLAND_DISPLAY
Xvfb ":$N" -screen 0 1280x800x24 -nolisten tcp >/dev/null 2>&1 &
ok=0; for i in $(seq 100); do [ -S "/tmp/.X11-unix/X$N" ] && { ok=1; break; }; sleep 0.1; done; [ $ok = 1 ] || { echo "ERROR the virtual display didn't start"; exit 1; }
xsetroot -solid '#151517'; openbox >/dev/null 2>&1 &
x11vnc -storepasswd "$OB_PW" "$DIR/vncpass" >/dev/null 2>&1
x11vnc -display ":$N" -rfbport "$P" -localhost -rfbauth "$DIR/vncpass" -forever -shared -noxdamage -quiet >/dev/null 2>&1 &
ok=0; for i in $(seq 100); do (exec 3<>"/dev/tcp/127.0.0.1/$P") 2>/dev/null && { ok=1; break; }; sleep 0.1; done; [ $ok = 1 ] || { echo "ERROR the screen sharing server didn't start"; exit 1; }
[ -n "$B" ] || { echo "ERROR no browser is installed for the screen"; exit 1; }
rm -f "$OBPROF"/Singleton* "$OBPROF/DevToolsActivePort" 2>/dev/null
if [ "${OB_PREP_IN_GUEST:-0}" = "1" ]; then [ -s "$HOME/.nvm/nvm.sh" ] && . "$HOME/.nvm/nvm.sh" >/dev/null 2>&1; OB_MODE=prep node -e "$OB_JS" 2>/dev/null || true; fi
setsid -f "$B" --user-data-dir="$OBPROF" --no-first-run --no-default-browser-check --disable-dev-shm-usage --hide-crash-restore-bubble --password-store=basic --disable-features=Translate --remote-debugging-port=0 --window-position=0,0 --window-size=1280,800 --start-maximized about:blank >>"$OBDIR/browser.log" 2>&1
ok=0; for i in $(seq 150); do [ -s "$OBPROF/DevToolsActivePort" ] && { ok=1; break; }; sleep 0.1; done; [ $ok = 1 ] || { echo "ERROR the browser didn't start in time"; exit 1; }
sleep 0.5; echo READY; wait"#;

const SWEEP_SCRIPT: &str = r#"for b in $OB_BOTS; do f="$HOME/.obot/screens/$b/screen.pgid"; [ -f "$f" ] && ob_killgroup "$(cat "$f")"; rm -f "$f"; OBPROF="$HOME/.obot/screens/$b/profile"; ob_browser_close; done
for f in /tmp/obot-screen-*.pgid; do [ -f "$f" ] || continue; g=$(tr -dc 0-9 < "$f"); [ -n "$g" ] && pgrep -g "$g" >/dev/null || { rm -f "$f"; continue; }; for b in $OB_BOTS; do pgrep -a -g "$g" | grep -q -- "--user-data-dir=$HOME/.obot/screens/$b/" && { ob_killgroup "$g"; rm -f "$f"; break; }; done; done
for f in /tmp/openbot-screen-*.pgid; do [ -f "$f" ] && ob_killgroup "$(cat "$f")"; rm -f "$f"; done
pkill -TERM -f -- "--user-data-dir=$HOME/.openbot/screens/" 2>/dev/null; sleep 0.5
if [ -d "$HOME/.openbot" ] && [ ! -e "$HOME/.obot" ]; then pkill -KILL -f -- "--user-data-dir=$HOME/.openbot/screens/" 2>/dev/null; mv "$HOME/.openbot" "$HOME/.obot"; fi; true"#;

pub struct Page { pub url: String, pub host: Option<String> }
pub struct Fill { pub target: String, pub value: String }
pub struct Filled { pub filled: Vec<String>, pub missing: Vec<String> }
pub struct Info { pub display: u16, pub port: u16, pub password: String, pub started: bool }
pub struct ToolOut { pub text: String, pub image: Option<(String, String)> }

// ------------------------------------------------------------------ platform & browser helpers

pub fn is_cdp() -> bool { cfg!(target_os = "macos") }

pub fn platform_ok() -> Result<(), String> {
    if cfg!(windows) || cfg!(target_os = "linux") || cfg!(target_os = "macos") { Ok(()) } else { Err("Bot screens aren't supported on this computer.".into()) }
}

fn port_of(display: u16) -> u16 { 15900 + display }
fn random_password() -> String { crate::util::random_token(16).chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect() }
fn profile_dir(bot_id: &str) -> Result<PathBuf, String> { Ok(dirs::home_dir().ok_or("Couldn't find your home folder")?.join(".obot").join("screens").join(bot_id).join("profile")) }

pub fn find_mac_browser() -> Option<PathBuf> {
    for p in ["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", "/Applications/Chromium.app/Contents/MacOS/Chromium", "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser"] {
        if Path::new(p).is_file() { return Some(PathBuf::from(p)); }
    }
    let mut found: Vec<PathBuf> = std::fs::read_dir(dirs::home_dir()?.join("Library/Caches/ms-playwright")).into_iter().flatten().flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("chromium-"))
        .flat_map(|e| { let p = e.path(); [p.join("chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"), p.join("chrome-mac/Chromium.app/Contents/MacOS/Chromium"), p.join("chrome-mac-arm64/Chromium.app/Contents/MacOS/Chromium")] })
        .filter(|p| p.is_file()).collect();
    found.sort(); found.pop()
}

pub fn find_node() -> Option<PathBuf> {
    if let Ok(p) = which::which("node") { return Some(p); }
    let home = dirs::home_dir()?;
    if let Some(p) = [home.join(".local/bin/node"), PathBuf::from("/opt/homebrew/bin/node"), PathBuf::from("/usr/local/bin/node")].into_iter().find(|p| p.is_file()) { return Some(p); }
    let mut vers: Vec<PathBuf> = std::fs::read_dir(home.join(".nvm/versions/node")).into_iter().flatten().flatten().map(|e| e.path().join("bin/node")).filter(|p| p.is_file()).collect();
    vers.sort(); vers.pop()
}

fn mac_browser_args(profile: &Path, browser: &Path) -> Vec<String> {
    let mut args: Vec<String> = ["--headless=new", "--no-first-run", "--no-default-browser-check", "--hide-crash-restore-bubble", "--disable-features=Translate", "--disable-blink-features=WebAuth,AutomationControlled", "--test-type", "--password-store=basic", "--use-mock-keychain", "--remote-debugging-port=0"].into_iter().map(String::from).collect();
    args.push(format!("--user-data-dir={}", profile.display()));
    args.push(format!("--window-size={WIDTH},{HEIGHT}"));
    if let Some(major) = std::fs::read_to_string(browser.parent().and_then(Path::parent).map(|p| p.join("Info.plist")).unwrap_or_default())
        .ok().and_then(|s| s.split("<key>CFBundleShortVersionString</key>").nth(1)?.split("<string>").nth(1)?.split('.').next()?.trim().parse::<u32>().ok())
    {
        args.push(format!("--user-agent=Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36"));
    }
    args.push("about:blank".into());
    args
}

/// Keeps session cookies across restarts and turns off Chrome's password-saving bubble (macOS & Linux).
fn keep_logins(profile: &Path) {
    let def = profile.join("Default");
    let _ = std::fs::create_dir_all(&def);
    let pf = def.join("Preferences");
    let mut v: Value = std::fs::read_to_string(&pf).ok().and_then(|s| serde_json::from_str(&s).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    v["session"]["restore_on_startup"] = json!(1);
    v["credentials_enable_service"] = json!(false);
    v["profile"]["password_manager_enabled"] = json!(false);
    v["profile"]["exit_type"] = json!("Normal");
    v["profile"]["exited_cleanly"] = json!(true);
    let _ = std::fs::write(&pf, serde_json::to_vec(&v).unwrap_or_default());
}

async fn close_browser(profile: &Path) {
    let flag = format!("--user-data-dir={}", profile.display());
    let _ = Command::new("pkill").args(["-TERM", "-f", "--", &flag]).stdout(Stdio::null()).stderr(Stdio::null()).status().await;
    for _ in 0..30 {
        if !Command::new("pgrep").args(["-f", "--", &flag]).stdout(Stdio::null()).stderr(Stdio::null()).status().await.is_ok_and(|s| s.success()) { break; }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = Command::new("pkill").args(["-KILL", "-f", "--", &flag]).stdout(Stdio::null()).stderr(Stdio::null()).status().await;
    for name in ["SingletonLock", "SingletonCookie", "SingletonSocket", "DevToolsActivePort"] { let _ = std::fs::remove_file(profile.join(name)); }
}

fn linux(cfg: &Config, script: &str, env: &[(&str, String)], root: bool) -> Command {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("wsl.exe");
        c.args(["-d", &cfg.wsl_distro]);
        if root { c.args(["-u", "root"]); }
        c.args(["--exec", "setsid", "-w", "bash", "-c", script]);
        if !env.is_empty() {
            let mut list = std::env::var("WSLENV").unwrap_or_default();
            for (k, _) in env { if !list.is_empty() { list.push(':'); } list.push_str(k); }
            c.env("WSLENV", list);
        }
        c
    } else {
        let mut c = Command::new("setsid");
        c.args(["-w", "bash", "-c", script]);
        c
    };
    for (k, v) in env { cmd.env(k, v); }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    hide_console(&mut cmd);
    cmd
}

async fn run(cfg: &Config, script: &str, env: &[(&str, String)], secs: u64) -> Result<Vec<u8>, String> {
    let out = tokio::time::timeout(Duration::from_secs(secs), linux(cfg, script, env, false).output())
        .await.map_err(|_| "The screen didn't respond in time".to_string())?.map_err(|e| format!("Couldn't reach Linux ({e})"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() { "The screen command failed".into() } else { crate::util::truncate_chars(&err, 300) });
    }
    Ok(out.stdout)
}

// ------------------------------------------------------------------ persistent CDP daemon

struct Daemon {
    stdin: Mutex<ChildStdin>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    events: broadcast::Sender<String>,
    next_id: AtomicU64,
    viewers: AtomicUsize,
    alive: AtomicBool,
    child: Mutex<Option<Child>>,
}

impl Daemon {
    async fn spawn(cfg: &Config, display: u16, bot_id: &str) -> Result<Arc<Self>, String> {
        let mut cmd = if is_cdp() {
            let node = find_node().ok_or("Bot screens on Mac need Node.js 22 or newer (install from nodejs.org or with `brew install node`).")?;
            let mut c = Command::new(node);
            c.args(["-e", BROWSER_JS]).env("OB_BOT", bot_id).env("OB_MODE", "daemon").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
            c
        } else {
            let env = [("OB_DISPLAY", display.to_string()), ("OB_BOT", bot_id.into()), ("OB_MODE", "daemon".into()), ("OB_JS", BROWSER_JS.into())];
            let mut c = linux(cfg, NODE_SCRIPT, &env, false);
            c.stdin(Stdio::piped());
            c
        };
        Self::spawn_cmd(&mut cmd).await
    }

    async fn spawn_cmd(cmd: &mut Command) -> Result<Arc<Self>, String> {
        let mut child = cmd.spawn().map_err(|e| format!("Couldn't start Node.js ({e})"))?;
        let (stdin, stdout) = (child.stdin.take().ok_or("Couldn't open daemon stdin")?, child.stdout.take().ok_or("Couldn't open daemon stdout")?);
        let last_err = Arc::new(StdMutex::new(String::new()));
        if let Some(se) = child.stderr.take() {
            let le = last_err.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(se).lines();
                while let Ok(Some(l)) = lines.next_line().await { if !l.trim().is_empty() { *le.lock().unwrap() = l; } }
            });
        }
        let daemon = Arc::new(Self {
            stdin: Mutex::new(stdin), pending: Mutex::new(HashMap::new()), events: broadcast::channel(32).0,
            next_id: AtomicU64::new(0), viewers: AtomicUsize::new(0), alive: AtomicBool::new(true), child: Mutex::new(Some(child)),
        });
        let (ready_tx, ready_rx) = oneshot::channel::<Result<(), String>>();
        let (d, le) = (daemon.clone(), last_err);
        tokio::spawn(async move {
            let (mut ready, mut lines) = (Some(ready_tx), BufReader::new(stdout).lines());
            while let Ok(Some(line)) = lines.next_line().await {
                if line.starts_with("{\"id\":") {
                    if let Ok(v) = serde_json::from_str::<Value>(&line) {
                        if let Some(id) = v.get("id").and_then(Value::as_u64) {
                            if let Some(tx) = d.pending.lock().await.remove(&id) {
                                let _ = tx.send(match v.get("error").and_then(Value::as_str) { Some(e) => Err(e.into()), None => Ok(v) });
                            }
                        }
                    }
                } else if line.contains("\"type\":\"ready\"") {
                    if let Some(tx) = ready.take() { let _ = tx.send(Ok(())); }
                } else if line.contains("\"type\":\"closed\"") {
                    let err = serde_json::from_str::<Value>(&line).ok().and_then(|v| v.get("error").and_then(Value::as_str).map(String::from));
                    if let Some(tx) = ready.take() { let _ = tx.send(Err(err.unwrap_or_else(|| "The browser isn't reachable".into()))); }
                    d.alive.store(false, Ordering::SeqCst);
                    let _ = d.events.send(line);
                    break;
                } else { let _ = d.events.send(line); }
            }
            d.alive.store(false, Ordering::SeqCst);
            if let Some(tx) = ready.take() {
                let msg = le.lock().unwrap().clone();
                let _ = tx.send(Err(if msg.is_empty() { "The screen helper stopped".into() } else { crate::util::truncate_chars(&msg, 300) }));
            }
            for (_, tx) in d.pending.lock().await.drain() { let _ = tx.send(Err("The screen helper stopped".into())); }
            let _ = d.events.send(r#"{"type":"closed"}"#.into());
        });
        match tokio::time::timeout(Duration::from_secs(10), ready_rx).await {
            Ok(Ok(Ok(()))) => Ok(daemon),
            Ok(Ok(Err(e))) => { daemon.kill().await; Err(e) }
            _ => { daemon.kill().await; Err("The screen helper didn't start in time".into()) }
        }
    }

    fn is_alive(&self) -> bool { self.alive.load(Ordering::SeqCst) }

    async fn send_line(&self, line: &str) -> Result<(), String> {
        let mut s = self.stdin.lock().await;
        s.write_all(line.as_bytes()).await.and(s.write_all(b"\n").await).and(s.flush().await).map_err(|_| "The screen helper closed".into())
    }

    async fn call(&self, mut req: Value, secs: u64) -> Result<Value, String> {
        if !self.is_alive() { return Err("The screen helper isn't running".into()); }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        req["id"] = json!(id);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        if let Err(e) = self.send_line(&req.to_string()).await { self.pending.lock().await.remove(&id); return Err(e); }
        match tokio::time::timeout(Duration::from_secs(secs), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("The screen helper stopped".into()),
            Err(_) => { self.pending.lock().await.remove(&id); Err("The screen didn't respond in time".into()) }
        }
    }

    async fn viewer_join(&self) { self.viewers.fetch_add(1, Ordering::SeqCst); let _ = self.send_line(r#"{"mode":"stream_start"}"#).await; }
    async fn viewer_leave(&self) { if self.viewers.fetch_sub(1, Ordering::SeqCst) == 1 { let _ = self.send_line(r#"{"mode":"stream_stop"}"#).await; } }
    async fn kill(&self) { self.alive.store(false, Ordering::SeqCst); if let Some(mut c) = self.child.lock().await.take() { let _ = c.kill().await; let _ = c.wait().await; } }
}

// ------------------------------------------------------------------ screen lifecycle (lock-free ensure)

struct Screen { display: u16, password: String, child: Child, daemon: Arc<Daemon>, last_used: i64, viewers: usize }
enum Slot { Starting(watch::Receiver<Option<Result<(), String>>>), Running(Box<Screen>) }
#[derive(Default)]
struct Inner { slots: HashMap<String, Slot>, reserved_displays: HashSet<u16> }

#[derive(Default)]
pub struct Screens {
    /// Short-lived sync lock — never held across `.await` (statically enforced by `!Send` MutexGuard).
    inner: StdMutex<Inner>,
    swept: AtomicBool,
}

struct StartingGuard<'a> {
    screens: &'a Screens,
    bot_id: String,
    tx: watch::Sender<Option<Result<(), String>>>,
    display: Option<u16>,
    committed: bool,
}

impl Drop for StartingGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let mut g = self.screens.inner.lock().unwrap();
            if matches!(g.slots.get(&self.bot_id), Some(Slot::Starting(_))) { g.slots.remove(&self.bot_id); }
            if let Some(d) = self.display { g.reserved_displays.remove(&d); }
            let _ = self.tx.send(Some(Err("Screen startup was cancelled".into())));
        }
    }
}

impl Screens {
    fn alloc_display(&self, exclude: &[u16]) -> Result<u16, String> {
        let mut g = self.inner.lock().unwrap();
        let used: HashSet<u16> = g.slots.values().filter_map(|s| match s { Slot::Running(r) => Some(r.display), _ => None })
            .chain(g.reserved_displays.iter().copied()).chain(exclude.iter().copied()).collect();
        let d = (FIRST_DISPLAY..FIRST_DISPLAY + 400).find(|d| !used.contains(d)).ok_or("Too many screens are open")?;
        g.reserved_displays.insert(d);
        Ok(d)
    }

    /// Starts the bot's screen if needed, releasing `inner` during browser/daemon startup so other bots and viewers never block.
    pub async fn ensure(&self, state: &Shared, bot_id: &str) -> Result<Info, String> {
        platform_ok()?;
        let cfg = state.config.read().await.clone();
        loop {
            enum Action { Ready(Info), Wait(watch::Receiver<Option<Result<(), String>>>), Start(watch::Sender<Option<Result<(), String>>>) }
            let action = {
                let mut g = self.inner.lock().unwrap();
                let alive = if let Some(Slot::Running(s)) = g.slots.get_mut(bot_id) { matches!(s.child.try_wait(), Ok(None)) } else { false };
                match g.slots.get_mut(bot_id) {
                    Some(Slot::Running(s)) if alive => { s.last_used = now_ms(); Action::Ready(Info { display: s.display, port: port_of(s.display), password: s.password.clone(), started: false }) }
                    Some(Slot::Starting(rx)) => Action::Wait(rx.clone()),
                    _ => { let (tx, rx) = watch::channel(None); g.slots.insert(bot_id.into(), Slot::Starting(rx)); Action::Start(tx) }
                }
            };
            match action {
                Action::Ready(info) => return Ok(info),
                Action::Wait(mut rx) => match rx.wait_for(|v| v.is_some()).await {
                    Ok(v) => match v.as_ref().unwrap() { Ok(()) => continue, Err(e) => return Err(e.clone()) },
                    Err(_) => continue,
                },
                Action::Start(tx) => {
                    let mut guard = StartingGuard { screens: self, bot_id: bot_id.into(), tx, display: None, committed: false };
                    let res = self.start_fresh(state, &cfg, bot_id, &mut guard).await;
                    let (mut cancelled_screen, mut trim_daemon) = (None, None);
                    let outcome = {
                        let mut g = self.inner.lock().unwrap();
                        if let Some(d) = guard.display.take() { g.reserved_displays.remove(&d); }
                        match res {
                            Ok((screen, info)) if matches!(g.slots.get(bot_id), Some(Slot::Starting(_))) => { trim_daemon = Some(screen.daemon.clone()); g.slots.insert(bot_id.into(), Slot::Running(Box::new(screen))); Ok(info) }
                            Ok((screen, _)) => { cancelled_screen = Some(screen); Err("The screen was stopped while starting".into()) }
                            Err(e) => { if matches!(g.slots.get(bot_id), Some(Slot::Starting(_))) { g.slots.remove(bot_id); } Err(e) }
                        }
                    };
                    guard.committed = true;
                    if let Some(mut s) = cancelled_screen { s.daemon.kill().await; let _ = s.child.kill().await; }
                    let _ = guard.tx.send(Some(outcome.as_ref().map(|_| ()).map_err(Clone::clone)));
                    if let Some(d) = trim_daemon {
                        state.emit("screen.updated", json!({"bot_id": bot_id, "running": true}));
                        tokio::spawn(async move { let _ = d.call(json!({"mode": "trim", "keep": START_TABS}), 45).await; });
                    }
                    return outcome;
                }
            }
        }
    }

    async fn start_fresh(&self, state: &Shared, cfg: &Config, bot_id: &str, guard: &mut StartingGuard<'_>) -> Result<(Screen, Info), String> {
        if is_cdp() {
            let browser = find_mac_browser().ok_or("No Chrome or Chromium browser found on this Mac. Open Settings › Computer › Bot screens to set it up.")?;
            if find_node().is_none() { return Err("Bot screens on Mac need Node.js 22 or newer (install from nodejs.org or `brew install node`).".into()); }
            let profile = profile_dir(bot_id)?;
            std::fs::create_dir_all(&profile).map_err(|e| format!("Couldn't create the screen profile folder: {e}"))?;
            #[cfg(unix)]
            if let Some(parent) = profile.parent() { use std::os::unix::fs::PermissionsExt; let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700)); }
            close_browser(&profile).await; keep_logins(&profile);
            let mut child = Command::new(&browser).args(mac_browser_args(&profile, &browser)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true).spawn().map_err(|e| format!("Couldn't start Chrome for the screen: {e}"))?;
            let (port_file, mut ready) = (profile.join("DevToolsActivePort"), false);
            for _ in 0..150 {
                if let Ok(Some(_)) = child.try_wait() { break; }
                if let Some(port) = std::fs::read_to_string(&port_file).ok().and_then(|t| t.lines().next()?.trim().parse::<u16>().ok()) {
                    if tokio::task::spawn_blocking(move || crate::util::http_agent_with_timeout(Duration::from_millis(500), Duration::from_millis(500)).get(&format!("http://127.0.0.1:{port}/json/version")).call().is_ok()).await.unwrap_or(false) { ready = true; break; }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if !ready { let _ = child.kill().await; return Err("Chrome didn't finish starting in time. Try again, or check that Chrome works on this Mac.".into()); }
            let daemon = match Daemon::spawn(cfg, 0, bot_id).await { Ok(d) => d, Err(e) => { let _ = child.kill().await; return Err(e); } };
            return Ok((Screen { display: 0, password: String::new(), child, daemon, last_used: now_ms(), viewers: 0 }, Info { display: 0, port: 0, password: String::new(), started: true }));
        }
        if !self.swept.swap(true, Ordering::SeqCst) {
            let ids: Vec<String> = state.db.list_bots().unwrap_or_default().into_iter().map(|b| b.id).collect();
            let _ = run(cfg, &format!("{FIND_BROWSER}{SWEEP_SCRIPT}"), &[("OB_BOT", String::new()), ("OB_BOTS", ids.join(" "))], 60).await;
        }
        if !cfg!(windows) { if let Ok(p) = profile_dir(bot_id) { close_browser(&p).await; keep_logins(&p); } }
        let (mut busy, password, script) = (Vec::new(), random_password(), START_SCRIPT.replace("__FIND_BROWSER__", FIND_BROWSER));
        let (display, mut child, mut lines, ready) = loop {
            let display = self.alloc_display(&busy)?;
            guard.display = Some(display);
            let mut env = vec![("OB_DISPLAY", display.to_string()), ("OB_PORT", port_of(display).to_string()), ("OB_PW", password.clone()), ("OB_BOT", bot_id.into())];
            if cfg!(windows) { env.push(("OB_PREP_IN_GUEST", "1".into())); env.push(("OB_JS", BROWSER_JS.into())); }
            let mut child = linux(cfg, &script, &env, false).spawn().map_err(|e| format!("Couldn't start the screen: {e}"))?;
            let mut lines = BufReader::new(child.stdout.take().ok_or("no output from the screen")?).lines();
            let ready = tokio::time::timeout(Duration::from_secs(40), async {
                while let Ok(Some(line)) = lines.next_line().await {
                    match line.trim() { "READY" => return Ok(true), "BUSY" => return Ok(false), l => if let Some(e) = l.strip_prefix("ERROR ") { return Err(e.to_string()); } }
                }
                Err("the screen stopped while starting".to_string())
            }).await;
            if matches!(ready, Ok(Ok(false))) && busy.len() < 400 { let _ = child.wait().await; self.inner.lock().unwrap().reserved_displays.remove(&display); guard.display = None; busy.push(display); continue; }
            break (display, child, lines, ready);
        };
        match ready {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => return Err("Too many screens are open".into()),
            Ok(Err(e)) => {
                let _ = child.kill().await;
                if status(cfg).await["ready"] == json!(false) { return Err("Bot screens aren't set up on this computer yet. Open Settings › Computer › Bot screens and choose Set up.".into()); }
                return Err(format!("The screen couldn't start: {e}"));
            }
            Err(_) => { let _ = child.kill().await; return Err("The screen took too long to start".into()); }
        }
        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        let daemon = match Daemon::spawn(cfg, display, bot_id).await { Ok(d) => d, Err(e) => { let _ = child.kill().await; return Err(e); } };
        Ok((Screen { display, password: password.clone(), child, daemon, last_used: now_ms(), viewers: 0 }, Info { display, port: port_of(display), password, started: true }))
    }

    async fn daemon(&self, state: &Shared, bot_id: &str) -> Result<Arc<Daemon>, String> {
        let info = self.ensure(state, bot_id).await?;
        if let Some(d) = { let g = self.inner.lock().unwrap(); match g.slots.get(bot_id) { Some(Slot::Running(s)) if s.daemon.is_alive() => Some(s.daemon.clone()), _ => None } } { return Ok(d); }
        let cfg = state.config.read().await.clone();
        let fresh = Daemon::spawn(&cfg, info.display, bot_id).await?;
        let installed = {
            let mut g = self.inner.lock().unwrap();
            if let Some(Slot::Running(s)) = g.slots.get_mut(bot_id) { s.daemon = fresh.clone(); true } else { false }
        };
        if installed { return Ok(fresh); }
        fresh.kill().await;
        Err("The screen was stopped".into())
    }

    async fn call(&self, state: &Shared, bot_id: &str, req: Value, secs: u64) -> Result<Value, String> {
        let d = self.daemon(state, bot_id).await?;
        let res = match d.call(req.clone(), secs).await {
            Ok(v) => Ok(v),
            Err(_) if !d.is_alive() => self.daemon(state, bot_id).await?.call(req, secs).await,
            Err(e) => Err(e),
        };
        self.touch(bot_id, 0).await;
        res
    }

    pub async fn running_ids(&self) -> Vec<String> {
        let mut g = self.inner.lock().unwrap();
        g.slots.retain(|_, s| match s { Slot::Running(r) => matches!(r.child.try_wait(), Ok(None)), Slot::Starting(_) => true });
        g.slots.iter().filter(|(_, s)| matches!(s, Slot::Running(_))).map(|(id, _)| id.clone()).collect()
    }

    pub async fn stop(&self, state: &Shared, bot_id: &str) {
        let removed = self.inner.lock().unwrap().slots.remove(bot_id);
        if let Some(Slot::Running(mut s)) = removed {
            s.daemon.kill().await;
            if is_cdp() { if let Ok(p) = profile_dir(bot_id) { close_browser(&p).await; } }
            else {
                let cfg = state.config.read().await.clone();
                let script = format!("{FIND_BROWSER}PGF=\"$OBDIR/screen.pgid\"; [ -f \"$PGF\" ] && ob_killgroup \"$(cat \"$PGF\")\"; ob_browser_close; rm -f \"$PGF\"; true");
                let _ = run(&cfg, &script, &[("OB_DISPLAY", s.display.to_string()), ("OB_BOT", bot_id.into())], 20).await;
            }
            let _ = s.child.kill().await;
            state.emit("screen.updated", json!({"bot_id": bot_id, "running": false}));
        }
    }

    pub async fn stop_all(&self, state: &Shared) {
        let ids: Vec<String> = self.inner.lock().unwrap().slots.keys().cloned().collect();
        for id in ids { self.stop(state, &id).await; }
    }

    pub async fn is_running(&self, bot_id: &str) -> bool {
        let mut g = self.inner.lock().unwrap();
        match g.slots.get_mut(bot_id) { Some(Slot::Running(s)) => matches!(s.child.try_wait(), Ok(None)), _ => false }
    }

    async fn touch(&self, bot_id: &str, viewers: isize) {
        if let Some(Slot::Running(s)) = self.inner.lock().unwrap().slots.get_mut(bot_id) {
            s.last_used = now_ms();
            s.viewers = (s.viewers as isize + viewers).max(0) as usize;
        }
    }

    pub async fn viewer_joined(&self, bot_id: &str) { self.touch(bot_id, 1).await; }
    pub async fn viewer_left(&self, bot_id: &str) { self.touch(bot_id, -1).await; }

    pub fn spawn_reaper(state: Shared) {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            loop {
                tick.tick().await;
                let idle: Vec<String> = state.screens.inner.lock().unwrap().slots.iter()
                    .filter_map(|(id, s)| match s { Slot::Running(r) if r.viewers == 0 && now_ms() - r.last_used > IDLE_STOP_MS => Some(id.clone()), _ => None }).collect();
                for id in idle { if !state.runs.lock().await.contains_key(&id) { state.screens.stop(&state, &id).await; } }
            }
        });
    }
}

// ------------------------------------------------------------------ status & setup

pub async fn status(cfg: &Config) -> Value {
    if let Err(reason) = platform_ok() { return json!({"supported": false, "reason": reason, "ready": false, "missing": []}); }
    if is_cdp() {
        let (browser, node) = (find_mac_browser(), find_node());
        let missing: Vec<&str> = [browser.is_none().then_some("Chrome or Chromium"), node.is_none().then_some("Node.js")].into_iter().flatten().collect();
        return json!({"supported": true, "ready": missing.is_empty(), "missing": missing,
            "browser": browser.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(), "where": "Chrome on this Mac", "mode": "cdp"});
    }
    let script = format!("[ -s \"$HOME/.nvm/nvm.sh\" ] && . \"$HOME/.nvm/nvm.sh\" >/dev/null 2>&1; {FIND_BROWSER}for t in {}; do command -v $t >/dev/null || echo \"missing $t\"; done; [ -n \"$B\" ] && echo \"browser $B\" || echo 'missing browser'", NEEDED.join(" "));
    match run(cfg, &script, &[], 30).await {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out);
            let missing: Vec<String> = text.lines().filter_map(|l| l.strip_prefix("missing ").map(str::to_string)).collect();
            let browser = text.lines().find_map(|l| l.strip_prefix("browser ")).unwrap_or("").to_string();
            json!({"supported": true, "ready": missing.is_empty(), "missing": missing, "browser": browser, "where": if cfg!(windows) { format!("WSL ({})", cfg.wsl_distro) } else { "Linux".into() }, "mode": "vnc"})
        }
        Err(e) => json!({"supported": true, "ready": false, "missing": ["linux"], "mode": "vnc", "reason": if cfg!(windows) { format!("Couldn't start WSL ({}): {e}. Install it with `wsl --install` in an admin PowerShell, or pick the right distro in Settings.", cfg.wsl_distro) } else { e }}),
    }
}

pub async fn setup(cfg: &Config) -> Result<String, String> {
    platform_ok()?;
    if is_cdp() {
        if find_node().is_none() { return Err("Install Node.js 22+ on this Mac first (from nodejs.org or `brew install node`), then try again.".into()); }
        if find_mac_browser().is_some() { return Ok("Chrome is already installed and ready for Bot screens.".into()); }
        let npx = find_node().and_then(|n| n.parent().map(|d| d.join("npx"))).filter(|p| p.is_file()).or_else(|| which::which("npx").ok()).ok_or("Install Google Chrome (google.com/chrome) on this Mac, then try again.")?;
        let out = tokio::time::timeout(Duration::from_secs(1200), Command::new(npx).args(["-y", "playwright@1.56.1", "install", "chromium"]).stdin(Stdio::null()).output())
            .await.map_err(|_| "Installing Chromium took too long".to_string())?.map_err(|e| format!("Couldn't install Chromium: {e}"))?;
        return if out.status.success() { Ok("Installed Chromium for Bot screens on this Mac.".into()) } else { Err("Couldn't install Chromium automatically. Install Google Chrome (google.com/chrome) instead.".into()) };
    }
    if !cfg!(windows) { return Err(format!("Run this once in a terminal on this computer, then try again:\nsudo apt-get install -y {APT_PACKAGES} && npx -y playwright install --with-deps chromium")); }
    let apt = format!("export DEBIAN_FRONTEND=noninteractive; apt-get update -qq && apt-get install -y -qq --no-install-recommends {APT_PACKAGES} >/dev/null && echo 'Installed screen programs'");
    let out = tokio::time::timeout(Duration::from_secs(1200), linux(cfg, &apt, &[], true).output()).await.map_err(|_| "Installing took too long".to_string())?.map_err(|e| format!("Couldn't start WSL: {e}"))?;
    if !out.status.success() { return Err(format!("Installing the screen programs failed: {}", crate::util::truncate_chars(String::from_utf8_lossy(&out.stderr).trim(), 400))); }
    let mut log = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let browser = format!("{FIND_BROWSER}[ -n \"$B\" ] && {{ echo \"Browser already installed\"; exit 0; }}\nfor f in \"$HOME/.nvm/nvm.sh\"; do [ -s \"$f\" ] && . \"$f\" >/dev/null 2>&1; done\nif command -v npx >/dev/null; then npx -y playwright@1.56.1 install chromium >/tmp/obot-browser.log 2>&1 && echo \"Installed Chromium\" && exit 0; fi\nexit 3");
    match tokio::time::timeout(Duration::from_secs(1200), linux(cfg, &browser, &[], false).output()).await {
        Ok(Ok(o)) if o.status.success() => log.push_str(&format!("\n{}", String::from_utf8_lossy(&o.stdout).trim())),
        _ => {
            let chrome = "export DEBIAN_FRONTEND=noninteractive; [ \"$(dpkg --print-architecture)\" = amd64 ] || exit 4; cd /tmp && curl -fsSLo chrome.deb https://dl.google.com/linux/direct/google-chrome-stable_current_amd64.deb && apt-get install -y -qq ./chrome.deb >/dev/null && rm -f chrome.deb && echo 'Installed Google Chrome'";
            let o = tokio::time::timeout(Duration::from_secs(1200), linux(cfg, chrome, &[], true).output()).await.map_err(|_| "Installing the browser took too long".to_string())?.map_err(|e| e.to_string())?;
            if !o.status.success() { return Err("Couldn't install a browser for the screens. Install Node.js in WSL (then try again) or Google Chrome.".into()); }
            log.push_str(&format!("\n{}", String::from_utf8_lossy(&o.stdout).trim()));
        }
    }
    let deps = "for f in /home/*/.nvm/nvm.sh; do [ -s \"$f\" ] && . \"$f\" >/dev/null 2>&1; done; command -v npx >/dev/null && DEBIAN_FRONTEND=noninteractive npx -y playwright@1.56.1 install-deps chromium >/dev/null 2>&1; true";
    let _ = tokio::time::timeout(Duration::from_secs(1200), linux(cfg, deps, &[], true).output()).await;
    Ok(log)
}

// ------------------------------------------------------------------ page inspect/fill & computer tools

pub async fn page_inspect(state: &Shared, bot_id: &str) -> Result<Page, String> {
    let v = state.screens.call(state, bot_id, json!({"mode": "inspect"}), 45).await?;
    let url = v["url"].as_str().unwrap_or("").to_string();
    Ok(Page { host: crate::logins::https_host(&url), url })
}

pub async fn page_fill(state: &Shared, bot_id: &str, host: &str, fields: &[Fill]) -> Result<Filled, String> {
    let fields: Vec<Value> = fields.iter().map(|f| json!({"target": f.target, "value": f.value})).collect();
    let v = state.screens.call(state, bot_id, json!({"mode": "fill", "host": host, "fields": fields}), 45).await?;
    let list = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    Ok(Filled { filled: list("filled"), missing: list("missing") })
}

const NOT_SHIELDED: &str = "A page on one of the user's protected sites couldn't be covered safely, so no screenshot was taken. Try again in a moment.";
const PROTECTED_NOTE: &str = "Gray boxes on this page are code, pictures or files the user hid from Bots (Settings › Protected sites). Don't try to reveal them; work with the rest of the page.";
const RESTARTED: &str = "Your screen was off (screens switch off after 30 minutes without use) and just started again. The browser reopened its last tabs and your logins are kept.";

struct Shot { image: Option<(String, String)>, protected: bool, dialog: Option<String> }

impl Shot {
    fn text(&self, text: &str) -> String {
        let mut out = text.to_string();
        if let Some(d) = &self.dialog { out.push(' '); out.push_str(d); }
        if self.protected { out.push(' '); out.push_str(PROTECTED_NOTE); }
        out
    }
}

fn dialog_note(v: &Value) -> Option<String> {
    let d = v.get("dialog").filter(|d| d.is_object())?;
    let (kind, msg) = (d["type"].as_str().unwrap_or("alert"), d["message"].as_str().unwrap_or(""));
    let hint = match kind {
        "prompt" => "Use computer_type to enter your answer, then computer_key with \"Return\" for OK or \"Escape\" for Cancel.",
        "alert" => "Use computer_key with \"Return\" or \"Escape\" to dismiss it.",
        _ => "Use computer_key with \"Return\" to accept (OK) or \"Escape\" to cancel.",
    };
    Some(format!("A browser {kind} dialog is open: \"{msg}\". {hint}"))
}

async fn screenshot(state: &Shared, cfg: &Config, bot_id: &str) -> Result<Shot, String> {
    let cap = || async {
        let v = state.screens.call(state, bot_id, json!({"mode": "screenshot"}), 30).await?;
        let (dlg, data) = (dialog_note(&v), v["data"].as_str().unwrap_or("").to_string());
        if data.len() < 100 { return if dlg.is_some() { Ok((None, dlg)) } else { Err("The screenshot came back empty".to_string()) }; }
        Ok((Some((data, "image/jpeg".into())), dlg))
    };
    let shield = || async {
        let v = state.screens.call(state, bot_id, json!({"mode": "shield", "sites": cfg.protected_sites}), 45).await.map_err(|e| format!("{NOT_SHIELDED} ({e})"))?;
        Ok::<_, String>((v["fresh"].as_bool().unwrap_or(true), v["shown"].as_bool().unwrap_or(true)))
    };
    if cfg.protected_sites.is_empty() { let (image, dialog) = cap().await?; return Ok(Shot { image, protected: false, dialog }); }
    let (mut fresh, mut shown) = shield().await?;
    for _ in 0..3 {
        if fresh { tokio::time::sleep(Duration::from_millis(200)).await; }
        let (image, dialog) = cap().await?;
        let (fresh_after, shown_after) = shield().await?;
        if !fresh_after { return Ok(Shot { image, protected: shown || shown_after, dialog }); }
        (fresh, shown) = (fresh_after, shown_after);
    }
    Err(NOT_SHIELDED.into())
}

fn num(args: &Value, k: &str) -> Result<i64, String> { args.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64))).ok_or(format!("{k} is required")) }
fn xy(args: &Value, kx: &str, ky: &str) -> Result<(i64, i64), String> {
    let (x, y) = (num(args, kx)?, num(args, ky)?);
    if !(0..WIDTH as i64).contains(&x) || !(0..HEIGHT as i64).contains(&y) { return Err(format!("({x}, {y}) is off the screen; it is {WIDTH} x {HEIGHT}")); }
    Ok((x, y))
}
fn valid_keys(keys: &str) -> bool { !keys.trim().is_empty() && keys.len() <= 200 && keys.split_whitespace().all(|c| c.split('+').all(|k| !k.is_empty() && k.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_'))) }

pub async fn computer_tool(state: &Shared, bot_id: &str, name: &str, args: &Value) -> Result<ToolOut, String> {
    let info = state.screens.ensure(state, bot_id).await?;
    let mut out = computer_action(state, bot_id, name, args).await?;
    if info.started { out.text = format!("{RESTARTED} {}", out.text); }
    Ok(out)
}

async fn computer_action(state: &Shared, bot_id: &str, name: &str, args: &Value) -> Result<ToolOut, String> {
    let cfg = state.config.read().await.clone();
    let done = match name {
        "computer_screenshot" => { let s = screenshot(state, &cfg, bot_id).await?; return Ok(ToolOut { text: s.text(&format!("Your screen ({WIDTH} x {HEIGHT}).")), image: s.image }); }
        "computer_click" => {
            let (x, y) = xy(args, "x", "y")?;
            let button = match args.get("button").and_then(Value::as_str).unwrap_or("left") { "right" => "right", "middle" => "middle", _ => "left" };
            let count = args.get("count").and_then(Value::as_i64).unwrap_or(1).clamp(1, 3);
            state.screens.call(state, bot_id, json!({"mode": "click", "x": x, "y": y, "button": button, "count": count}), 30).await?;
            format!("Clicked at ({x}, {y}).")
        }
        "computer_move" => { let (x, y) = xy(args, "x", "y")?; state.screens.call(state, bot_id, json!({"mode": "move", "x": x, "y": y}), 30).await?; format!("Moved the pointer to ({x}, {y}).") }
        "computer_drag" => { let ((x1, y1), (x2, y2)) = (xy(args, "from_x", "from_y")?, xy(args, "to_x", "to_y")?); state.screens.call(state, bot_id, json!({"mode": "drag", "x1": x1, "y1": y1, "x2": x2, "y2": y2}), 30).await?; format!("Dragged from ({x1}, {y1}) to ({x2}, {y2}).") }
        "computer_scroll" => {
            let ((x, y), dir, amount) = (xy(args, "x", "y")?, args.get("direction").and_then(Value::as_str).unwrap_or("down"), args.get("amount").and_then(Value::as_i64).unwrap_or(5).clamp(1, 30));
            if !matches!(dir, "up" | "down" | "left" | "right") { return Err("direction must be up, down, left or right".into()); }
            state.screens.call(state, bot_id, json!({"mode": "scroll", "x": x, "y": y, "direction": dir, "amount": amount}), 30).await?;
            format!("Scrolled {dir} {amount} steps at ({x}, {y}).")
        }
        "computer_type" => {
            let text = args.get("text").and_then(Value::as_str).unwrap_or("");
            if text.is_empty() { return Err("text is required".into()); }
            if text.chars().count() > 5000 { return Err("That's too much text to type at once (5000 characters max)".into()); }
            state.screens.call(state, bot_id, json!({"mode": "type", "text": text}), 30).await?;
            format!("Typed {} characters.", text.chars().count())
        }
        "computer_key" => {
            let keys = args.get("keys").or_else(|| args.get("key")).and_then(Value::as_str).unwrap_or("").trim().to_string();
            if !valid_keys(&keys) { return Err("keys must be xdotool key names like Return, ctrl+a, ctrl+shift+t, Page_Down (several separated by spaces)".into()); }
            state.screens.call(state, bot_id, json!({"mode": "key", "keys": keys}), 30).await?;
            format!("Pressed {keys}.")
        }
        "computer_open" => {
            let url = args.get("url").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if !(url.starts_with("https://") || url.starts_with("http://") || url == "about:blank") || url.len() > 4000 { return Err("url must start with https:// or http://".into()); }
            let same_tab = !args.get("new_tab").and_then(Value::as_bool).unwrap_or(false) && state.screens.call(state, bot_id, json!({"mode": "navigate", "url": url}), 45).await.is_ok();
            if !same_tab {
                state.screens.call(state, bot_id, json!({"mode": "open_tab", "url": url}), 45).await?;
                let _ = state.screens.call(state, bot_id, json!({"mode": "trim", "keep": MAX_TABS}), 30).await;
            }
            if same_tab { format!("Opened {url} in the tab in front.") } else { format!("Opened {url} in a new tab (at most {MAX_TABS} tabs are kept; the oldest close by themselves).") }
        }
        "computer_tabs" => {
            let (action, id) = (args.get("action").and_then(Value::as_str).unwrap_or("list"), args.get("id").and_then(Value::as_str).unwrap_or("").trim());
            let req = match action {
                "list" => json!({"mode": "tabs"}), "close_others" => json!({"mode": "close_others"}),
                "switch" | "close" if !id.is_empty() => json!({"mode": action, "id": id}),
                "switch" | "close" => return Err(format!("Give the id of the tab to {action} (from action list).")),
                _ => return Err("action must be list, switch, close or close_others".into()),
            };
            let v = state.screens.call(state, bot_id, req, 30).await?;
            let tabs: Vec<String> = v["tabs"].as_array().into_iter().flatten().map(|t| {
                format!("- [{}] {} — {}{}", t["id"].as_str().unwrap_or(""), crate::util::truncate_chars(t["title"].as_str().unwrap_or(""), 80), crate::util::truncate_chars(t["url"].as_str().unwrap_or(""), 160), if t["front"] == json!(true) { " (in front)" } else { "" })
            }).collect();
            format!("Tabs, most recently used first:\n{}\n", tabs.join("\n"))
        }
        "computer_images" => {
            let v = state.screens.call(state, bot_id, json!({"mode": "images", "sites": cfg.protected_sites}), 45).await?;
            if v["protected"] == json!(true) { return Ok(ToolOut { text: format!("{} is one of the user's protected sites: its pictures are hidden from Bots.", v["url"].as_str().unwrap_or("This page")), image: None }); }
            let lines: Vec<String> = v["images"].as_array().into_iter().flatten().map(|i| {
                let alt = i["alt"].as_str().filter(|a| !a.is_empty()).unwrap_or("(no description)");
                let size = match (i["w"].as_i64(), i["h"].as_i64()) { (Some(w), Some(h)) if w > 0 => format!(" ({w} x {h})"), _ => String::new() };
                let link = i["link"].as_str().filter(|l| !l.is_empty()).map(|l| format!("\n  links to {l}")).unwrap_or_default();
                format!("- {alt}{size}\n  {}{link}", i["src"].as_str().unwrap_or(""))
            }).collect();
            let url = v["url"].as_str().unwrap_or("");
            let text = if lines.is_empty() { format!("No pictures on {url} (scroll to load more, or show a screenshot instead).") } else { format!("Pictures on {url}, top to bottom. Show one with ![description](address).\n{}", lines.join("\n")) };
            return Ok(ToolOut { text, image: None });
        }
        "computer_wait" => { let secs = args.get("seconds").and_then(Value::as_f64).unwrap_or(2.0).clamp(0.5, 30.0); tokio::time::sleep(Duration::from_millis((secs * 1000.0) as u64)).await; format!("Waited {secs} seconds.") }
        other => return Err(format!("Unknown screen tool {other}")),
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    match screenshot(state, &cfg, bot_id).await {
        Ok(shot) => Ok(ToolOut { text: shot.text(&format!("{done} This is your screen now.")), image: shot.image }),
        Err(e) => Ok(ToolOut { text: format!("{done} {e}"), image: None }),
    }
}

pub fn tool_definitions() -> Vec<Value> {
    let xy = |desc: &str| json!({"type": "integer", "description": desc});
    vec![
        json!({"name": "computer_screenshot", "description": "See your own computer screen (1280 x 800, with a Chromium browser). The user can watch it live and take over. Coordinates in the other computer_* tools are pixels on this screenshot, (0,0) = top left.", "inputSchema": {"type": "object", "properties": {}}}),
        json!({"name": "computer_open", "description": "Open a web page in the browser on your screen, in the tab in front (or a new tab with new_tab:true, to keep the current page open). Returns a screenshot.", "inputSchema": {"type": "object", "properties": {"url": {"type": "string"}, "new_tab": {"type": "boolean"}}, "required": ["url"]}}),
        json!({"name": "computer_tabs", "description": "Manage the browser tabs on your screen: action list (each tab's id, title and address), switch or close (with the tab's id), or close_others (close every tab except the one in front). Close tabs you're done with. Returns a screenshot.", "inputSchema": {"type": "object", "properties": {"action": {"type": "string", "enum": ["list", "switch", "close", "close_others"]}, "id": {"type": "string"}}, "required": ["action"]}}),
        json!({"name": "computer_click", "description": "Click on your screen at (x, y). Returns a screenshot.", "inputSchema": {"type": "object", "properties": {"x": xy("pixels from the left"), "y": xy("pixels from the top"), "button": {"type": "string", "enum": ["left", "right", "middle"]}, "count": {"type": "integer", "description": "2 = double click"}}, "required": ["x", "y"]}}),
        json!({"name": "computer_type", "description": "Type text on your screen (into whatever has focus; click a field first). Returns a screenshot.", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}}),
        json!({"name": "computer_key", "description": "Press keys on your screen, e.g. 'Return', 'Tab', 'ctrl+a', 'ctrl+t', 'Page_Down', 'BackSpace'. Several presses: separate with spaces. To go to an address, use computer_open. Returns a screenshot.", "inputSchema": {"type": "object", "properties": {"keys": {"type": "string"}}, "required": ["keys"]}}),
        json!({"name": "computer_scroll", "description": "Scroll at (x, y). Returns a screenshot.", "inputSchema": {"type": "object", "properties": {"x": xy("pixels from the left"), "y": xy("pixels from the top"), "direction": {"type": "string", "enum": ["up", "down", "left", "right"]}, "amount": {"type": "integer", "description": "steps, default 5"}}, "required": ["x", "y", "direction"]}}),
        json!({"name": "computer_move", "description": "Move the pointer to (x, y) without clicking (e.g. to hover a menu). Returns a screenshot.", "inputSchema": {"type": "object", "properties": {"x": xy("pixels from the left"), "y": xy("pixels from the top")}, "required": ["x", "y"]}}),
        json!({"name": "computer_drag", "description": "Drag with the left button from one point to another. Returns a screenshot.", "inputSchema": {"type": "object", "properties": {"from_x": {"type": "integer"}, "from_y": {"type": "integer"}, "to_x": {"type": "integer"}, "to_y": {"type": "integer"}}, "required": ["from_x", "from_y", "to_x", "to_y"]}}),
        json!({"name": "computer_images", "description": "List the pictures on the page in front of your screen (description, size, web address, and the page each links to), top to bottom after the page's preview picture. Use a picture's address to show it in your reply: ![description](address).", "inputSchema": {"type": "object", "properties": {}}}),
        json!({"name": "computer_wait", "description": "Wait for a page to load or an animation to finish, then get a screenshot.", "inputSchema": {"type": "object", "properties": {"seconds": {"type": "number"}}}}),
        json!({"name": "request_control", "description": "Ask the user to take over your screen for something only they should do: logging in, a password or 2FA code, a CAPTCHA, a payment, or anything you're stuck on. First recall what you know about that site: the user may have told you how to get in or that they can't. A card with an 'Open screen' button appears in the chat and your turn ends there, so say anything else before calling it. The user's 'I'm done' arrives as their next message; then take a screenshot and continue.", "inputSchema": {"type": "object", "properties": {"reason": {"type": "string", "description": "What you need them to do, in one short sentence"}}, "required": ["reason"]}}),
    ]
}

// ------------------------------------------------------------------ live viewer proxies

pub async fn proxy(state: Shared, bot_id: String, mut socket: axum::extract::ws::WebSocket, port: u16) {
    use axum::extract::ws::Message as WsMessage;
    use tokio::io::AsyncReadExt;
    let Ok(tcp) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await else { let _ = socket.send(WsMessage::Close(None)).await; return; };
    let _ = tcp.set_nodelay(true);
    state.screens.viewer_joined(&bot_id).await;
    let (mut rd, mut wr) = tcp.into_split();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        tokio::select! {
            n = rd.read(&mut buf) => match n { Ok(0) | Err(_) => break, Ok(n) => if socket.send(WsMessage::Binary(buf[..n].to_vec().into())).await.is_err() { break; } },
            msg = socket.recv() => match msg {
                Some(Ok(WsMessage::Binary(b))) => if wr.write_all(&b).await.is_err() { break; },
                Some(Ok(WsMessage::Text(t))) => if wr.write_all(t.as_bytes()).await.is_err() { break; },
                Some(Ok(WsMessage::Ping(_))) | Some(Ok(WsMessage::Pong(_))) => {}
                _ => break,
            },
        }
    }
    state.screens.viewer_left(&bot_id).await;
}

pub async fn proxy_cdp(state: Shared, bot_id: String, mut socket: axum::extract::ws::WebSocket) {
    use axum::extract::ws::Message as WsMessage;
    let Ok(daemon) = state.screens.daemon(&state, &bot_id).await else { let _ = socket.send(WsMessage::Close(None)).await; return; };
    let mut rx = daemon.events.subscribe();
    daemon.viewer_join().await;
    state.screens.viewer_joined(&bot_id).await;
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(line) => if line.contains("\"type\":\"closed\"") || socket.send(WsMessage::Text(line.into())).await.is_err() { break; },
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            },
            msg = socket.recv() => match msg {
                Some(Ok(WsMessage::Text(t))) => { if daemon.send_line(&t).await.is_err() { break; } state.screens.touch(&bot_id, 0).await; }
                Some(Ok(WsMessage::Ping(_))) | Some(Ok(WsMessage::Pong(_))) => {}
                _ => break,
            },
        }
    }
    daemon.viewer_leave().await;
    state.screens.viewer_left(&bot_id).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(check: &str) -> Value {
        use std::{io::Write, process::Stdio};
        let mut child = std::process::Command::new("node").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("Node.js required");
        child.stdin.take().unwrap().write_all(format!("{BROWSER_JS}\n{check}").as_bytes()).expect("write node stdin");
        let out = child.wait_with_output().expect("Node.js output");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).expect("JSON from node")
    }

    #[test]
    fn protected_sites_hide_code_but_not_chat() {
        let code = ["def add(a, b):\n    return a + b", "const rows = await fetch(url);", "SELECT name FROM users WHERE id = 5", "git push origin main", "sudo systemctl restart nginx", "Traceback (most recent call last):\n  File \"app.py\", line 3, in <module>", "    at Object.<anonymous> (/srv/app/index.js:10:5)", "{\"key\": \"value\", \"n\": 2}", "print(\"hello\")", "x = 5", "public static void main(String[] args) {", "import pandas as pd", "user.save()", "TypeError: cannot read properties of undefined", "Here's what I ran:\nfor (let i = 0; i < n; i++) total += i"];
        let chat = ["can you check the ticket from yesterday?", "meeting at 3?", "https://example.com/page?id=5&x=2", "Thanks! See you Monday.", "for example: we could move it to Friday", "let me know if that works", "import the file into the sheet when you get a chance", "class starts at 3 pm", "Hey (quick question) can we talk?", "return the laptop by Friday", "UPDATE: the meeting moved to 4"];
        let v = node(&format!("console.log(JSON.stringify({{code: {}.map(looksLikeCode), chat: {}.map(looksLikeCode)}}))", json!(code), json!(chat)));
        for (i, s) in code.iter().enumerate() { assert_eq!(v["code"][i], json!(true), "should hide: {s}"); }
        for (i, s) in chat.iter().enumerate() { assert_eq!(v["chat"][i], json!(false), "should show: {s}"); }
    }

    #[test]
    fn protected_sites_match_their_subdomains_only() {
        let v = node(r#"const s = ['microsoft.com', 'slack.com']; console.log(JSON.stringify(['https://teams.microsoft.com/v2/', 'http://microsoft.com', 'https://app.slack.com/client', 'https://notmicrosoft.com/', 'https://microsoft.com.evil.io/', 'about:blank'].map((u) => protectedHost(u, s))))"#);
        assert_eq!(v, json!([true, true, true, false, false, false]));
    }

    #[test]
    fn the_browser_sends_the_next_frame_only_when_the_viewer_took_this_one() {
        let v = node(r#"const { Writable } = require('stream'); const slow = new Writable({ highWaterMark: 16, write(c, e, d) { setTimeout(d, 20); } }); let acks = 0; passFrame(slow, 'x'.repeat(100), () => acks++); const before = acks; slow.on('drain', () => setImmediate(() => console.log(JSON.stringify({ before, after: acks }))));"#);
        assert_eq!(v, json!({"before": 0, "after": 1}));
    }

    #[test]
    fn cdp_key_and_scroll_helpers_translate_xdotool_inputs() {
        let v = node(r#"console.log(JSON.stringify({ ret: parseKeySpec('Return', 'darwin'), newTab: parseKeySpec('ctrl+t', 'darwin'), address: parseKeySpec('ctrl+l', 'darwin'), selectAll: parseKeySpec('ctrl+a', 'darwin'), pageDown: parseKeySpec('Page_Down', 'darwin'), down: scrollDelta('down', 4), up: scrollDelta('up', 2) }))"#);
        assert_eq!(v["ret"]["key"], "Enter");
        assert_eq!(v["ret"]["windowsVirtualKeyCode"], 13);
        assert_eq!(v["newTab"]["browserAction"], "new_tab");
        assert_eq!(v["address"]["browserAction"], "address");
        assert_eq!(v["selectAll"]["commands"][0], "selectAll");
        assert_eq!(v["selectAll"]["modifiers"], 4);
        assert_eq!(v["pageDown"]["key"], "PageDown");
        assert_eq!(v["down"], json!({"deltaX": 0, "deltaY": 400}));
        assert_eq!(v["up"], json!({"deltaX": 0, "deltaY": -200}));
    }

    #[test]
    fn password_fill_rejects_visible_text_and_textarea_inputs() {
        let v = node(r#"
const mk = (tag, type, id, onFocus) => { const el = { tagName: tag, type, id, name: id, placeholder: '', autocomplete: '', value: '', disabled: false, readOnly: false, selectionStart: 0, selectionEnd: 0, getAttribute: () => '', getBoundingClientRect: () => ({ width: 120, height: 30 }), scrollIntoView: () => {}, select: () => {}, dispatchEvent: () => {}, compareDocumentPosition: () => 0, focus() { global.document.activeElement = el; if (onFocus) onFocus(el); } }; return el; };
const textEl = mk('INPUT', 'text', 'visible'), areaEl = mk('TEXTAREA', 'textarea', 'notes'), pwEl = mk('INPUT', 'password', 'pw'), sneakyEl = mk('INPUT', 'password', 'sneaky', (e) => { e.type = 'text'; });
global.getComputedStyle = () => ({ visibility: 'visible', display: 'block', opacity: '1' });
global.Node = { DOCUMENT_POSITION_FOLLOWING: 4 };
global.Event = class { constructor(t) { this.type = t; } };
global.document = { activeElement: textEl, querySelectorAll: () => [textEl, pwEl], querySelector: (s) => ({ '#visible': textEl, '#notes': areaEl, '#pw': pwEl, '#sneaky': sneakyEl }[s] || null) };
const r1 = FIND('focused', true);
global.document.activeElement = areaEl;
const r2 = FIND('focused', true), r3 = FIND('#visible', true), r4 = FIND('#notes', true), r5 = FIND('#sneaky', true), r6 = FIND('#pw', true), r7 = FIND('password', false);
global.document.activeElement = textEl;
const r8 = FIND('focused', false);
console.log(JSON.stringify({ r1, r2, r3, r4, r5, r6, r7, r8 }));"#);
        assert_eq!(v, json!({"r1": false, "r2": false, "r3": false, "r4": false, "r5": false, "r6": true, "r7": true, "r8": true}));
    }

    #[test]
    fn keep_logins_and_prep_profile_write_expected_preferences() {
        let dir = std::env::temp_dir().join(format!("obot-prefs-{}", std::process::id()));
        keep_logins(&dir);
        let p: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("Default/Preferences")).unwrap()).unwrap();
        assert_eq!(p["session"]["restore_on_startup"], json!(1));
        assert_eq!(p["credentials_enable_service"], json!(false));
        assert_eq!(p["profile"]["password_manager_enabled"], json!(false));
        assert_eq!(p["profile"]["exit_type"], json!("Normal"));
        assert_eq!(p["profile"]["exited_cleanly"], json!(true));
        let dir2 = std::env::temp_dir().join(format!("obot-prep-{}", std::process::id()));
        node(&format!("prepProfile({:?}); console.log(JSON.stringify(JSON.parse(fs.readFileSync({:?}, 'utf8'))))", dir2, dir2.join("Default/Preferences")));
        let p2: Value = serde_json::from_str(&std::fs::read_to_string(dir2.join("Default/Preferences")).unwrap()).unwrap();
        assert_eq!(p2["session"]["restore_on_startup"], json!(1));
        assert_eq!(p2["profile"]["password_manager_enabled"], json!(false));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn protected_and_dialog_notes_format_cleanly() {
        let on = Shot { image: Some((String::new(), String::new())), protected: true, dialog: dialog_note(&json!({"dialog": {"type": "confirm", "message": "Sure?"}})) };
        assert!(on.text("Your screen.").contains("confirm dialog is open: \"Sure?\"") && on.text("x").contains("Protected sites"));
        assert_eq!(Shot { image: None, protected: false, dialog: None }.text("Your screen."), "Your screen.");
    }

    #[tokio::test]
    async fn daemon_ndjson_handles_big_payloads_and_errors() {
        let script = r#"const rl = require('readline').createInterface({ input: process.stdin }); process.stdout.write(JSON.stringify({ type: 'ready' }) + '\n'); rl.on('line', (l) => { const m = JSON.parse(l); if (m.mode === 'big') process.stdout.write(JSON.stringify({ id: m.id, data: 'x'.repeat(300000) }) + '\n'); else if (m.mode === 'fail') process.stdout.write(JSON.stringify({ id: m.id, error: 'boom' }) + '\n'); });"#;
        let mut cmd = Command::new("node");
        cmd.args(["-e", script]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let d = Daemon::spawn_cmd(&mut cmd).await.unwrap();
        assert_eq!(d.call(json!({"mode": "big"}), 5).await.unwrap()["data"].as_str().map(str::len), Some(300_000));
        assert_eq!(d.call(json!({"mode": "fail"}), 5).await.unwrap_err(), "boom");
        d.kill().await;
        assert!(!d.is_alive());
    }

    #[tokio::test]
    async fn screens_starting_slot_never_blocks_other_bots() {
        let screens = Screens::default();
        let (tx, mut rx) = watch::channel(None::<Result<(), String>>);
        {
            let guard = StartingGuard { screens: &screens, bot_id: "bot-slow".into(), tx, display: Some(105), committed: false };
            screens.inner.lock().unwrap().slots.insert("bot-slow".into(), Slot::Starting(rx.clone()));
            screens.inner.lock().unwrap().reserved_displays.insert(105);
            let (d1, d2) = (screens.alloc_display(&[]).unwrap(), screens.alloc_display(&[]).unwrap());
            assert!(d1 != d2 && d1 != 105 && d2 != 105);
            assert!(!screens.is_running("bot-fast").await && screens.running_ids().await.is_empty());
            screens.viewer_joined("bot-fast").await;
            screens.inner.lock().unwrap().reserved_displays.remove(&d1);
            screens.inner.lock().unwrap().reserved_displays.remove(&d2);
            drop(guard); // simulates cancelled startup -> must clean up slot, display & wake waiters
        }
        assert!(rx.wait_for(|v| v.is_some()).await.unwrap().as_ref().unwrap().is_err());
        assert!(!screens.inner.lock().unwrap().slots.contains_key("bot-slow"));
        assert!(!screens.inner.lock().unwrap().reserved_displays.contains(&105));
        assert!(valid_keys("Return ctrl+a Page_Down") && !valid_keys("bad;key") && xy(&json!({"x": 10, "y": 20}), "x", "y").is_ok() && xy(&json!({"x": 9999, "y": 0}), "x", "y").is_err());
    }

    #[tokio::test]
    async fn daemon_exits_when_browser_is_gone() {
        let home = std::env::temp_dir().join(format!("obot-gone-{}", std::process::id()));
        let profile = home.join(".obot/screens/b1/profile");
        std::fs::create_dir_all(&profile).unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        std::fs::write(profile.join("DevToolsActivePort"), format!("{port}\n/devtools/browser/dead\n")).unwrap();
        let mut cmd = Command::new("node");
        cmd.args(["-e", BROWSER_JS]).env("HOME", &home).env("OB_BOT", "b1").env("OB_MODE", "daemon")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let res = Daemon::spawn_cmd(&mut cmd).await;
        let _ = std::fs::remove_dir_all(&home);
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn persistent_daemon_handles_1280x800_dropdown_and_native_cdp_dialogs() {
        use std::io::{Read, Write};
        let Some(chrome) = find_mac_browser() else { return };
        let home = std::env::temp_dir().join(format!("obot-cdp-{}", std::process::id()));
        let profile = home.join(".obot/screens/t1/profile");
        std::fs::create_dir_all(&profile).unwrap();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://localhost:{}", server.local_addr().unwrap().port());
        std::thread::spawn(move || {
            for mut s in server.incoming().flatten() {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let path = String::from_utf8_lossy(&buf[..n]).split_whitespace().nth(1).unwrap_or("/").to_string();
                let page = match path.as_str() {
                    "/bar" => r#"<a href="javascript:void(top.document.title='answer:'+confirm('I certify I have worked'))" style="position:absolute;left:10px;top:5px;width:100px;height:30px;display:block">Complete</a>"#,
                    "/body" => "<p>timesheet</p>",
                    "/frames" => r#"<html><head><title>start</title></head><frameset rows="40,*"><frame src="/bar"><frame src="/body"></frameset></html>"#,
                    _ => r#"<!doctype html><button style="position:absolute;left:100px;top:100px;width:200px;height:50px" onclick="window.n=(window.n||0)+1">x</button><select id="s" style="position:absolute;left:100px;top:300px;width:150px"><option>0</option><option>1</option><option>2</option><option>3</option></select><script>if (window.PublicKeyCredential) navigator.credentials.get({publicKey:{challenge:new Uint8Array(32),userVerification:'required',allowCredentials:[{type:'public-key',id:new Uint8Array(16),transports:['internal']}],timeout:60000}});</script>"#,
                };
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
            }
        });
        let mut browser = std::process::Command::new(&chrome).args(mac_browser_args(&profile, &chrome)).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        for _ in 0..50 { if profile.join("DevToolsActivePort").exists() { break; } tokio::time::sleep(Duration::from_millis(200)).await; }
        tokio::time::sleep(Duration::from_millis(400)).await;
        let mut cmd = Command::new("node");
        cmd.args(["-e", BROWSER_JS]).env("HOME", &home).env("OB_BOT", "t1").env("OB_MODE", "daemon")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let daemon = Daemon::spawn_cmd(&mut cmd).await.expect("daemon should start");
        let mut rx = daemon.events.subscribe();
        daemon.viewer_join().await;
        daemon.call(json!({"mode": "navigate", "url": format!("{base}/")}), 15).await.unwrap();
        daemon.call(json!({"mode": "click", "x": 150, "y": 125}), 15).await.unwrap();
        daemon.call(json!({"mode": "click", "x": 175, "y": 310}), 15).await.unwrap();
        let shot = daemon.call(json!({"mode": "screenshot"}), 15).await.unwrap();
        assert!(shot["data"].as_str().is_some_and(|d| d.len() > 100));
        // Live viewer multiplexed on the same daemon receives meta/frame events.
        let mut got_stream = false;
        while let Ok(ev) = rx.try_recv() { if ev.contains("\"type\":\"meta\"") || ev.contains("\"type\":\"frame\"") { got_stream = true; } }
        assert!(got_stream, "viewer stream should receive meta/frame from persistent daemon");
        daemon.viewer_leave().await;
        daemon.call(json!({"mode": "navigate", "url": format!("{base}/frames")}), 15).await.unwrap();
        daemon.call(json!({"mode": "click", "x": 60, "y": 20}), 15).await.unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        let dlg_shot = daemon.call(json!({"mode": "screenshot"}), 15).await.unwrap();
        assert_eq!(dlg_shot["dialog"]["type"], "confirm");
        assert!(dlg_shot["dialog"]["message"].as_str().unwrap_or("").contains("I certify I have worked"));
        daemon.call(json!({"mode": "key", "keys": "Return"}), 15).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(daemon.call(json!({"mode": "inspect"}), 15).await.unwrap()["title"], "answer:true");
        daemon.kill().await;
        let _ = browser.kill();
        let _ = browser.wait();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn macos_supports_cdp_screens() {
        assert!(platform_ok().is_ok());
        assert_eq!(is_cdp(), cfg!(target_os = "macos"));
    }
}
