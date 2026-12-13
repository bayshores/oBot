//! oBot desktop app.
//!
//! Starts the oBot server inside the app (only reachable from this computer), then opens a
//! window showing its UI. In Settings > Computer the UI can switch to a remote computer
//! (e.g. a Windows PC running `obot-server` 24/7).

// No extra console window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::webview::NewWindowResponse;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

/// Show an OS notification (called by the UI when a bot finishes or needs you). On a Mac, clicking it
/// opens that Bot.
#[tauri::command]
#[cfg_attr(target_os = "macos", allow(unused_variables))]
fn notify(app: tauri::AppHandle, title: String, body: String, bot_id: Option<String>) {
    #[cfg(target_os = "macos")]
    mac_notify::show(&title, &body, bot_id.as_deref().unwrap_or(""));
    #[cfg(not(target_os = "macos"))]
    {
        use tauri_plugin_notification::NotificationExt;
        let _ = app.notification().builder().title(title).body(body).show();
    }
}

/// Notifications on a Mac, through Apple's UserNotifications framework. Each Bot's notifications are
/// grouped together, and clicking one opens that Bot.
#[cfg(target_os = "macos")]
mod mac_notify {
    use std::sync::OnceLock;

    use block2::{DynBlock, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{define_class, msg_send, AllocAnyThread};
    use objc2_foundation::{NSError, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotification, UNNotificationPresentationOptions, UNNotificationRequest,
        UNNotificationResponse, UNNotificationSound, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
    };

    static APP: OnceLock<tauri::AppHandle> = OnceLock::new();

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "OBotNotificationDelegate"]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl UNUserNotificationCenterDelegate for Delegate {
            // Also while oBot is in front: the page already stays quiet about the Bot you're looking at.
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(&self, _center: &UNUserNotificationCenter, _n: &UNNotification, done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>) {
                done.call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List | UNNotificationPresentationOptions::Sound,));
            }

            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive(&self, _center: &UNUserNotificationCenter, response: &UNNotificationResponse, done: &DynBlock<dyn Fn()>) {
                let bot = response.notification().request().content().threadIdentifier().to_string();
                if let Some(app) = APP.get() {
                    super::open_bot(app, &bot);
                }
                done.call(());
            }
        }
    );

    /// True only when running inside a packaged macOS `.app` bundle (`oBot.app/Contents/MacOS/...`).
    /// Apple's `UNUserNotificationCenter` throws an uncaught `NSInternalInconsistencyException` when
    /// called from an unbundled dev binary (`cargo run -p obot`).
    pub fn in_app_bundle() -> bool {
        std::env::current_exe().ok().is_some_and(|p| super::is_app_bundle(&p))
    }

    /// Take the clicks, and ask once to show notifications (macOS asks the user only the first time).
    pub fn init(app: &tauri::AppHandle) {
        if !in_app_bundle() {
            return;
        }
        let _ = APP.set(app.clone());
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(), init] };
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        // The center holds it weakly: it lives as long as the app.
        std::mem::forget(delegate);
        let answered = RcBlock::new(|_allowed: Bool, _err: *mut NSError| {});
        center.requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound | UNAuthorizationOptions::Badge, &answered);
    }

    pub fn show(title: &str, body: &str, bot_id: &str) {
        if !in_app_bundle() {
            return;
        }
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        content.setThreadIdentifier(&NSString::from_str(bot_id));
        content.setSound(Some(&UNNotificationSound::defaultSound()));
        let id = format!("{bot_id}-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&NSString::from_str(&id), &content, None);
        UNUserNotificationCenter::currentNotificationCenter().addNotificationRequest_withCompletionHandler(&request, None);
    }
}

