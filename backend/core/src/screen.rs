//! Bot screens: every bot can have its own 1280 x 800 screen with a browser.
//!
//! - The bot sees and controls it with the computer_* tools (screenshots, clicks, typing, tabs).
//! - The user watches it live in the app and can take control via `/api/bots/{id}/screen/ws`.
//!
//! Where it runs:
//! - macOS host: Chrome/Chromium in `--headless=new` mode with a per-bot profile in
//!   `~/.obot/screens/<bot>/profile`, controlled and streamed live via Chrome DevTools Protocol (CDP).
//! - Windows host: virtual Linux desktop inside the WSL distro from Settings (`wsl.exe -d <distro> ...`).
//! - Linux host: virtual Linux desktop directly (Xvfb + openbox + x11vnc + Chromium).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use base64::Engine;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::config::Config;
use crate::state::Shared;
use crate::util::{hide_console, now_ms};

pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 800;
const FIRST_DISPLAY: u16 = 101;
/// Screens nobody watches or uses are stopped after this long (the browser profile is kept).
const IDLE_STOP_MS: i64 = 30 * 60 * 1000;

/// Linux programs a screen needs (checked by `status`, installed by `setup`).
const APT_PACKAGES: &str = "xvfb x11vnc xdotool imagemagick openbox x11-xserver-utils fonts-liberation fonts-dejavu-core fonts-noto-color-emoji";
const NEEDED: &[&str] = &["Xvfb", "x11vnc", "xdotool", "import", "openbox", "xsetroot"];

/// Finds the browser inside Linux: Playwright's Chromium, then Google Chrome, then a non-snap Chromium.
const FIND_BROWSER: &str = r#"B=$(ls -d "$HOME"/.cache/ms-playwright/chromium-*/chrome-linux*/chrome 2>/dev/null | sort -V | tail -1)
[ -z "$B" ] && B=$(command -v google-chrome || command -v google-chrome-stable || true)
[ -z "$B" ] && [ -x /usr/lib/chromium/chromium ] && B=/usr/lib/chromium/chromium
OBDIR="$HOME/.obot/screens/$OB_BOT"; OBPROF="$OBDIR/profile"
# Close the bot's browser cleanly (so it doesn't ask to restore pages next time).
ob_browser_close() {
  pkill -TERM -f -- "--user-data-dir=$OBPROF" 2>/dev/null || return 0
  for i in $(seq 30); do pgrep -f -- "--user-data-dir=$OBPROF" >/dev/null || return 0; sleep 0.1; done
  pkill -KILL -f -- "--user-data-dir=$OBPROF" 2>/dev/null; sleep 0.3
}
# Stop a screen's process group and wait until it is really gone (its exit trap closes
# the browser, which must finish before a new browser starts on the same profile).
ob_killgroup() {
  kill -TERM -- -"$1" 2>/dev/null || return 0
  for i in $(seq 60); do kill -0 -- -"$1" 2>/dev/null || return 0; sleep 0.1; done
  kill -KILL -- -"$1" 2>/dev/null; sleep 0.2
}
# Turn on "Continue where you left off". Without it Chrome deletes session cookies (which most
# school/work sign-ins use) every time it starts, so the bot was logged out after each restart.
# Also turn off Chrome's own password saving: logins live in the Vault, and the "Save password?"
# bubble after every sign-in cost the bot a step to close.
ob_keep_logins() {
  local pf="$OBPROF/Default/Preferences"; mkdir -p "$OBPROF/Default"
  [ -s "$pf" ] || { echo '{"session":{"restore_on_startup":1},"credentials_enable_service":false,"profile":{"password_manager_enabled":false}}' >"$pf"; return 0; }
  command -v python3 >/dev/null || return 0
  python3 - "$pf" <<'PY' 2>/dev/null || true
import json, sys
p = sys.argv[1]
d = json.load(open(p))
want = (d.get("session", {}).get("restore_on_startup") == 1 and d.get("credentials_enable_service") is False
        and d.get("profile", {}).get("password_manager_enabled") is False)
if not want:
    d.setdefault("session", {})["restore_on_startup"] = 1
    d["credentials_enable_service"] = False
    d.setdefault("profile", {})["password_manager_enabled"] = False
    json.dump(d, open(p, "w"), separators=(",", ":"))
PY
}
# Open a URL in the bot's browser (starts it if needed; otherwise a new tab).
ob_browser() {
  [ -n "$B" ] || { echo "No browser is installed for the screen" >&2; return 1; }
  if ! pgrep -f -- "--user-data-dir=$OBPROF" >/dev/null; then
    rm -f "$OBPROF"/Singleton* 2>/dev/null
    [ -f "$OBPROF/Default/Preferences" ] && sed -i 's/"exit_type":"Crashed"/"exit_type":"Normal"/; s/"exited_cleanly":false/"exited_cleanly":true/' "$OBPROF/Default/Preferences"
    ob_keep_logins
  fi
  setsid -f "$B" --user-data-dir="$OBPROF" --no-first-run --no-default-browser-check --disable-dev-shm-usage \
    --hide-crash-restore-bubble --password-store=basic --disable-features=Translate --remote-debugging-port=0 \
    --window-position=0,0 --window-size=1280,800 --start-maximized "$1" >>"$OBDIR/browser.log" 2>&1
}
"#;

/// Runs browser.js (the page in front, filling boxes, opening pages, tabs). The browser
/// picks its debugging port itself (--remote-debugging-port=0, reachable only from this computer)
/// and writes it to DevToolsActivePort in the profile.
const NODE_SCRIPT: &str = r#"[ -s "$HOME/.nvm/nvm.sh" ] && . "$HOME/.nvm/nvm.sh" >/dev/null 2>&1
export DISPLAY=":$OB_DISPLAY"
command -v node >/dev/null || { echo "Filling pages needs Node.js inside Linux. Open Settings › Computer › Bot screens and choose Set up again." >&2; exit 1; }
exec node -e "$OB_JS""#;
const BROWSER_JS: &str = include_str!("browser.js");
/// A Bot's browser keeps at most this many tabs; older ones are closed when it opens more.
const MAX_TABS: usize = 6;
/// Tabs kept when a screen starts (the browser reopens the last session's tabs).
const START_TABS: usize = 3;

/// The page in front of a Bot's screen.
pub struct Page {
    pub url: String,
    /// Set only for https:// pages.
    pub host: Option<String>,
}

/// One box to fill: `target` is "username", "password", "new_password", "one_time_code",
/// "focused" or a CSS selector.
pub struct Fill {
    pub target: String,
    pub value: String,
}

pub struct Filled {
    pub filled: Vec<String>,
    pub missing: Vec<String>,
}

async fn page_call(state: &Shared, bot_id: &str, req: Value) -> Result<Value, String> {
    let info = state.screens.ensure(state, bot_id).await?;
    let cfg = state.config.read().await.clone();
    let v = browser_run(&cfg, info.display, bot_id, req).await;
    state.screens.touch(bot_id, 0).await;
    v
}

async fn browser_run(cfg: &Config, display: u16, bot_id: &str, req: Value) -> Result<Value, String> {
    let out = if is_cdp() {
        mac_node_run(bot_id, &req, 45).await?
    } else {
        let env = [
            ("OB_DISPLAY", display.to_string()),
            ("OB_BOT", bot_id.to_string()),
            ("OB_JS", BROWSER_JS.to_string()),
            ("OB_REQ", req.to_string()),
        ];
        run(cfg, NODE_SCRIPT, &env, 45).await?
    };
    let text = String::from_utf8_lossy(&out);
    let v: Value = text.lines().rev().find_map(|l| serde_json::from_str(l).ok()).ok_or("The page helper didn't answer")?;
    match v.get("error").and_then(Value::as_str) {
        Some(e) => Err(e.to_string()),
        None => Ok(v),
    }
}

/// On macOS, Bot screens run headless Chrome directly via CDP (no Linux X11/VNC).
pub fn is_cdp() -> bool {
    cfg!(target_os = "macos")
}

/// Where Chrome/Chromium lives on a Mac: Google Chrome, Chromium, Brave, or Playwright's Chromium.
pub fn find_mac_browser() -> Option<PathBuf> {
    let direct = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    ];
    if let Some(p) = direct.iter().map(PathBuf::from).find(|p| p.is_file()) {
        return Some(p);
    }
    let home = dirs::home_dir()?;
    let cache = home.join("Library/Caches/ms-playwright");
    let mut found: Vec<PathBuf> = std::fs::read_dir(cache)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("chromium-"))
        .flat_map(|e| {
            let p = e.path();
            [
                p.join("chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"),
                p.join("chrome-mac/Chromium.app/Contents/MacOS/Chromium"),
                p.join("chrome-mac-arm64/Chromium.app/Contents/MacOS/Chromium"),
            ]
        })
        .filter(|p| p.is_file())
        .collect();
    found.sort();
    found.pop()
}