/// True when `exe` lives at `<Name>.app/Contents/MacOS/<bin>`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn is_app_bundle(exe: &Path) -> bool {
    let macos = exe.parent();
    let contents = macos.and_then(Path::parent);
    let app = contents.and_then(Path::parent);
    macos.and_then(Path::file_name) == Some(std::ffi::OsStr::new("MacOS"))
        && contents.and_then(Path::file_name) == Some(std::ffi::OsStr::new("Contents"))
        && app.and_then(Path::extension) == Some(std::ffi::OsStr::new("app"))
}

/// Bring the oBot window forward (it may be hidden or minimized).
fn show_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    let w = app.get_webview_window("main")?;
    let _ = w.unminimize();
    let _ = w.show();
    let _ = w.set_focus();
    Some(w)
}

/// A notification was clicked: show the window on that Bot.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn open_bot(app: &tauri::AppHandle, bot_id: &str) {
    let Some(w) = show_window(app) else { return };
    if !bot_id.is_empty() && bot_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        let _ = w.eval(format!("window.obotOpenBot && window.obotOpenBot('{bot_id}')"));
    }
}

/// A page sent with the "Send to oBot" bookmark (obot://share#<page>) that the window hasn't
/// taken yet. The page asks for it when it starts and when it's told one arrived.
static SHARED: Mutex<Option<String>> = Mutex::new(None);

#[tauri::command]
fn take_share() -> Option<String> {
    SHARED.lock().ok()?.take()
}

/// The page part of an obot://share#<page> link (see shareBookmarklet in app.js).
fn share_of(url: &url::Url) -> Option<String> {
    let page = url.fragment()?;
    let ok = url.scheme() == "obot"
        && url.host_str() == Some("share")
        && page.len() > 1
        && page.starts_with(['z', 'p'])
        && page.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    ok.then(|| page.to_string())
}

/// Number on the Dock / taskbar icon = unread messages across all bots.
#[tauri::command]
fn set_badge(app: tauri::AppHandle, count: i64) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_badge_count(if count > 0 { Some(count) } else { None });
    }
}

/// Is the oBot window focused? (No notification when you're already looking.)
#[tauri::command]
fn is_focused(app: tauri::AppHandle) -> bool {
    app.get_webview_window("main").and_then(|w| w.is_focused().ok()).unwrap_or(false)
}

/// Open an http(s) link in the default web browser.
#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("Only web links can be opened".into());
    }
    os_open(&url, false).map_err(|e| e.to_string())
}

/// Hand a link or file to the system: open it with its default app, or (`reveal`) show the file in
/// Finder / Explorer.
fn os_open(target: &str, reveal: bool) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        if reveal {
            c.arg("-R");
        }
        c.arg(target);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = std::process::Command::new(if reveal { "explorer" } else { "rundll32" });
        if reveal {
            c.arg(format!("/select,{target}"));
        } else {
            c.args(["url.dll,FileProtocolHandler", target]);
        }
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        let dir = if reveal { Path::new(target).parent().map(|d| d.to_string_lossy().into_owned()) } else { None };
        c.arg(dir.unwrap_or_else(|| target.to_string()));
        c
    };
    cmd.spawn().map(|_| ())
}

/// Files a Bot sent are opened right after saving only if they're documents, pictures or media.
/// Anything else (scripts, apps, installers) is shown in Finder instead, so one click never runs a
/// program.
fn safe_to_open(path: &Path) -> bool {
    const KINDS: &[&str] = &[
        "pdf", "txt", "md", "csv", "tsv", "json", "rtf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "pages",
        "numbers", "key", "odt", "ods", "odp", "ipynb", "png", "jpg", "jpeg", "gif", "webp", "heic", "bmp",
        "tiff", "mp3", "m4a", "wav", "mp4", "mov", "m4v",
    ];
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    KINDS.contains(&ext.as_str())
}

/// A free path in `dir` for `name`: "notes.txt", then "notes (1).txt", "notes (2).txt"...
fn free_path(dir: &Path, name: &str) -> PathBuf {
    let base = Path::new(name).file_name().map(|n| n.to_string_lossy().into_owned());
    let base = base.filter(|n| !n.trim().is_empty() && !n.starts_with('.')).unwrap_or_else(|| "file".into());
    let (stem, ext) = match base.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (base.clone(), String::new()),
    };
    let mut path = dir.join(&base);
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    path
}

/// Ensure a download URL points strictly to this app's local server or its configured paired
/// remote oBot server, under `/api/bots/.../files/...` with no path traversal.
fn validate_save_url(raw: &str, local_port: u16, remote_url: Option<&str>) -> Result<url::Url, String> {
    let parsed = url::Url::parse(raw.trim()).map_err(|_| "Only files from oBot can be saved".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Only files from oBot can be saved".into());
    }
    let path = parsed.path();
    let lower_path = path.to_ascii_lowercase();
    if !path.starts_with("/api/bots/")
        || !path.contains("/files/")
        || path.contains('\\')
        || lower_path.contains("%2e%2e")
        || lower_path.contains("%5c")
        || parsed.path_segments().is_some_and(|mut segs| segs.any(|s| s == ".."))
    {
        return Err("Only files from oBot can be saved".into());
    }

    let matches_local = local_port > 0
        && parsed.scheme() == "http"
        && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost"))
        && parsed.port_or_known_default() == Some(local_port);

    let matches_remote = remote_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|u| url::Url::parse(u).ok())
        .is_some_and(|base| {
            matches!(base.scheme(), "http" | "https")
                && parsed.scheme() == base.scheme()
                && parsed.host_str() == base.host_str()
                && parsed.port_or_known_default() == base.port_or_known_default()
        });

    if !(matches_local || matches_remote) {
        return Err("Only files from your connected oBot computer can be saved".into());
    }
    Ok(parsed)
}

/// Save a file a Bot sent into Downloads, then open it (`open`) or show it in Finder. The app
/// downloads it itself: the window can't show a file in a new window or reliably save one from the
/// remote computer. Returns the saved file's name and whether it was opened.
#[tauri::command]
async fn save_file(url: String, name: String, open: bool) -> Result<(String, bool), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (port, remote_url) = (mac_host::port(), mac_host::remote_server_url());
        let validated = validate_save_url(&url, port, remote_url.as_deref())?;
        let dir = dirs::download_dir().ok_or("Couldn't find the Downloads folder")?;
        let resp = obot_core::util::http_agent_with_timeout(
            std::time::Duration::from_secs(10),
            std::time::Duration::from_secs(300),
        )
        .get(validated.as_str())
        .call()
        .map_err(|e| e.to_string())?;
        let path = free_path(&dir, &name);
        let part = path.with_file_name(format!(".{}.part", path.file_name().unwrap_or_default().to_string_lossy()));
        let saved = std::fs::File::create(&part)
            .and_then(|mut f| std::io::copy(&mut resp.into_reader(), &mut f))
            .and_then(|_| std::fs::rename(&part, &path));
        if let Err(e) = saved {
            let _ = std::fs::remove_file(&part);
            return Err(e.to_string());
        }
        let file = path.to_string_lossy().into_owned();
        let opened = open && safe_to_open(&path) && os_open(&file, false).is_ok();
        if !opened {
            let _ = os_open(&file, true);
        }
        Ok((path.file_name().unwrap_or_default().to_string_lossy().into_owned(), opened))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// oBot's updater: the newest GitHub release's `latest.json`, checked with oBot's release key.
fn updater(app: &tauri::AppHandle) -> Result<tauri_plugin_updater::Updater, String> {
    use tauri_plugin_updater::UpdaterExt;
    if obot_core::update::PUBLIC_KEY.is_empty() {
        return Err("This build of oBot can't check for updates.".into());
    }
    let feed = format!("https://github.com/{}/releases/latest/download/latest.json", obot_core::update::REPO);
    app.updater_builder()
        .pubkey(obot_core::update::PUBLIC_KEY)
        .endpoints(vec![feed.parse().map_err(|e: url::ParseError| e.to_string())?])
        .and_then(|b| b.build())
        .map_err(|e| e.to_string())
}