/// Where Node.js lives on a Mac (needed to speak CDP to Chrome).
pub fn find_node() -> Option<PathBuf> {
    if let Ok(p) = which::which("node") {
        return Some(p);
    }
    let home = dirs::home_dir()?;
    let direct = [
        home.join(".local/bin/node"),
        PathBuf::from("/opt/homebrew/bin/node"),
        PathBuf::from("/usr/local/bin/node"),
    ];
    if let Some(p) = direct.into_iter().find(|p| p.is_file()) {
        return Some(p);
    }
    let nvm = home.join(".nvm/versions/node");
    let mut vers: Vec<PathBuf> = std::fs::read_dir(nvm)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("bin/node"))
        .filter(|p| p.is_file())
        .collect();
    vers.sort();
    vers.pop()
}

/// How a Bot screen's Chrome starts on macOS.
/// - `WebAuth` off: a headless browser can't do Touch ID or passkeys, yet it says it can, and the
///   passkey dialog it then opens is invisible but blocks every click and key on the page (Duo got
///   stuck on "Use Touch ID"). Without it, sites offer their other sign-in options.
/// - `--test-type` hides the "unsupported command-line flag" bar that flag would put over the page.
/// - `AutomationControlled` off and a normal Chrome name: headless Chrome calls itself
///   "HeadlessChrome" and sets `navigator.webdriver`, and Google sign-in refuses both ("This
///   browser or app may not be secure").
fn mac_browser_args(profile: &Path, browser: &Path) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--headless=new".to_string(),
        format!("--user-data-dir={}", profile.display()),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--hide-crash-restore-bubble".into(),
        "--disable-features=Translate".into(),
        "--disable-blink-features=WebAuth,AutomationControlled".into(),
        "--test-type".into(),
        "--password-store=basic".into(),
        "--use-mock-keychain".into(),
        "--remote-debugging-port=0".into(),
        format!("--window-size={WIDTH},{HEIGHT}"),
    ];
    if let Some(major) = mac_browser_major(browser) {
        args.push(format!("--user-agent=Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36"));
    }
    args.push("about:blank".into());
    args
}

/// The browser's main version (158 for Chrome 158.0.8127.91), from its app's Info.plist.
fn mac_browser_major(browser: &Path) -> Option<u32> {
    let plist = std::fs::read_to_string(browser.parent()?.parent()?.join("Info.plist")).ok()?;
    let after = plist.split("<key>CFBundleShortVersionString</key>").nth(1)?;
    after.split("<string>").nth(1)?.split('.').next()?.trim().parse().ok()
}

fn mac_profile_dir(bot_id: &str) -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or("Couldn't find your home folder")?;
    Ok(home.join(".obot").join("screens").join(bot_id).join("profile"))
}

/// Keep session cookies across restarts and turn off Chrome's own password-saving bubble.
fn mac_keep_logins(profile: &Path) {
    let def = profile.join("Default");
    let _ = std::fs::create_dir_all(&def);
    let pf = def.join("Preferences");
    let mut v: Value = std::fs::read_to_string(&pf)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    if !v.is_object() {
        v = json!({});
    }
    v["session"]["restore_on_startup"] = json!(1);
    v["credentials_enable_service"] = json!(false);
    v["profile"]["password_manager_enabled"] = json!(false);
    v["profile"]["exit_type"] = json!("Normal");
    v["profile"]["exited_cleanly"] = json!(true);
    let _ = std::fs::write(&pf, serde_json::to_vec(&v).unwrap_or_default());
}

async fn mac_close_browser(profile: &Path) {
    let flag = format!("--user-data-dir={}", profile.display());
    let _ = Command::new("pkill").args(["-TERM", "-f", "--", &flag]).stdout(Stdio::null()).stderr(Stdio::null()).status().await;
    for _ in 0..30 {
        let alive = Command::new("pgrep").args(["-f", "--", &flag]).stdout(Stdio::null()).stderr(Stdio::null()).status().await.is_ok_and(|s| s.success());
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = Command::new("pkill").args(["-KILL", "-f", "--", &flag]).stdout(Stdio::null()).stderr(Stdio::null()).status().await;
    for name in ["SingletonLock", "SingletonCookie", "SingletonSocket", "DevToolsActivePort"] {
        let _ = std::fs::remove_file(profile.join(name));
    }
}

async fn mac_node_run(bot_id: &str, req: &Value, secs: u64) -> Result<Vec<u8>, String> {
    let node = find_node().ok_or("Bot screens on Mac need Node.js 22 or newer (install from nodejs.org or with `brew install node`).")?;
    let mut cmd = Command::new(node);
    cmd.args(["-e", BROWSER_JS])
        .env("OB_BOT", bot_id)
        .env("OB_REQ", req.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(secs), cmd.output())
        .await
        .map_err(|_| "The screen didn't respond in time".to_string())?
        .map_err(|e| format!("Couldn't start Node.js ({e})"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() { "The screen helper failed".into() } else { crate::util::truncate_chars(&err, 300) });
    }
    Ok(out.stdout)
}

/// Which page is in front on the Bot's screen.
pub async fn page_inspect(state: &Shared, bot_id: &str) -> Result<Page, String> {
    let v = page_call(state, bot_id, json!({"mode": "inspect"})).await?;
    let url = v["url"].as_str().unwrap_or("").to_string();
    Ok(Page { host: crate::logins::https_host(&url), url })
}

/// Type values into boxes on the page in front, only if it's still on `host` (https).
pub async fn page_fill(state: &Shared, bot_id: &str, host: &str, fields: &[Fill]) -> Result<Filled, String> {
    let fields: Vec<Value> = fields.iter().map(|f| json!({"target": f.target, "value": f.value})).collect();
    let v = page_call(state, bot_id, json!({"mode": "fill", "host": host, "fields": fields})).await?;
    let list = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    Ok(Filled { filled: list("filled"), missing: list("missing") })
}

/// Starts one screen and keeps running until it is stopped. Prints READY when usable.
const START_SCRIPT: &str = r#"set -u
N="$OB_DISPLAY"; P="$OB_PORT"; DIR="$HOME/.obot/screens/$OB_BOT"
mkdir -p "$DIR/profile"; chmod 700 "$HOME/.obot" "$HOME/.obot/screens" "$DIR" 2>/dev/null
PGF="$DIR/screen.pgid"
# This Bot's screen left over from an earlier run of oBot: stop it first.
__FIND_BROWSER__
[ -f "$PGF" ] && ob_killgroup "$(cat "$PGF")"
ob_browser_close
# Another program (or another oBot server on this computer) uses this display: oBot picks the next one.
L="/tmp/.X$N-lock"
if [ -f "$L" ] && [ -d "/proc/$(tr -dc 0-9 < "$L")" ]; then echo BUSY; exit 0; fi
rm -f "$L" "/tmp/.X11-unix/X$N"
echo $$ > "$PGF"
trap 'trap - EXIT INT TERM HUP; ob_browser_close; kill -- -$$ 2>/dev/null; exit 0' EXIT INT TERM HUP
export DISPLAY=":$N"
unset WAYLAND_DISPLAY
Xvfb ":$N" -screen 0 1280x800x24 -nolisten tcp >/dev/null 2>&1 &
ok=0; for i in $(seq 100); do xdotool getdisplaygeometry >/dev/null 2>&1 && { ok=1; break; }; sleep 0.1; done
[ $ok = 1 ] || { echo "ERROR the virtual display didn't start"; exit 1; }
xsetroot -solid '#151517'
openbox >/dev/null 2>&1 &
x11vnc -storepasswd "$OB_PW" "$DIR/vncpass" >/dev/null 2>&1
x11vnc -display ":$N" -rfbport "$P" -localhost -rfbauth "$DIR/vncpass" -forever -shared -noxdamage -quiet >/dev/null 2>&1 &
ok=0; for i in $(seq 100); do (exec 3<>"/dev/tcp/127.0.0.1/$P") 2>/dev/null && { ok=1; break; }; sleep 0.1; done
[ $ok = 1 ] || { echo "ERROR the screen sharing server didn't start"; exit 1; }
ob_browser about:blank || true
# Wait for the browser window (it reopens the last tabs), so the first screenshot isn't a blank screen.
for i in $(seq 150); do xdotool search --onlyvisible --class '[Cc]hrom' >/dev/null 2>&1 && break; sleep 0.1; done
sleep 1
echo READY
wait
"#;

struct Screen {
    display: u16,
    password: String,
    child: Child,
    last_used: i64,
    viewers: usize,
}

#[derive(Default)]
pub struct Screens {
    inner: Mutex<HashMap<String, Screen>>,
    /// Set once screens left behind by an earlier run of oBot have been stopped.
    swept: std::sync::atomic::AtomicBool,
}

/// Stops the screens and browsers of this server's Bots (OB_BOTS) left running by an earlier run of
/// oBot (for example after the server was killed or the computer slept). Screens of Bots it doesn't
/// know belong to another oBot server on the same computer and are left alone.
/// Screens started before oBot 0.2.7 kept their process group in /tmp/obot-screen-<display>.pgid:
/// those are stopped only when one of this server's Bots' browsers runs in them.
/// Screens from before the rename to oBot used the name "openbot": stop those too, then move their
/// folder (with each Bot's browser logins) to ~/.obot.
const SWEEP_SCRIPT: &str = r#"for b in $OB_BOTS; do
  f="$HOME/.obot/screens/$b/screen.pgid"; [ -f "$f" ] && ob_killgroup "$(cat "$f")"; rm -f "$f"
  OBPROF="$HOME/.obot/screens/$b/profile"; ob_browser_close
done
for f in /tmp/obot-screen-*.pgid; do
  [ -f "$f" ] || continue; g=$(tr -dc 0-9 < "$f")
  [ -n "$g" ] && pgrep -g "$g" >/dev/null || { rm -f "$f"; continue; }
  for b in $OB_BOTS; do
    if pgrep -a -g "$g" | grep -q -- "--user-data-dir=$HOME/.obot/screens/$b/"; then ob_killgroup "$g"; rm -f "$f"; break; fi
  done
done
for f in /tmp/openbot-screen-*.pgid; do [ -f "$f" ] && ob_killgroup "$(cat "$f")"; rm -f "$f"; done
pkill -TERM -f -- "--user-data-dir=$HOME/.openbot/screens/" 2>/dev/null; sleep 0.5
if [ -d "$HOME/.openbot" ] && [ ! -e "$HOME/.obot" ]; then
  pkill -KILL -f -- "--user-data-dir=$HOME/.openbot/screens/" 2>/dev/null; mv "$HOME/.openbot" "$HOME/.obot"
fi; true"#;

/// What the app needs to connect a viewer.
pub struct Info {
    pub display: u16,
    pub port: u16,
    pub password: String,
    /// The screen was off and was started just now.
    pub started: bool,
}

fn port_of(display: u16) -> u16 {
    15900 + display
}

/// Can this computer run bot screens at all? Err = a sentence for the user.
pub fn platform_ok() -> Result<(), String> {
    if cfg!(windows) || cfg!(target_os = "linux") || cfg!(target_os = "macos") {
        Ok(())
    } else {
        Err("Bot screens aren't supported on this computer.".into())
    }
}

/// A command that runs `bash -c <script>` inside Linux, with `env` passed to it.
fn linux(cfg: &Config, script: &str, env: &[(&str, String)], root: bool) -> Command {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("wsl.exe");
        c.args(["-d", &cfg.wsl_distro]);
        if root {
            c.args(["-u", "root"]);
        }
        c.args(["--exec", "setsid", "-w", "bash", "-c", script]);
        // Windows -> WSL only passes variables listed in WSLENV.
        let names: Vec<&str> = env.iter().map(|(k, _)| *k).collect();
        if !names.is_empty() {
            let mut list = std::env::var("WSLENV").unwrap_or_default();
            for n in names {
                if !list.is_empty() {
                    list.push(':');
                }
                list.push_str(n);
            }
            c.env("WSLENV", list);
        }
        c
    } else {
        let mut c = Command::new("setsid");
        c.args(["-w", "bash", "-c", script]);
        c
    };
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    hide_console(&mut cmd);
    cmd
}