/// Settings › Updates: is there a newer version of this app?
#[tauri::command]
async fn app_update_check(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    let current = app.package_info().version.to_string();
    // A failed check still reports this app's version, so Settings › Updates can show it.
    let found = match updater(&app)?.check().await {
        Ok(f) => f,
        Err(e) => return Ok(serde_json::json!({"current": current, "error": format!("Couldn't check for updates: {e}")})),
    };
    Ok(match found {
        Some(u) => serde_json::json!({"current": current, "latest": u.version, "available": true, "notes": u.body.unwrap_or_default()}),
        None => serde_json::json!({"current": current, "available": false}),
    })
}

/// Download the newer version (its signature is checked), put it in place of this app and restart.
#[tauri::command]
async fn app_update_install(app: tauri::AppHandle) -> Result<(), String> {
    let update = updater(&app)?
        .check()
        .await
        .map_err(|e| format!("Couldn't check for updates: {e}"))?
        .ok_or("This app is already the newest version.")?;
    update.download_and_install(|_, _| {}, || {}).await.map_err(|e| format!("Couldn't install the update: {e}"))?;
    app.restart();
}

/// Mac always-on controls: LaunchAgent ("Start oBot when I log in") and `/usr/bin/caffeinate -s`
/// ("Keep this Mac awake while plugged in"). Owner-only (Tauri commands, unreachable over Tailscale).
mod mac_host {
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::{Mutex, OnceLock};

    pub const LABEL: &str = "app.obot.desktop";
    pub const DEFAULT_PORT: u16 = 7777;

    static CAFFEINE: Mutex<Option<Child>> = Mutex::new(None);
    static LOCAL_SERVER: OnceLock<(u16, String)> = OnceLock::new();

    pub fn init(port: u16, token: String) {
        let _ = LOCAL_SERVER.set((port, token));
        let awake = fetch_settings()
            .and_then(|v| v.get("keep_awake").and_then(serde_json::Value::as_bool))
            .unwrap_or(false);
        if awake {
            let _ = apply_keep_awake(true);
        }
    }

    pub fn port() -> u16 {
        LOCAL_SERVER.get().map(|(p, _)| *p).unwrap_or(0)
    }

    fn fetch_settings() -> Option<serde_json::Value> {
        let (port, token) = LOCAL_SERVER.get()?;
        obot_core::util::http_agent()
            .get(&format!("http://127.0.0.1:{port}/api/settings"))
            .set("Authorization", &format!("Bearer {token}"))
            .call()
            .ok()?
            .into_json()
            .ok()
    }

    pub fn remote_server_url() -> Option<String> {
        let (port, token) = LOCAL_SERVER.get()?;
        let v: serde_json::Value = obot_core::util::http_agent()
            .get(&format!("http://127.0.0.1:{port}/api/connection"))
            .set("Authorization", &format!("Bearer {token}"))
            .call()
            .ok()?
            .into_json()
            .ok()?;
        if v.get("mode").and_then(serde_json::Value::as_str) != Some("remote") {
            return None;
        }
        let url = v.get("url").and_then(serde_json::Value::as_str)?.trim();
        (!url.is_empty()).then(|| url.to_string())
    }

    pub fn persist_keep_awake(enable: bool) -> Result<(), String> {
        let Some((port, token)) = LOCAL_SERVER.get() else {
            return Ok(());
        };
        obot_core::util::http_agent()
            .put(&format!("http://127.0.0.1:{port}/api/settings"))
            .set("Authorization", &format!("Bearer {token}"))
            .send_json(serde_json::json!({ "keep_awake": enable }))
            .map_err(|e| format!("Couldn't save keep-awake setting: {e}"))?;
        Ok(())
    }

    pub fn plist_path() -> Option<PathBuf> {
        Some(dirs::home_dir()?.join("Library/LaunchAgents").join(format!("{LABEL}.plist")))
    }