/// Run a short Linux command and return its output (stdout bytes, or an error sentence).
async fn run(cfg: &Config, script: &str, env: &[(&str, String)], secs: u64) -> Result<Vec<u8>, String> {
    let out = tokio::time::timeout(Duration::from_secs(secs), linux(cfg, script, env, false).output())
        .await
        .map_err(|_| "The screen didn't respond in time".to_string())?
        .map_err(|e| format!("Couldn't reach Linux ({e})"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() { "The screen command failed".into() } else { crate::util::truncate_chars(&err, 300) });
    }
    Ok(out.stdout)
}

/// Is everything installed? `{supported, reason, ready, missing[], browser, mode}`
pub async fn status(cfg: &Config) -> Value {
    if let Err(reason) = platform_ok() {
        return json!({"supported": false, "reason": reason, "ready": false, "missing": []});
    }
    if is_cdp() {
        let browser = find_mac_browser();
        let node = find_node();
        let mut missing: Vec<&str> = vec![];
        if browser.is_none() {
            missing.push("Chrome or Chromium");
        }
        if node.is_none() {
            missing.push("Node.js");
        }
        return json!({
            "supported": true,
            "ready": missing.is_empty(),
            "missing": missing,
            "browser": browser.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
            "where": "Chrome on this Mac",
            "mode": "cdp",
        });
    }
    let script = format!(
        "{FIND_BROWSER}for t in {}; do command -v $t >/dev/null || echo \"missing $t\"; done; [ -n \"$B\" ] && echo \"browser $B\" || echo 'missing browser'",
        NEEDED.join(" ")
    );
    match run(cfg, &script, &[], 30).await {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out);
            let missing: Vec<String> = text.lines().filter_map(|l| l.strip_prefix("missing ").map(str::to_string)).collect();
            let browser = text.lines().find_map(|l| l.strip_prefix("browser ")).unwrap_or("").to_string();
            json!({"supported": true, "ready": missing.is_empty(), "missing": missing, "browser": browser,
                   "where": if cfg!(windows) { format!("WSL ({})", cfg.wsl_distro) } else { "Linux".into() },
                   "mode": "vnc"})
        }
        Err(e) => json!({"supported": true, "ready": false, "missing": ["linux"], "mode": "vnc",
                         "reason": if cfg!(windows) { format!("Couldn't start WSL ({}): {e}. Install it with `wsl --install` in an admin PowerShell, or pick the right distro in Settings.", cfg.wsl_distro) } else { e }}),
    }
}

/// Install what screens need. Windows: runs apt as root inside WSL; macOS: installs Playwright Chromium if needed.
/// Returns a short log, or an error sentence.
pub async fn setup(cfg: &Config) -> Result<String, String> {
    platform_ok()?;
    if is_cdp() {
        if find_node().is_none() {
            return Err("Install Node.js 22+ on this Mac first (from nodejs.org or `brew install node`), then try again.".into());
        }
        if find_mac_browser().is_some() {
            return Ok("Chrome is already installed and ready for Bot screens.".into());
        }
        let npx = find_node()
            .and_then(|n| n.parent().map(|d| d.join("npx")))
            .filter(|p| p.is_file())
            .or_else(|| which::which("npx").ok())
            .ok_or("Install Google Chrome (google.com/chrome) on this Mac, then try again.")?;
        let out = tokio::time::timeout(
            Duration::from_secs(1200),
            Command::new(npx).args(["-y", "playwright@1.56.1", "install", "chromium"]).stdin(Stdio::null()).output(),
        )
        .await
        .map_err(|_| "Installing Chromium took too long".to_string())?
        .map_err(|e| format!("Couldn't install Chromium: {e}"))?;
        if !out.status.success() {
            return Err("Couldn't install Chromium automatically. Install Google Chrome (google.com/chrome) instead.".into());
        }
        return Ok("Installed Chromium for Bot screens on this Mac.".into());
    }
    if !cfg!(windows) {
        return Err(format!(
            "Run this once in a terminal on this computer, then try again:\nsudo apt-get install -y {APT_PACKAGES} && npx -y playwright install --with-deps chromium"
        ));
    }
    let apt = format!("export DEBIAN_FRONTEND=noninteractive; apt-get update -qq && apt-get install -y -qq --no-install-recommends {APT_PACKAGES} >/dev/null && echo 'Installed screen programs'");
    let out = tokio::time::timeout(Duration::from_secs(1200), linux(cfg, &apt, &[], true).output())
        .await
        .map_err(|_| "Installing took too long".to_string())?
        .map_err(|e| format!("Couldn't start WSL: {e}"))?;
    if !out.status.success() {
        return Err(format!("Installing the screen programs failed: {}", crate::util::truncate_chars(String::from_utf8_lossy(&out.stderr).trim(), 400)));
    }
    let mut log = String::from_utf8_lossy(&out.stdout).trim().to_string();
    // The browser: Playwright's Chromium (needs Node in Linux), else Google Chrome on x86-64.
    let browser = format!(
        r#"{FIND_BROWSER}[ -n "$B" ] && {{ echo "Browser already installed"; exit 0; }}
for f in "$HOME/.nvm/nvm.sh"; do [ -s "$f" ] && . "$f" >/dev/null 2>&1; done
if command -v npx >/dev/null; then npx -y playwright@1.56.1 install chromium >/tmp/obot-browser.log 2>&1 && echo "Installed Chromium" && exit 0; fi
exit 3"#
    );
    match tokio::time::timeout(Duration::from_secs(1200), linux(cfg, &browser, &[], false).output()).await {
        Ok(Ok(o)) if o.status.success() => log.push_str(&format!("\n{}", String::from_utf8_lossy(&o.stdout).trim())),
        _ => {
            let chrome = "export DEBIAN_FRONTEND=noninteractive; [ \"$(dpkg --print-architecture)\" = amd64 ] || exit 4; cd /tmp && curl -fsSLo chrome.deb https://dl.google.com/linux/direct/google-chrome-stable_current_amd64.deb && apt-get install -y -qq ./chrome.deb >/dev/null && rm -f chrome.deb && echo 'Installed Google Chrome'";
            let o = tokio::time::timeout(Duration::from_secs(1200), linux(cfg, chrome, &[], true).output())
                .await
                .map_err(|_| "Installing the browser took too long".to_string())?
                .map_err(|e| e.to_string())?;
            if !o.status.success() {
                return Err("Couldn't install a browser for the screens. Install Node.js in WSL (then try again) or Google Chrome.".into());
            }
            log.push_str(&format!("\n{}", String::from_utf8_lossy(&o.stdout).trim()));
        }
    }
    // Chromium's own libraries (Playwright knows the list).
    let deps = "for f in /home/*/.nvm/nvm.sh; do [ -s \"$f\" ] && . \"$f\" >/dev/null 2>&1; done; command -v npx >/dev/null && DEBIAN_FRONTEND=noninteractive npx -y playwright@1.56.1 install-deps chromium >/dev/null 2>&1; true";
    let _ = tokio::time::timeout(Duration::from_secs(1200), linux(cfg, deps, &[], true).output()).await;
    Ok(log)
}

fn random_password() -> String {
    // VNC passwords are at most 8 characters.
    crate::util::random_token(16).chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect()
}

impl Screens {
    /// Start the bot's screen if it isn't running. Returns how to reach it.
    pub async fn ensure(&self, state: &Shared, bot_id: &str) -> Result<Info, String> {
        platform_ok()?;
        let cfg = state.config.read().await.clone();
        let mut map = self.inner.lock().await;
        if let Some(s) = map.get_mut(bot_id) {
            if matches!(s.child.try_wait(), Ok(None)) {
                s.last_used = now_ms();
                return Ok(Info { display: s.display, port: port_of(s.display), password: s.password.clone(), started: false });
            }
            map.remove(bot_id);
        }
        if is_cdp() {
            let browser = find_mac_browser().ok_or("No Chrome or Chromium browser found on this Mac. Open Settings › Computer › Bot screens to set it up.")?;
            if find_node().is_none() {
                return Err("Bot screens on Mac need Node.js 22 or newer (install from nodejs.org or `brew install node`).".into());
            }
            let profile = mac_profile_dir(bot_id)?;
            std::fs::create_dir_all(&profile).map_err(|e| format!("Couldn't create the screen profile folder: {e}"))?;
            #[cfg(unix)]
            if let Some(parent) = profile.parent() {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
            mac_close_browser(&profile).await;
            mac_keep_logins(&profile);
            let mut cmd = Command::new(&browser);
            cmd.args(mac_browser_args(&profile, &browser))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
            let mut child = cmd.spawn().map_err(|e| format!("Couldn't start Chrome for the screen: {e}"))?;
            let port_file = profile.join("DevToolsActivePort");
            let mut ready = false;
            for _ in 0..150 {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
                if let Ok(text) = std::fs::read_to_string(&port_file) {
                    if let Some(port) = text.lines().next().and_then(|l| l.trim().parse::<u16>().ok()) {
                        let ok = tokio::task::spawn_blocking(move || {
                            ureq::AgentBuilder::new()
                                .timeout(Duration::from_millis(500))
                                .build()
                                .get(&format!("http://127.0.0.1:{port}/json/version"))
                                .call()
                                .is_ok()
                        })
                        .await
                        .unwrap_or(false);
                        if ok {
                            ready = true;
                            break;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if !ready {
                let _ = child.kill().await;
                return Err("Chrome didn't finish starting in time. Try again, or check that Chrome works on this Mac.".into());
            }
            map.insert(bot_id.to_string(), Screen { display: 0, password: String::new(), child, last_used: now_ms(), viewers: 0 });
            drop(map);
            state.emit("screen.updated", json!({"bot_id": bot_id, "running": true}));
            let (c, b) = (cfg.clone(), bot_id.to_string());
            tokio::spawn(async move {
                let _ = browser_run(&c, 0, &b, json!({"mode": "trim", "keep": START_TABS})).await;
            });
            return Ok(Info { display: 0, port: 0, password: String::new(), started: true });
        }
        if !self.swept.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let ids: Vec<String> = state.db.list_bots().unwrap_or_default().into_iter().map(|b| b.id).collect();
            let _ = run(&cfg, &format!("{FIND_BROWSER}{SWEEP_SCRIPT}"), &[("OB_BOT", String::new()), ("OB_BOTS", ids.join(" "))], 60).await;
        }
        let mut used: Vec<u16> = map.values().map(|s| s.display).collect();
        let password = random_password();
        let script = START_SCRIPT.replace("__FIND_BROWSER__", FIND_BROWSER);
        // A display number something else uses answers BUSY: try the next one.
        let (display, mut child, mut lines, ready) = loop {
            let display = (FIRST_DISPLAY..FIRST_DISPLAY + 400).find(|d| !used.contains(d)).ok_or("Too many screens are open")?;
            let env = [
                ("OB_DISPLAY", display.to_string()),
                ("OB_PORT", port_of(display).to_string()),
                ("OB_PW", password.clone()),
                ("OB_BOT", bot_id.to_string()),
            ];
            let mut child = linux(&cfg, &script, &env, false).spawn().map_err(|e| format!("Couldn't start the screen: {e}"))?;
            let stdout = child.stdout.take().ok_or("no output from the screen")?;
            let mut lines = BufReader::new(stdout).lines();
            let ready = tokio::time::timeout(Duration::from_secs(40), async {
                while let Ok(Some(line)) = lines.next_line().await {
                    match line.trim() {
                        "READY" => return Ok(true),
                        "BUSY" => return Ok(false),
                        l => {
                            if let Some(e) = l.strip_prefix("ERROR ") {
                                return Err(e.to_string());
                            }
                        }
                    }
                }
                Err("the screen stopped while starting".to_string())
            })
            .await;
            if matches!(ready, Ok(Ok(false))) && used.len() < 400 {
                let _ = child.wait().await;
                used.push(display);
                continue;
            }
            break (display, child, lines, ready);
        };
        match ready {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => return Err("Too many screens are open".into()),
            Ok(Err(e)) => {
                let _ = child.kill().await;
                let st = status(&cfg).await;
                if st["ready"] == json!(false) {
                    return Err("Bot screens aren't set up on this computer yet. Open Settings › Computer › Bot screens and choose Set up.".into());
                }
                return Err(format!("The screen couldn't start: {e}"));
            }
            Err(_) => {
                let _ = child.kill().await;
                return Err("The screen took too long to start".into());
            }
        }
        // Keep draining output so the pipe never fills.
        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        map.insert(bot_id.to_string(), Screen { display, password: password.clone(), child, last_used: now_ms(), viewers: 0 });
        drop(map);
        state.emit("screen.updated", json!({"bot_id": bot_id, "running": true}));
        // The browser reopened the last session's tabs (that keeps logins); close all but the newest few.
        let (c, b) = (cfg.clone(), bot_id.to_string());
        tokio::spawn(async move {
            let _ = browser_run(&c, display, &b, json!({"mode": "trim", "keep": START_TABS})).await;
        });
        Ok(Info { display, port: port_of(display), password, started: true })
    }

    /// Bots whose screen is running now.
    pub async fn running_ids(&self) -> Vec<String> {
        let mut map = self.inner.lock().await;
        map.retain(|_, s| matches!(s.child.try_wait(), Ok(None)));
        map.keys().cloned().collect()
    }

    /// Stop the bot's screen (its browser profile stays).
    pub async fn stop(&self, state: &Shared, bot_id: &str) {
        let removed = self.inner.lock().await.remove(bot_id);
        if let Some(mut s) = removed {
            if is_cdp() {
                if let Ok(profile) = mac_profile_dir(bot_id) {
                    mac_close_browser(&profile).await;
                }
                let _ = s.child.kill().await;
            } else {
                let cfg = state.config.read().await.clone();
                let script = format!("{FIND_BROWSER}PGF=\"$OBDIR/screen.pgid\"; [ -f \"$PGF\" ] && ob_killgroup \"$(cat \"$PGF\")\"; ob_browser_close; rm -f \"$PGF\"; true");
                let _ = run(&cfg, &script, &[("OB_DISPLAY", s.display.to_string()), ("OB_BOT", bot_id.to_string())], 20).await;
                let _ = s.child.kill().await;
            }
            state.emit("screen.updated", json!({"bot_id": bot_id, "running": false}));
        }
    }

    /// Stop every running screen (called when the desktop app quits).
    pub async fn stop_all(&self, state: &Shared) {
        let ids: Vec<String> = self.inner.lock().await.keys().cloned().collect();
        for id in ids {
            self.stop(state, &id).await;
        }
    }

    pub async fn is_running(&self, bot_id: &str) -> bool {
        let mut map = self.inner.lock().await;
        match map.get_mut(bot_id) {
            Some(s) => matches!(s.child.try_wait(), Ok(None)),
            None => false,
        }
    }

    async fn touch(&self, bot_id: &str, viewers: isize) {
        if let Some(s) = self.inner.lock().await.get_mut(bot_id) {
            s.last_used = now_ms();
            s.viewers = (s.viewers as isize + viewers).max(0) as usize;
        }
    }

    pub async fn viewer_joined(&self, bot_id: &str) {
        self.touch(bot_id, 1).await;
    }
    pub async fn viewer_left(&self, bot_id: &str) {
        self.touch(bot_id, -1).await;
    }

    /// Stop screens nobody has used for a while (checked every minute).
    pub fn spawn_reaper(state: Shared) {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            loop {
                tick.tick().await;
                let idle: Vec<String> = {
                    let map = state.screens.inner.lock().await;
                    map.iter()
                        .filter(|(_, s)| s.viewers == 0 && now_ms() - s.last_used > IDLE_STOP_MS)
                        .map(|(id, _)| id.clone())
                        .collect()
                };
                for id in idle {
                    if state.runs.lock().await.contains_key(&id) {
                        continue;
                    }
                    state.screens.stop(&state, &id).await;
                }
            }
        });
    }
}

// ---------------------------------------------------------------- computer tools

/// A tool result for the bot: text plus an optional screenshot.
pub struct ToolOut {
    pub text: String,
    pub image: Option<(String, String)>, // (base64, mime)
}

const NOT_SHIELDED: &str = "A page on one of the user's protected sites couldn't be covered safely, so no screenshot was taken. Try again in a moment.";

/// Told to the Bot with a screenshot of a protected site, so it knows the gray boxes are on purpose.
const PROTECTED_NOTE: &str = "Gray boxes on this page are code, pictures or files the user hid from Bots (Settings › Protected sites). \
    Don't try to reveal them; work with the rest of the page.";

/// A screenshot, and whether a page on a protected site is on it.
struct Shot {
    image: (String, String),
    protected: bool,
}

impl Shot {
    /// The tool's text: `text`, plus PROTECTED_NOTE when a protected page is on screen.
    fn text(&self, text: &str) -> String {
        if self.protected {
            format!("{text} {PROTECTED_NOTE}")
        } else {
            text.to_string()
        }
    }
}

/// Covers code, pictures and files in every tab on the user's protected sites (browser.js SHIELD).
/// Ok((fresh, shown)): fresh = a page didn't have the cover yet (it has now); shown = a covered page is on screen.
async fn shield(cfg: &Config, display: u16, bot_id: &str) -> Result<(bool, bool), String> {
    let v = browser_run(cfg, display, bot_id, json!({"mode": "shield", "sites": cfg.protected_sites})).await.map_err(|e| format!("{NOT_SHIELDED} ({e})"))?;
    Ok((v["fresh"].as_bool().unwrap_or(true), v["shown"].as_bool().unwrap_or(true)))
}

/// The Bot's screen as a picture. With protected sites set, every capture sits between two cover
/// checks: if a page arrived without its cover meanwhile (it loaded during the capture), the picture
/// may show it, so it's thrown away and taken again. It never fails open.
async fn screenshot(cfg: &Config, display: u16, bot_id: &str) -> Result<Shot, String> {
    if cfg.protected_sites.is_empty() {
        return Ok(Shot { image: capture(cfg, display, bot_id).await?, protected: false });
    }
    let (mut fresh, mut shown) = shield(cfg, display, bot_id).await?;
    for _ in 0..3 {
        if fresh {
            // Let the page draw itself with the cover first.
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let image = capture(cfg, display, bot_id).await?;
        let (fresh_after, shown_after) = shield(cfg, display, bot_id).await?;
        if !fresh_after {
            return Ok(Shot { image, protected: shown || shown_after });
        }
        (fresh, shown) = (fresh_after, shown_after);
    }
    Err(NOT_SHIELDED.into())
}

async fn capture(cfg: &Config, display: u16, bot_id: &str) -> Result<(String, String), String> {
    if is_cdp() {
        let v = browser_run(cfg, display, bot_id, json!({"mode": "screenshot"})).await?;
        let data = v["data"].as_str().unwrap_or("").to_string();
        if data.len() < 100 {
            return Err("The screenshot came back empty".into());
        }
        return Ok((data, "image/jpeg".into()));
    }
    let bytes = run(cfg, "export DISPLAY=\":$OB_DISPLAY\"; import -silent -window root -quality 75 jpg:-", &[("OB_DISPLAY", display.to_string())], 20).await?;
    if bytes.len() < 100 {
        return Err("The screenshot came back empty".into());
    }
    Ok((base64::engine::general_purpose::STANDARD.encode(bytes), "image/jpeg".into()))
}

fn num(args: &Value, k: &str) -> Result<i64, String> {
    args.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64))).ok_or(format!("{k} is required"))
}