    /// Build the macOS LaunchAgent plist XML that starts oBot silently (`--background`) at login.
    pub fn plist_xml(exe: &Path) -> String {
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let prog = esc(&exe.to_string_lossy());
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{prog}</string>
    <string>--background</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <false/>
</dict>
</plist>
"#
        )
    }

    pub fn is_login_item() -> bool {
        cfg!(target_os = "macos") && plist_path().is_some_and(|p| p.is_file())
    }

    pub fn set_login_item(enable: bool) -> Result<(), String> {
        if !cfg!(target_os = "macos") {
            return Ok(());
        }
        let path = plist_path().ok_or("Couldn't find your Library/LaunchAgents folder.")?;
        if enable {
            let exe = std::env::current_exe().map_err(|e| format!("Couldn't locate oBot: {e}"))?;
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create LaunchAgents folder: {e}"))?;
            }
            std::fs::write(&path, plist_xml(&exe)).map_err(|e| format!("Couldn't save Login Item: {e}"))?;
        } else if path.exists() {
            std::fs::remove_file(&path).map_err(|e| format!("Couldn't remove Login Item: {e}"))?;
        }
        Ok(())
    }

    pub fn is_keep_awake() -> bool {
        let Ok(mut g) = CAFFEINE.lock() else { return false };
        if let Some(c) = g.as_mut() {
            if matches!(c.try_wait(), Ok(None)) {
                return true;
            }
            *g = None;
        }
        false
    }

    /// Prevent system sleep while plugged into AC power (`caffeinate -s -w <pid>`).
    /// `-w <pid>` makes macOS end `caffeinate` automatically if oBot quits or crashes.
    pub fn apply_keep_awake(enable: bool) -> Result<(), String> {
        if !cfg!(target_os = "macos") {
            return Ok(());
        }
        let mut g = CAFFEINE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut child) = g.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if enable {
            let pid = std::process::id().to_string();
            let child = Command::new("/usr/bin/caffeinate")
                .args(["-s", "-w", &pid])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("Couldn't start caffeinate: {e}"))?;
            *g = Some(child);
        }
        Ok(())
    }

    pub fn stop_keep_awake() {
        let _ = apply_keep_awake(false);
    }

    pub async fn status_json() -> serde_json::Value {
        let port = port();
        serde_json::json!({
            "supported": cfg!(target_os = "macos"),
            "login_item": is_login_item(),
            "keep_awake": is_keep_awake(),
            "port": port,
            "fixed_port": port == DEFAULT_PORT,
        })
    }
}

#[tauri::command]
async fn mac_host_status() -> serde_json::Value {
    mac_host::status_json().await
}

#[tauri::command]
async fn mac_host_set(login_item: Option<bool>, keep_awake: Option<bool>) -> Result<serde_json::Value, String> {
    if let Some(v) = login_item {
        mac_host::set_login_item(v)?;
    }
    if let Some(v) = keep_awake {
        mac_host::apply_keep_awake(v)?;
        tauri::async_runtime::spawn_blocking(move || mac_host::persist_keep_awake(v))
            .await
            .map_err(|e| e.to_string())??;
    }
    Ok(mac_host::status_json().await)
}

/// The Mac menu bar icon (assets/tray.svg): black on clear, so macOS tints it white or black to
/// match the menu bar like the other icons there.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn tray_icon() -> tauri::image::Image<'static> {
    tauri::include_image!("icons/tray.png")
}