fn xy(args: &Value, kx: &str, ky: &str) -> Result<(i64, i64), String> {
    let (x, y) = (num(args, kx)?, num(args, ky)?);
    if !(0..WIDTH as i64).contains(&x) || !(0..HEIGHT as i64).contains(&y) {
        return Err(format!("({x}, {y}) is off the screen; it is {WIDTH} x {HEIGHT}"));
    }
    Ok((x, y))
}

/// xdotool key names: letters/digits/punctuation, F1-F24, and names like Return, Tab, Escape,
/// BackSpace, Delete, Home, End, Page_Up, Page_Down, Up, Down, Left, Right, joined with + for combos.
fn valid_keys(keys: &str) -> bool {
    !keys.trim().is_empty()
        && keys.len() <= 200
        && keys.split_whitespace().all(|combo| combo.split('+').all(|k| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')))
}

/// Told to the Bot when its screen had to be started again, so it doesn't think its browser crashed.
const RESTARTED: &str = "Your screen was off (screens switch off after 30 minutes without use) and just started again. \
    The browser reopened its last tabs and your logins are kept.";

/// Run one computer_* tool for a bot. The screen is started on first use.
pub async fn computer_tool(state: &Shared, bot_id: &str, name: &str, args: &Value) -> Result<ToolOut, String> {
    let info = state.screens.ensure(state, bot_id).await?;
    let mut out = computer_action(state, bot_id, &info, name, args).await?;
    if info.started {
        out.text = format!("{RESTARTED} {}", out.text);
    }
    Ok(out)
}

async fn computer_action(state: &Shared, bot_id: &str, info: &Info, name: &str, args: &Value) -> Result<ToolOut, String> {
    let cfg = state.config.read().await.clone();
    let d = ("OB_DISPLAY", info.display.to_string());
    let act = |script: &'static str, extra: Vec<(&'static str, String)>| {
        let mut env = vec![d.clone()];
        env.extend(extra);
        let cfg = cfg.clone();
        async move { run(&cfg, script, &env, 30).await.map(|_| ()) }
    };
    let done = match name {
        "computer_screenshot" => {
            let shot = screenshot(&cfg, info.display, bot_id).await?;
            return Ok(ToolOut { text: shot.text(&format!("Your screen ({WIDTH} x {HEIGHT}).")), image: Some(shot.image) });
        }
        "computer_click" => {
            let (x, y) = xy(args, "x", "y")?;
            let btn_name = match args.get("button").and_then(Value::as_str).unwrap_or("left") {
                "right" => "right",
                "middle" => "middle",
                _ => "left",
            };
            let count = args.get("count").and_then(Value::as_i64).unwrap_or(1).clamp(1, 3);
            if is_cdp() {
                browser_run(&cfg, info.display, bot_id, json!({"mode": "click", "x": x, "y": y, "button": btn_name, "count": count})).await?;
            } else {
                let button = match btn_name {
                    "right" => "3",
                    "middle" => "2",
                    _ => "1",
                };
                act(
                    "export DISPLAY=\":$OB_DISPLAY\"; xdotool mousemove --sync \"$OB_X\" \"$OB_Y\" click --repeat \"$OB_N\" --delay 80 \"$OB_B\"",
                    vec![("OB_X", x.to_string()), ("OB_Y", y.to_string()), ("OB_N", count.to_string()), ("OB_B", button.to_string())],
                )
                .await?;
            }
            format!("Clicked at ({x}, {y}).")
        }
        "computer_move" => {
            let (x, y) = xy(args, "x", "y")?;
            if is_cdp() {
                browser_run(&cfg, info.display, bot_id, json!({"mode": "move", "x": x, "y": y})).await?;
            } else {
                act("export DISPLAY=\":$OB_DISPLAY\"; xdotool mousemove --sync \"$OB_X\" \"$OB_Y\"", vec![("OB_X", x.to_string()), ("OB_Y", y.to_string())]).await?;
            }
            format!("Moved the pointer to ({x}, {y}).")
        }
        "computer_drag" => {
            let (x1, y1) = xy(args, "from_x", "from_y")?;
            let (x2, y2) = xy(args, "to_x", "to_y")?;
            if is_cdp() {
                browser_run(&cfg, info.display, bot_id, json!({"mode": "drag", "x1": x1, "y1": y1, "x2": x2, "y2": y2})).await?;
            } else {
                act(
                    "export DISPLAY=\":$OB_DISPLAY\"; xdotool mousemove --sync \"$OB_X\" \"$OB_Y\" mousedown 1 sleep 0.1 mousemove --sync \"$OB_X2\" \"$OB_Y2\" sleep 0.1 mouseup 1",
                    vec![("OB_X", x1.to_string()), ("OB_Y", y1.to_string()), ("OB_X2", x2.to_string()), ("OB_Y2", y2.to_string())],
                )
                .await?;
            }
            format!("Dragged from ({x1}, {y1}) to ({x2}, {y2}).")
        }
        "computer_scroll" => {
            let (x, y) = xy(args, "x", "y")?;
            let dir = args.get("direction").and_then(Value::as_str).unwrap_or("down");
            let button = match dir {
                "up" => "4",
                "down" => "5",
                "left" => "6",
                "right" => "7",
                _ => return Err("direction must be up, down, left or right".into()),
            };
            let amount = args.get("amount").and_then(Value::as_i64).unwrap_or(5).clamp(1, 30);
            if is_cdp() {
                browser_run(&cfg, info.display, bot_id, json!({"mode": "scroll", "x": x, "y": y, "direction": dir, "amount": amount})).await?;
            } else {
                act(
                    "export DISPLAY=\":$OB_DISPLAY\"; xdotool mousemove --sync \"$OB_X\" \"$OB_Y\" click --repeat \"$OB_N\" --delay 30 \"$OB_B\"",
                    vec![("OB_X", x.to_string()), ("OB_Y", y.to_string()), ("OB_N", amount.to_string()), ("OB_B", button.to_string())],
                )
                .await?;
            }
            format!("Scrolled {dir} {amount} steps at ({x}, {y}).")
        }
        "computer_type" => {
            let text = args.get("text").and_then(Value::as_str).unwrap_or("");
            if text.is_empty() {
                return Err("text is required".into());
            }
            if text.chars().count() > 5000 {
                return Err("That's too much text to type at once (5000 characters max)".into());
            }
            if is_cdp() {
                browser_run(&cfg, info.display, bot_id, json!({"mode": "type", "text": text})).await?;
            } else {
                act("export DISPLAY=\":$OB_DISPLAY\"; xdotool type --delay 12 -- \"$OB_TEXT\"", vec![("OB_TEXT", text.to_string())]).await?;
            }
            format!("Typed {} characters.", text.chars().count())
        }
        "computer_key" => {
            // "key" too: a Bot that hasn't loaded this tool's details yet often guesses that name.
            let keys = args.get("keys").or_else(|| args.get("key")).and_then(Value::as_str).unwrap_or("").trim().to_string();
            if !valid_keys(&keys) {
                return Err("keys must be xdotool key names like Return, ctrl+a, ctrl+shift+t, Page_Down (several separated by spaces)".into());
            }
            if is_cdp() {
                browser_run(&cfg, info.display, bot_id, json!({"mode": "key", "keys": keys})).await?;
            } else {
                act("export DISPLAY=\":$OB_DISPLAY\"; xdotool key --delay 60 -- $OB_KEYS", vec![("OB_KEYS", keys.clone())]).await?;
            }
            format!("Pressed {keys}.")
        }
        "computer_open" => {
            let url = args.get("url").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if !(url.starts_with("https://") || url.starts_with("http://") || url == "about:blank") || url.len() > 4000 {
                return Err("url must start with https:// or http://".into());
            }
            let new_tab = args.get("new_tab").and_then(Value::as_bool).unwrap_or(false);
            // Normally the page opens in the tab in front, so tabs don't pile up.
            let same_tab = !new_tab && browser_run(&cfg, info.display, bot_id, json!({"mode": "navigate", "url": url})).await.is_ok();
            if !same_tab {
                if is_cdp() {
                    browser_run(&cfg, info.display, bot_id, json!({"mode": "open_tab", "url": url})).await?;
                } else {
                    let script = format!("export DISPLAY=\":$OB_DISPLAY\"; {FIND_BROWSER}ob_browser \"$OB_URL\" && sleep 2");
                    run(&cfg, &script, &[d.clone(), ("OB_BOT", bot_id.to_string()), ("OB_URL", url.clone())], 30).await?;
                }
                let _ = browser_run(&cfg, info.display, bot_id, json!({"mode": "trim", "keep": MAX_TABS})).await;
            }
            if same_tab {
                format!("Opened {url} in the tab in front.")
            } else {
                format!("Opened {url} in a new tab (at most {MAX_TABS} tabs are kept; the oldest close by themselves).")
            }
        }
        "computer_tabs" => {
            let action = args.get("action").and_then(Value::as_str).unwrap_or("list");
            let id = args.get("id").and_then(Value::as_str).unwrap_or("").trim();
            let req = match action {
                "list" => json!({"mode": "tabs"}),
                "switch" | "close" if !id.is_empty() => json!({"mode": action, "id": id}),
                "switch" | "close" => return Err(format!("Give the id of the tab to {action} (from action list).")),
                "close_others" => json!({"mode": "close_others"}),
                _ => return Err("action must be list, switch, close or close_others".into()),
            };
            let v = browser_run(&cfg, info.display, bot_id, req).await?;
            let tabs: Vec<String> = v["tabs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| {
                    let mark = if t["front"] == json!(true) { " (in front)" } else { "" };
                    let title = crate::util::truncate_chars(t["title"].as_str().unwrap_or(""), 80);
                    let url = crate::util::truncate_chars(t["url"].as_str().unwrap_or(""), 160);
                    format!("- [{}] {title} — {url}{mark}", t["id"].as_str().unwrap_or(""))
                })
                .collect();
            format!("Tabs, most recently used first:\n{}\n", tabs.join("\n"))
        }
        "computer_images" => {
            let v = browser_run(&cfg, info.display, bot_id, json!({"mode": "images", "sites": cfg.protected_sites})).await?;
            if v["protected"] == json!(true) {
                return Ok(ToolOut { text: format!("{} is one of the user's protected sites: its pictures are hidden from Bots.", v["url"].as_str().unwrap_or("This page")), image: None });
            }
            state.screens.touch(bot_id, 0).await;
            let lines: Vec<String> = v["images"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|i| {
                    let alt = i["alt"].as_str().filter(|a| !a.is_empty()).unwrap_or("(no description)");
                    let size = match (i["w"].as_i64(), i["h"].as_i64()) {
                        (Some(w), Some(h)) if w > 0 => format!(" ({w} x {h})"),
                        _ => String::new(),
                    };
                    let link = i["link"].as_str().filter(|l| !l.is_empty()).map(|l| format!("\n  links to {l}")).unwrap_or_default();
                    format!("- {alt}{size}\n  {}{link}", i["src"].as_str().unwrap_or(""))
                })
                .collect();
            let url = v["url"].as_str().unwrap_or("");
            let text = if lines.is_empty() {
                format!("No pictures on {url} (scroll to load more, or show a screenshot instead).")
            } else {
                format!("Pictures on {url}, top to bottom. Show one with ![description](address).\n{}", lines.join("\n"))
            };
            return Ok(ToolOut { text, image: None });
        }
        "computer_wait" => {
            let secs = args.get("seconds").and_then(Value::as_f64).unwrap_or(2.0).clamp(0.5, 30.0);
            tokio::time::sleep(Duration::from_millis((secs * 1000.0) as u64)).await;
            format!("Waited {secs} seconds.")
        }
        other => return Err(format!("Unknown screen tool {other}")),
    };
    state.screens.touch(bot_id, 0).await;
    // After every action, show the bot what its screen looks like now.
    tokio::time::sleep(Duration::from_millis(500)).await;
    match screenshot(&cfg, info.display, bot_id).await {
        Ok(shot) => Ok(ToolOut { text: shot.text(&format!("{done} This is your screen now.")), image: Some(shot.image) }),
        Err(e) => Ok(ToolOut { text: format!("{done} {e}"), image: None }),
    }
}

/// MCP definitions for the screen tools.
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

/// Forward a WebSocket (from the app's viewer) to the screen's VNC server.
pub async fn proxy(state: Shared, bot_id: String, mut socket: axum::extract::ws::WebSocket, port: u16) {
    use axum::extract::ws::Message as WsMessage;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let Ok(tcp) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await else {
        let _ = socket.send(WsMessage::Close(None)).await;
        return;
    };
    let _ = tcp.set_nodelay(true);
    state.screens.viewer_joined(&bot_id).await;
    let (mut rd, mut wr) = tcp.into_split();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        tokio::select! {
            n = rd.read(&mut buf) => match n {
                Ok(0) | Err(_) => break,
                Ok(n) => if socket.send(WsMessage::Binary(buf[..n].to_vec().into())).await.is_err() { break; },
            },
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

/// Live viewer bridge for macOS CDP screens: pipes JSON frames & tab metadata from `browser.js`
/// (mode: "stream") to the WebSocket and forwards mouse/keyboard/navigation messages back.
pub async fn proxy_cdp(state: Shared, bot_id: String, mut socket: axum::extract::ws::WebSocket) {
    use axum::extract::ws::Message as WsMessage;
    let Some(node) = find_node() else {
        let _ = socket.send(WsMessage::Close(None)).await;
        return;
    };
    let mut cmd = Command::new(node);
    cmd.args(["-e", BROWSER_JS])
        .env("OB_BOT", &bot_id)
        .env("OB_REQ", r#"{"mode":"stream"}"#)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let Ok(mut child) = cmd.spawn() else {
        let _ = socket.send(WsMessage::Close(None)).await;
        return;
    };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill().await;
        let _ = socket.send(WsMessage::Close(None)).await;
        return;
    };
    let mut lines = BufReader::new(stdout).lines();
    state.screens.viewer_joined(&bot_id).await;
    loop {
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(l)) => {
                    if socket.send(WsMessage::Text(l.into())).await.is_err() {
                        break;
                    }
                }
                _ => break,
            },
            msg = socket.recv() => match msg {
                Some(Ok(WsMessage::Text(t))) => {
                    if stdin.write_all(t.as_bytes()).await.is_err() || stdin.write_all(b"\n").await.is_err() {
                        break;
                    }
                    let _ = stdin.flush().await;
                    state.screens.touch(&bot_id, 0).await;
                }
                Some(Ok(WsMessage::Ping(_))) | Some(Ok(WsMessage::Pong(_))) => {}
                _ => break,
            },
        }
    }
    let _ = child.kill().await;
    state.screens.viewer_left(&bot_id).await;
}