fn main() {
    // Claude Code starts this same program with `mcp-approve` to ask the user for permission.
    if std::env::args().nth(1).as_deref() == Some("mcp-approve") {
        if let Err(e) = obot_core::mcp::run_approval_mcp() {
            eprintln!("oBot approval helper failed: {e}");
        }
        return;
    }
    // ...and with `hook <event>` at certain moments of a run (see obot_core::hooks).
    if std::env::args().nth(1).as_deref() == Some("hook") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(obot_core::hooks::run(&args));
    }

    let start_hidden = std::env::args().any(|a| a == "--background");
    obot_core::util::fix_path_env();

    // Prefer fixed port 7777 so Tailscale Serve can reliably forward your iPhone to this Mac.
    // Fall back to an OS-assigned port if 7777 is already taken (e.g. a second dev instance).
    let preferred_port = std::env::var("OBOT_PORT").ok().and_then(|s| s.parse::<u16>().ok()).unwrap_or(mac_host::DEFAULT_PORT);
    let server = tauri::async_runtime::block_on(async {
        match obot_core::start(obot_core::ServeOptions {
            host: "127.0.0.1".into(),
            port: preferred_port,
            data_dir: None,
        })
        .await
        {
            Ok(s) => Ok(s),
            Err(_) if preferred_port != 0 => {
                obot_core::start(obot_core::ServeOptions {
                    host: "127.0.0.1".into(),
                    port: 0,
                    data_dir: None,
                })
                .await
            }
            Err(e) => Err(e),
        }
    })
    .expect("oBot couldn't start its local server");

    mac_host::init(server.addr.port(), server.token.clone());
    let server_state = server.state.clone();
    let url = format!("http://127.0.0.1:{}/?token={}", server.addr.port(), server.token);

    let builder = tauri::Builder::default();
    #[cfg(not(target_os = "macos"))]
    let builder = builder.plugin(tauri_plugin_notification::init());
    builder
        // The folder picker for Settings › Computer (allowed project folders on this Mac).
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().pubkey(obot_core::update::PUBLIC_KEY).build())
        .invoke_handler(tauri::generate_handler![
            notify,
            set_badge,
            is_focused,
            open_url,
            save_file,
            app_update_check,
            app_update_install,
            take_share,
            mac_host_status,
            mac_host_set
        ])
        // Menu bar: oBot › Settings… (⌘,) and Computer Settings…
        .menu(|app| {
            let menu = tauri::menu::Menu::default(app)?;
            #[cfg(target_os = "macos")]
            if let Some(tauri::menu::MenuItemKind::Submenu(app_menu)) = menu.items()?.into_iter().next() {
                use tauri::menu::{MenuItem, PredefinedMenuItem};
                let settings = MenuItem::with_id(app, "settings", "Settings…", true, Some("CmdOrCtrl+,"))?;
                let computer = MenuItem::with_id(app, "computer", "Computer Settings…", true, None::<&str>)?;
                app_menu.insert(&PredefinedMenuItem::separator(app)?, 1)?;
                app_menu.insert(&settings, 2)?;
                app_menu.insert(&computer, 3)?;
            }
            Ok(menu)
        })
        .on_menu_event(|app, event| {
            match event.id().as_ref() {
                "settings" => {
                    if let Some(w) = show_window(app) {
                        let _ = w.eval("window.obotOpenSettings && window.obotOpenSettings()");
                    }
                }
                "computer" => {
                    if let Some(w) = show_window(app) {
                        let _ = w.eval("window.obotOpenSettings && window.obotOpenSettings('computer')");
                    }
                }
                "tray-open" => {
                    show_window(app);
                }
                "tray-settings" => {
                    if let Some(w) = show_window(app) {
                        let _ = w.eval("window.obotOpenSettings && window.obotOpenSettings('computer')");
                    }
                }
                "tray-quit" => {
                    app.exit(0);
                }
                _ => {}
            }
        })
        // On a Mac, closing the window keeps oBot running, as Mac apps do, so Bots can still notify you.
        // The Dock or Menu Bar icon brings the window back; ⌘Q quits.
        .on_window_event(|_w, _e| {
            #[cfg(target_os = "macos")]
            if let tauri::WindowEvent::CloseRequested { api, .. } = _e {
                api.prevent_close();
                let _ = _w.hide();
            }
        })
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            {
                mac_notify::init(app.handle());
                // macOS Menu Bar status icon so oBot stays accessible when running in the background.
                use tauri::menu::{MenuBuilder, MenuItem, PredefinedMenuItem};
                use tauri::tray::TrayIconBuilder;
                let open_item = MenuItem::with_id(app, "tray-open", "Open oBot", true, None::<&str>)?;
                let computer_item = MenuItem::with_id(app, "tray-settings", "Computer Settings…", true, None::<&str>)?;
                let quit_item = MenuItem::with_id(app, "tray-quit", "Quit oBot", true, Some("CmdOrCtrl+Q"))?;
                let tray_menu = MenuBuilder::new(app)
                    .item(&open_item)
                    .item(&computer_item)
                    .item(&PredefinedMenuItem::separator(app)?)
                    .item(&quit_item)
                    .build()?;
                let _ = TrayIconBuilder::with_id("obot-tray")
                    .menu(&tray_menu)
                    .tooltip("oBot")
                    .icon(tray_icon())
                    .icon_as_template(true)
                    .show_menu_on_left_click(true)
                    .build(app);
            }
            let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url.parse()?))
                .title("oBot")
                .inner_size(1040.0, 760.0)
                .min_inner_size(720.0, 520.0)
                .visible(!start_hidden)
                // oBot is always dark (no light mode), so the window frame and loading background match.
                .theme(Some(tauri::Theme::Dark))
                .background_color(tauri::window::Color(11, 11, 12, 255))
                // Files dragged onto the window go to the page, which attaches them to the open chat.
                // Without this the app's own drop handling takes them and the page never sees the drop.
                .disable_drag_drop_handler()
                // A link that asks for a new window opens in the normal web browser, never in a bare
                // oBot window.
                .on_new_window(|url, _| {
                    if matches!(url.scheme(), "http" | "https") {
                        let _ = os_open(url.as_str(), false);
                    }
                    NewWindowResponse::Deny
                });
            #[cfg(target_os = "macos")]
            let builder = builder
                .title_bar_style(tauri::TitleBarStyle::Overlay)
                .hidden_title(true);
            builder.build()?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while running oBot")
        .run(move |_app, _event| {
            // Commands, keep-awake and Bot screens end cleanly with the app.
            if let tauri::RunEvent::Exit = _event {
                mac_host::stop_keep_awake();
                obot_core::this_computer::kill_all();
                tauri::async_runtime::block_on(server_state.screens.stop_all(&server_state));
            }
            // "Send to oBot" in the user's browser opened obot://share#<page> (Info.plist registers
            // the obot:// scheme): bring the window forward and let the page take it.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { urls } = &_event {
                if let Some(page) = urls.iter().find_map(share_of) {
                    if let Ok(mut s) = SHARED.lock() {
                        *s = Some(page);
                    }
                    if let Some(w) = show_window(_app) {
                        let _ = w.eval("window.obotShare && window.obotShare()");
                    }
                }
            }
            // The Dock icon was clicked while the window was closed.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { has_visible_windows: false, .. } = _event {
                show_window(_app);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_bar_icon_is_one_black_shape_macos_can_tint() {
        let icon = tray_icon();
        assert_eq!((icon.width(), icon.height()), (36, 36), "18 points tall at 2x");
        let px: Vec<&[u8]> = icon.rgba().chunks(4).collect();
        assert!(px.iter().all(|p| p[..3] == [0, 0, 0]), "only black: macOS uses just the see-through part");
        assert!(px.iter().any(|p| p[3] == 255) && px.iter().any(|p| p[3] == 0));
    }

    #[test]
    fn share_links() {
        let page = |s: &str| share_of(&url::Url::parse(s).unwrap());
        assert_eq!(page("obot://share#zH4sIAAA-_x").as_deref(), Some("zH4sIAAA-_x"));
        assert_eq!(page("obot://share#q123"), None);
        assert_eq!(page("obot://share#z<script>"), None);
        assert_eq!(page("obot://other#z123"), None);
        assert_eq!(page("https://share#z123"), None);
    }

    #[test]
    fn config_uses_the_release_key() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["plugins"]["updater"]["pubkey"].as_str(), Some(obot_core::update::PUBLIC_KEY));
    }

    #[test]
    fn saved_names_never_overwrite() {
        let dir = std::env::temp_dir().join(format!("oBot-save-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(free_path(&dir, "notes.txt"), dir.join("notes.txt"));
        std::fs::write(dir.join("notes.txt"), "a").unwrap();
        assert_eq!(free_path(&dir, "notes.txt"), dir.join("notes (1).txt"));
        // Only the file name is used, never a folder from the name.
        assert_eq!(free_path(&dir, "../../evil.sh"), dir.join("evil.sh"));
        assert_eq!(free_path(&dir, ""), dir.join("file"));
        assert_eq!(free_path(&dir, ".zshrc"), dir.join("file"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_documents_open_by_themselves() {
        assert!(safe_to_open(Path::new("/x/notes.TXT")));
        assert!(safe_to_open(Path::new("/x/report.pdf")));
        for blocked in [
            "/x/run.command",
            "/x/setup.sh",
            "/x/App.app",
            "/x/noext",
            "/x/installer.dmg",
            "/x/installer.pkg",
            "/x/script.exe",
            "/x/script.bat",
            "/x/script.ps1",
            "/x/payload.jar",
            "/x/page.html",
            "/x/vector.svg",
        ] {
            assert!(!safe_to_open(Path::new(blocked)), "must not auto-open {blocked}");
        }
    }

    #[test]
    fn save_file_url_allows_only_configured_obot_servers_and_files_path() {
        assert!(validate_save_url("http://127.0.0.1:7777/api/bots/b1/files/report.pdf?fk=abc", 7777, None).is_ok());
        assert!(validate_save_url("http://localhost:7777/api/bots/b1/files/sub/img.png", 7777, None).is_ok());
        assert!(validate_save_url(
            "https://home-pc.tail1234.ts.net/api/bots/b1/files/pic.jpg?fk=xyz",
            7777,
            Some("https://home-pc.tail1234.ts.net"),
        )
        .is_ok());

        for bad in [
            "https://evil.example/api/bots/b1/files/payload.pdf",
            "http://127.0.0.1:9999/api/bots/b1/files/report.pdf",
            "http://127.0.0.1:7777/api/settings",
            "http://127.0.0.1:7777/api/bots/b1/files/../../etc/passwd",
            "http://127.0.0.1:7777/api/bots/b1/files/%2e%2e/secret",
            "http://user@127.0.0.1:7777/api/bots/b1/files/a.txt",
            "file:///etc/passwd",
            "http://home-pc.tail1234.ts.net/api/bots/b1/files/pic.jpg",
        ] {
            assert!(
                validate_save_url(bad, 7777, Some("https://home-pc.tail1234.ts.net")).is_err(),
                "must reject {bad}"
            );
        }
    }

    #[test]
    fn launch_agent_plist_includes_background_and_escapes_xml() {
        let xml = mac_host::plist_xml(Path::new("/Applications/oBot & Co.app/Contents/MacOS/oBot"));
        assert!(xml.contains("<string>app.obot.desktop</string>"));
        assert!(xml.contains("<string>/Applications/oBot &amp; Co.app/Contents/MacOS/oBot</string>"));
        assert!(xml.contains("<string>--background</string>"));
        assert!(xml.contains("<key>RunAtLoad</key>"));
    }

    #[test]
    fn detects_macos_app_bundle() {
        assert!(is_app_bundle(Path::new("/Applications/oBot.app/Contents/MacOS/obot")));
        assert!(!is_app_bundle(Path::new("/Users/sean/Code/bottington/target/debug/obot")));
        assert!(!is_app_bundle(Path::new("/tmp/obot")));
    }
}