#[cfg(test)]
mod tests {
    use super::BROWSER_JS;
    use serde_json::{json, Value};

    /// Runs browser.js's page helpers in Node (needs `node` on PATH) and returns what `check` prints.
    fn node(check: &str) -> Value {
        let out = std::process::Command::new("node").arg("-e").arg(format!("{BROWSER_JS}\n{check}")).output().expect("this test needs Node.js on PATH");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).expect("JSON from node")
    }

    #[test]
    fn protected_sites_hide_code_but_not_chat() {
        let code = [
            "def add(a, b):\n    return a + b",
            "const rows = await fetch(url);",
            "SELECT name FROM users WHERE id = 5",
            "git push origin main",
            "sudo systemctl restart nginx",
            "Traceback (most recent call last):\n  File \"app.py\", line 3, in <module>",
            "    at Object.<anonymous> (/srv/app/index.js:10:5)",
            "{\"key\": \"value\", \"n\": 2}",
            "print(\"hello\")",
            "x = 5",
            "public static void main(String[] args) {",
            "import pandas as pd",
            "user.save()",
            "TypeError: cannot read properties of undefined",
            "Here's what I ran:\nfor (let i = 0; i < n; i++) total += i",
        ];
        let chat = [
            "can you check the ticket from yesterday?",
            "meeting at 3?",
            "https://example.com/page?id=5&x=2",
            "Thanks! See you Monday.",
            "for example: we could move it to Friday",
            "let me know if that works",
            "import the file into the sheet when you get a chance",
            "class starts at 3 pm",
            "Hey (quick question) can we talk?",
            "return the laptop by Friday",
            "UPDATE: the meeting moved to 4",
        ];
        let v = node(&format!(
            "console.log(JSON.stringify({{code: {}.map(looksLikeCode), chat: {}.map(looksLikeCode)}}))",
            json!(code),
            json!(chat)
        ));
        for (i, s) in code.iter().enumerate() {
            assert_eq!(v["code"][i], json!(true), "should be hidden: {s}");
        }
        for (i, s) in chat.iter().enumerate() {
            assert_eq!(v["chat"][i], json!(false), "should be shown: {s}");
        }
    }

    #[test]
    fn a_big_answer_arrives_whole() {
        // A screenshot is often a few hundred KB; on macOS only the first 64 KB used to arrive.
        let v = node("done({ data: 'x'.repeat(300000) })");
        assert_eq!(v["data"].as_str().map(str::len), Some(300000));
    }

    #[test]
    fn the_browser_sends_the_next_frame_only_when_the_viewer_took_this_one() {
        let v = node(
            r#"const { Writable } = require('stream');
const slow = new Writable({ highWaterMark: 16, write(chunk, enc, done) { setTimeout(done, 20); } });
let acks = 0;
passFrame(slow, 'x'.repeat(100), () => acks++);
const before = acks;
slow.on('drain', () => setImmediate(() => console.log(JSON.stringify({ before, after: acks }))));"#,
        );
        assert_eq!(v, json!({"before": 0, "after": 1}));
    }

    /// The live view ends when the Bot's browser goes away (turned off or crashed), so the app says
    /// so instead of showing the last picture as live.
    #[test]
    fn the_live_view_ends_when_the_browser_is_gone() {
        use std::io::{Read, Write};
        use std::time::{Duration, Instant};
        let home = std::env::temp_dir().join(format!("obot-stream-{}", std::process::id()));
        let profile = home.join(".obot/screens/b1/profile");
        std::fs::create_dir_all(&profile).unwrap();
        // A stand-in for the browser's debugging port: it answers a few requests (no tabs), then is gone.
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std::fs::write(profile.join("DevToolsActivePort"), format!("{}\n/devtools/browser/x\n", server.local_addr().unwrap().port())).unwrap();
        server.set_nonblocking(true).unwrap();
        let browser = std::thread::spawn(move || {
            let (until, mut served) = (Instant::now() + Duration::from_secs(5), 0);
            while served < 3 && Instant::now() < until {
                match server.accept() {
                    Ok((mut s, _)) => {
                        let _ = s.set_nonblocking(false);
                        let _ = s.read(&mut [0u8; 4096]);
                        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]");
                        served += 1;
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        });
        let mut child = std::process::Command::new("node")
            .arg("-e")
            .arg(BROWSER_JS)
            .env("HOME", &home)
            .env("OB_BOT", "b1")
            .env("OB_REQ", r#"{"mode":"stream"}"#)
            .stdin(std::process::Stdio::piped()) // the viewer stays connected
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("this test needs Node.js on PATH");
        browser.join().unwrap();
        let start = Instant::now();
        let ended = loop {
            if child.try_wait().unwrap().is_some() {
                break true;
            }
            if start.elapsed() > Duration::from_secs(20) {
                let _ = child.kill();
                break false;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let _ = std::fs::remove_dir_all(&home);
        assert!(ended, "the live view kept running after its browser was gone");
    }

    /// A Bot screen on a Mac: the page stays 1280x800 after a helper's connection closes (the live
    /// view used to get a squashed 1280x713 page and clicks ~90 px off), a page that asks for
    /// Touch ID doesn't freeze clicks (Duo's "Use Touch ID" did), and a dropdown's list opens in the
    /// page so a click can pick an option (Ecotime's didn't), and the browser doesn't call itself
    /// headless or automated (Google sign-in refused it). Needs Chrome; skipped without it.
    #[test]
    fn a_bot_screen_page_is_1280x800_and_has_no_passkey_prompt() {
        use std::io::{Read, Write};
        let Some(chrome) = super::find_mac_browser() else { return };
        let home = std::env::temp_dir().join(format!("obot-fit-{}", std::process::id()));
        let profile = home.join(".obot/screens/t1/profile");
        std::fs::create_dir_all(&profile).unwrap();
        // The page: a button that counts clicks, and a Touch ID request like Duo's, made only when the
        // browser says it can.
        let page = r#"<!doctype html><button style="position:absolute;left:100px;top:100px;width:200px;height:50px" onclick="window.n=(window.n||0)+1">x</button>
<select id="s" style="position:absolute;left:100px;top:300px;width:150px"><option>0</option><option>1</option><option>2</option><option>3</option></select><script>
if (window.PublicKeyCredential) navigator.credentials.get({publicKey: {challenge: new Uint8Array(32), userVerification: 'required',
  allowCredentials: [{type: 'public-key', id: new Uint8Array(16), transports: ['internal']}], timeout: 60000}});
</script>"#;
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://localhost:{}/", server.local_addr().unwrap().port());
        std::thread::spawn(move || {
            for mut s in server.incoming().flatten() {
                let _ = s.read(&mut [0u8; 4096]);
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
            }
        });
        let mut browser = std::process::Command::new(&chrome).args(super::mac_browser_args(&profile, &chrome)).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
        let helper = |req: Value| {
            let out = std::process::Command::new("node").arg("-e").arg(BROWSER_JS).env("HOME", &home).env("OB_BOT", "t1").env("OB_REQ", req.to_string()).output().unwrap();
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        for _ in 0..50 {
            if profile.join("DevToolsActivePort").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        helper(json!({"mode": "navigate", "url": url}));
        helper(json!({"mode": "click", "x": 150, "y": 125}));
        // Read over a new connection, after the helper's closed.
        let page_says = |js: &str| {
            node(&format!(
                r#"(async () => {{
  const port = require('fs').readFileSync({:?}, 'utf8').split('\n')[0].trim();
  const p = (await (await fetch(`http://127.0.0.1:${{port}}/json/list`)).json()).find((p) => p.type === 'page');
  const c = await connect(p.webSocketDebuggerUrl);
  console.log(await evaluate(c, {js:?}));
  process.exit(0);
}})()"#,
                profile.join("DevToolsActivePort").display().to_string()
            ))
        };
        // Open the dropdown, then click option 2 where the list shows it.
        helper(json!({"mode": "click", "x": 175, "y": 310}));
        let at = page_says("(() => { const r = document.querySelectorAll('option')[2].getBoundingClientRect(); return JSON.stringify([Math.round(r.x + r.width / 2), Math.round(r.y + r.height / 2)]); })()");
        helper(json!({"mode": "click", "x": at[0], "y": at[1]}));
        let v = page_says("JSON.stringify({size: innerWidth + 'x' + innerHeight, passkeys: typeof PublicKeyCredential, clicks: window.n || 0, picked: document.getElementById('s').value, headless: /Headless/.test(navigator.userAgent), robot: navigator.webdriver})");
        let _ = browser.kill();
        let _ = browser.wait();
        let _ = std::fs::remove_dir_all(&home);
        assert_eq!(v, json!({"size": "1280x800", "passkeys": "undefined", "clicks": 1, "picked": "2", "headless": false, "robot": false}));
    }

    /// A Bot screen on a Mac: a site's "OK / Cancel" pop-up asked from a small toolbar frame (like
    /// Ecotime's Complete button) shows on the page instead of freezing it, and its OK sends OK.
    /// Needs Chrome; skipped without it.
    #[test]
    fn a_bot_screen_pop_up_shows_on_the_page_and_its_ok_answers() {
        use std::io::{Read, Write};
        let Some(chrome) = super::find_mac_browser() else { return };
        let home = std::env::temp_dir().join(format!("obot-dialog-{}", std::process::id()));
        let profile = home.join(".obot/screens/t1/profile");
        std::fs::create_dir_all(&profile).unwrap();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://localhost:{}/", server.local_addr().unwrap().port());
        std::thread::spawn(move || {
            for mut s in server.incoming().flatten() {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let path = String::from_utf8_lossy(&buf[..n]).split_whitespace().nth(1).unwrap_or("/").to_string();
                let page = match path.as_str() {
                    "/bar" => r#"<a href="javascript:void(top.document.title='answer:'+confirm('I certify I have worked'))" style="position:absolute;left:10px;top:5px;width:100px;height:30px;display:block">Complete</a>"#,
                    "/body" => "<p>timesheet</p>",
                    _ => r#"<html><head><title>start</title></head><frameset rows="40,*"><frame src="/bar"><frame src="/body"></frameset></html>"#,
                };
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
            }
        });
        let mut browser = std::process::Command::new(&chrome).args(super::mac_browser_args(&profile, &chrome)).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
        let helper = |req: Value| {
            let out = std::process::Command::new("node").arg("-e").arg(BROWSER_JS).env("HOME", &home).env("OB_BOT", "t1").env("OB_REQ", req.to_string()).output().unwrap();
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        for _ in 0..50 {
            if profile.join("DevToolsActivePort").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        helper(json!({"mode": "navigate", "url": url}));
        let page_says = |js: &str| {
            node(&format!(
                r#"(async () => {{
  const port = require('fs').readFileSync({:?}, 'utf8').split('\n')[0].trim();
  const p = (await (await fetch(`http://127.0.0.1:${{port}}/json/list`)).json()).find((p) => p.type === 'page');
  const c = await connect(p.webSocketDebuggerUrl);
  console.log(JSON.stringify(await evaluate(c, {js:?}).catch((e) => String(e))));
  process.exit(0);
}})()"#,
                profile.join("DevToolsActivePort").display().to_string()
            ))
        };
        // Click Complete in the toolbar frame: the page answers Cancel at once and draws the pop-up
        // in the big frame, where a screenshot and a click still work.
        helper(json!({"mode": "click", "x": 60, "y": 20}));
        let shot: Value = serde_json::from_str(&helper(json!({"mode": "screenshot"}))).unwrap_or_default();
        let asked = page_says("(() => { const d = frames[1].document; const b = d.getElementById('__obot_dialog'); const ok = b && [...b.querySelectorAll('button')].find((e) => e.textContent === 'OK'); const r = ok && ok.getBoundingClientRect(); return JSON.stringify({title: document.title, text: b ? b.textContent : '', ok: r ? [Math.round(r.x + r.width / 2), Math.round(40 + r.y + r.height / 2)] : null}); })()");
        let asked: Value = serde_json::from_str(asked.as_str().unwrap_or("{}")).unwrap_or_default();
        let ok = asked["ok"].clone();
        helper(json!({"mode": "click", "x": ok[0], "y": ok[1]}));
        std::thread::sleep(std::time::Duration::from_millis(500));
        let after = page_says("JSON.stringify({title: document.title, open: !!frames[1].document.getElementById('__obot_dialog')})");
        let _ = browser.kill();
        let _ = browser.wait();
        let _ = std::fs::remove_dir_all(&home);
        assert!(shot["data"].is_string(), "the screenshot failed: {shot}");
        assert_eq!(asked["title"], "answer:false");
        assert!(asked["text"].as_str().unwrap_or("").contains("I certify I have worked"), "no pop-up on the page: {asked}");
        assert_eq!(after.as_str(), Some(r#"{"title":"answer:true","open":false}"#));
    }

    #[test]
    fn a_protected_page_on_screen_comes_with_a_note() {
        let img = (String::new(), String::new());
        let on = super::Shot { image: img.clone(), protected: true };
        let off = super::Shot { image: img, protected: false };
        assert!(on.text("Your screen.").starts_with("Your screen. ") && on.text("x").contains("Protected sites"));
        assert_eq!(off.text("Your screen."), "Your screen.");
    }

    #[test]
    fn protected_sites_match_their_subdomains_only() {
        let v = node(
            r#"const s = ['microsoft.com', 'slack.com'];
console.log(JSON.stringify(['https://teams.microsoft.com/v2/', 'http://microsoft.com', 'https://app.slack.com/client',
  'https://notmicrosoft.com/', 'https://microsoft.com.evil.io/', 'about:blank'].map((u) => protectedHost(u, s))))"#,
        );
        assert_eq!(v, json!([true, true, true, false, false, false]));
    }

    #[test]
    fn macos_supports_cdp_screens() {
        assert!(super::platform_ok().is_ok());
        assert_eq!(super::is_cdp(), cfg!(target_os = "macos"));
    }

    #[test]
    fn cdp_key_and_scroll_helpers_translate_xdotool_inputs() {
        let v = node(
            r#"console.log(JSON.stringify({
  ret: parseKeySpec('Return', 'darwin'),
  newTab: parseKeySpec('ctrl+t', 'darwin'),
  address: parseKeySpec('ctrl+l', 'darwin'),
  selectAll: parseKeySpec('ctrl+a', 'darwin'),
  pageDown: parseKeySpec('Page_Down', 'darwin'),
  down: scrollDelta('down', 4),
  up: scrollDelta('up', 2),
}))"#,
        );
        assert_eq!(v["ret"]["key"], "Enter");
        assert_eq!(v["ret"]["windowsVirtualKeyCode"], 13);
        assert_eq!(v["newTab"]["browserAction"], "new_tab");
        // No address bar: refused, so a URL typed next can't land in the page and Return submit it.
        assert_eq!(v["address"]["browserAction"], "address");
        assert_eq!(v["selectAll"]["commands"][0], "selectAll");
        assert_eq!(v["selectAll"]["modifiers"], 4);
        assert_eq!(v["pageDown"]["key"], "PageDown");
        assert_eq!(v["down"], json!({"deltaX": 0, "deltaY": 400}));
        assert_eq!(v["up"], json!({"deltaX": 0, "deltaY": -200}));
    }
}
