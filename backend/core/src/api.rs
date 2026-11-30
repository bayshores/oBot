//! HTTP + WebSocket API (see docs/API.md) and the built-in web UI.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Multipart, Path as UrlPath, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{broadcast, oneshot, Mutex, RwLock};
use tower_http::cors::CorsLayer;

use crate::computer::computer_json;
use crate::config::{default_data_dir, Config, Connection, Secret};
use crate::db::{Bot, Db, Message};
use crate::runner;
use crate::state::{AppState, PendingApproval, Shared};
use crate::util::{new_id, now_ms, preview, truncate_chars};

// ---------------------------------------------------------------- startup

pub struct ServeOptions {
    /// "127.0.0.1" = only this computer; "0.0.0.0" = reachable from other computers.
    pub host: String,
    /// 0 = pick any free port.
    pub port: u16,
    pub data_dir: Option<PathBuf>,
}

pub struct StartedServer {
    pub addr: SocketAddr,
    pub token: String,
    pub state: Shared,
}

pub async fn start(opts: ServeOptions) -> anyhow::Result<StartedServer> {
    let data_dir = opts.data_dir.unwrap_or_else(default_data_dir);
    std::fs::create_dir_all(&data_dir)?;
    let config_path = data_dir.join("config.json");
    let mut config = Config::load_or_create(&config_path)?;
    let db = Db::open(&crate::migrate::db_file(&data_dir))?;
    crate::migrate::bots_and_rules(&mut config, &config_path, &db);
    db.close_dangling()?;
    if !crate::util::set_timezone(&config.timezone) {
        tracing::warn!("unknown timezone {:?}; using this computer's timezone", config.timezone);
    }

    if db.list_bots()?.is_empty() {
        let nb = crate::bots::NewBot { name: "General Bot".into(), color: "magenta".into(), shape: "blob".into(), ..Default::default() };
        let b = crate::bots::build(&db, &config, &nb)?;
        db.upsert_bot(&b)?;
        db.kv_set("main_bot", &b.id);
    }
    // Make sure there is a Main Bot (older data, or the main one was removed).
    let bots = db.list_bots()?;
    let main_ok = db.kv_get("main_bot").map_or(false, |m| bots.iter().any(|b| b.id == m));
    if !main_ok {
        if let Some(oldest) = bots.iter().min_by_key(|b| b.created_at) {
            db.kv_set("main_bot", &oldest.id);
        }
    }

    let listener = tokio::net::TcpListener::bind((opts.host.as_str(), opts.port)).await?;
    let addr = listener.local_addr()?;
    let (tx, _) = broadcast::channel(1024);
    let token = config.token.clone();

    let state: Shared = Arc::new(AppState {
        db,
        config: RwLock::new(config),
        config_path,
        data_dir,
        events: tx,
        queues: Mutex::new(HashMap::new()),
        runs: Mutex::new(HashMap::new()),
        approvals: Mutex::new(HashMap::new()),
        activity: std::sync::Mutex::new(HashMap::new()),
        port: addr.port(),
        listen: addr.to_string(),
        self_exe: std::env::current_exe()?,
        limiter: crate::security::RateLimiter::default(),
        device_seen: std::sync::Mutex::new(HashMap::new()),
        pair_lock: Mutex::new(()),
        screens: Default::default(),
        group_turns: Default::default(),
        finishing: Default::default(),
        helpers: Default::default(),
        user_computers: Default::default(),
        this_computer: Default::default(),
    });

    // Look up Claude Code in the background so the first screen loads fast.
    let claude_path = state.config.read().await.claude_path.clone();
    tokio::spawn(async move {
        crate::computer::claude_info(&claude_path).await;
    });

    // Hide saved secret values in chats saved before they were in the Vault.
    spawn_redact_history(state.clone());

    crate::accounts::spawn_keep_alive(state.clone());
    crate::routines::spawn_scheduler(state.clone());
    crate::memory_tidy::spawn(state.clone());
    spawn_auto_update(state.clone());
    runner::start_workers();
    runner::recover_queued(&state);
    {
        let st = state.clone();
        tokio::spawn(async move { crate::jobs::recover(&st).await });
    }
    crate::screen::Screens::spawn_reaper(state.clone());
    crate::this_computer::spawn(state.clone());

    let app = router(state.clone());
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await {
            tracing::error!("server stopped: {e}");
        }
    });
    Ok(StartedServer { addr, token, state })
}

fn router(state: Shared) -> Router {
    let api = Router::new()
        .route("/api/connection", get(get_connection).put(put_connection))
        .route("/api/connection/test", post(test_connection))
        .route("/api/prefs", get(get_prefs).put(put_prefs))
        .route("/api/bootstrap", get(bootstrap))
        .route("/api/bots", get(list_bots).post(create_bot))
        .route("/api/groups", post(create_group))
        .route("/api/bots/{id}", axum::routing::patch(patch_bot).delete(delete_bot))
        .route("/api/bots/{id}/reset", post(reset_bot))
        .route("/api/bots/{id}/read", post(read_bot))
        .route("/api/bots/{id}/unread", post(unread_bot))
        .route("/api/bots/{id}/messages", get(list_messages).post(send_message))
        .route("/api/bots/{id}/stop", post(stop_bot))
        .route("/api/bots/{id}/steer", post(steer_bot))
        .route("/api/bots/{id}/retry", post(retry_bot))
        .route("/api/bots/{id}/new-conversation", post(new_conversation))
        .route("/api/bots/{id}/rollback", post(rollback_bot))
        .route(
            "/api/bots/{id}/upload",
            post(upload).layer(DefaultBodyLimit::max(512 * 1024 * 1024)),
        )
        .route("/api/bots/{id}/files/{*path}", get(get_file))
        .route("/api/approvals/{id}", post(decide_approval))
        .route("/api/internal/approve", post(internal_approve))
        .route("/api/internal/tool", post(internal_tool))
        .route("/api/screens/status", get(screens_status))
        .route("/api/screens/setup", post(screens_setup))
        .route("/api/bots/{id}/screen", get(bot_screen))
        .route("/api/bots/{id}/screen/start", post(bot_screen_start))
        .route("/api/bots/{id}/screen/stop", post(bot_screen_stop))
        .route("/api/bots/{id}/screen/ws", get(bot_screen_ws))
        .route("/api/messages/{id}/answer", post(answer_widget))
        .route("/api/messages/{id}/react", post(react_message))
        .route("/api/bots/{id}/routines", get(list_routines))
        .route("/api/routines/{id}", axum::routing::patch(patch_routine).delete(delete_routine))
        .route("/api/routines/{id}/run", post(run_routine_now))
        .route("/api/bots/{id}/memories", get(list_memories))
        .route("/api/memories/import", post(import_memories))
        .route("/api/bots/{id}/make-main", post(make_main))
        .route("/api/bots/{id}/skills", get(list_skills))
        .route("/api/bots/{id}/skills/{name}", axum::routing::put(put_skill).delete(delete_skill))
        .route("/api/bots/{id}/library", get(list_library))
        .route("/api/mcp-servers", post(add_mcp_server))
        .route("/api/mcp-servers/{name}", delete(remove_mcp_server))
        .route("/api/claude/update", post(update_claude))
        .route("/api/update", get(update_status).post(install_update))
        .route("/api/claude/logout", post(logout_claude))
        .route("/api/memories/{id}", delete(delete_memory))
        .route("/api/settings", get(get_settings).put(put_settings))
        .route("/api/vault", post(add_secret))
        .route("/api/vault/{name}", delete(remove_secret))
        .route("/api/vault/logins", post(add_login))
        .route("/api/vault/logins/{id}", post(edit_login).delete(remove_login))
        .route("/api/vault/contacts", post(add_contact))
        .route("/api/vault/contacts/{id}", post(edit_contact).delete(remove_contact))
        .route("/api/vault/import", post(import_logins))
        .route("/api/messages/{id}/form", post(submit_form))
        .route("/api/accounts/connect", post(account_connect))
        .route("/api/accounts/finish", post(account_finish))
        .route("/api/accounts/{id}", axum::routing::patch(account_patch).delete(account_remove))
        .route("/api/github/connect", post(github_connect).delete(github_cancel))
        .route("/api/github", axum::routing::patch(github_patch).delete(github_remove))
        .route("/api/computer", get(get_computer))
        .route("/api/usage", get(get_usage))
        .route("/api/search", get(search))
        .route("/api/open-folder", post(open_folder))
        .route("/api/events", get(events))
        .route("/api/pair/code", post(new_pair_code))
        .route("/api/devices", get(list_devices))
        .route("/api/devices/{id}", delete(revoke_device))
        .route("/api/push/key", get(push_key))
        .route("/api/push/subscribe", post(push_subscribe))
        .route("/api/push/unsubscribe", post(push_unsubscribe))
        .route("/api/push/test", post(push_test))
        .route("/api/connection/pair", post(pair_with_computer))
        .route("/api/tailscale", get(get_tailscale))
        .route("/api/tailscale/serve", post(set_tailscale_serve))
        .route("/api/discover", post(discover_computers))
        .route("/api/export", get(export_data))
        .route("/api/import", post(import_data).layer(DefaultBodyLimit::max(160 * 1024 * 1024)))
        .route("/api/import/remote", post(import_remote_data))
        .route("/api/this-computer", get(get_this_computer).put(put_this_computer))
        .route("/api/my-computer/hello", post(my_computer_hello))
        .route("/api/my-computer/poll", get(my_computer_poll))
        .route("/api/my-computer/reply", post(my_computer_reply))
        .route("/api/my-computer/job-done", post(my_computer_job_done))
        .route("/api/my-computer/file/{id}", get(my_computer_file_out).post(my_computer_file_in).layer(DefaultBodyLimit::disable()))
        .layer(middleware::from_fn_with_state(state.clone(), require_token));

    Router::new()
        .route("/", get(ui_index))
        .route("/ui/{*path}", get(ui_static))
        .route("/vendor/{*path}", get(|UrlPath(p): UrlPath<String>| async move { ui_response(&format!("vendor/{p}")) }))
        .route("/app.css", get(|| async { ui_response("app.css") }))
        .route("/app.js", get(|| async { ui_response("app.js") }))
        .route("/avatar.js", get(|| async { ui_response("avatar.js") }))
        .route("/favicon.ico", get(|| async { StatusCode::NO_CONTENT }))
        // Home-screen web app on phones: its manifest, icons and service worker (it must be at "/").
        .route("/manifest.webmanifest", get(|| async { ui_response("manifest.webmanifest") }))
        .route("/sw.js", get(|| async { ui_response("sw.js") }))
        .route("/icons/{name}", get(|UrlPath(n): UrlPath<String>| async move { ui_response(&format!("icons/{n}")) }))
        .route("/pages/{id}", get(get_page))
        .route("/pages/{id}/{file}", get(get_page_picture))
        // No token needed: a new device trades a pairing code for its own token here.
        .route("/api/pair", post(pair_device))
        // No token needed: lets the setup screen recognize an oBot computer (name + version only).
        .route("/api/hello", get(hello))
        .route("/oauth/callback", get(oauth_callback))
        .merge(api)
        .layer(cors())
        .layer(middleware::from_fn(guard_origin))
        .with_state(state)
}

// ---------------------------------------------------------------- errors + auth

pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl<E: std::fmt::Display> From<E> for ApiError {
    fn from(e: E) -> Self {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

fn bad(msg: &str) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}
fn forbidden(msg: &str) -> ApiError {
    ApiError(StatusCode::FORBIDDEN, msg.into())
}
fn not_found(msg: &str) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, msg.into())
}

/// A model setting: "" (the default) or a model name or alias, passed to `claude --model`.
fn model_name(v: &str) -> ApiResult<String> {
    let v = v.trim().to_string();
    if v.len() > 80 || v.contains(char::is_whitespace) {
        return Err(bad("That isn't a model name"));
    }
    Ok(v)
}

fn effort_level(v: String) -> ApiResult<String> {
    if !crate::config::EFFORTS.contains(&v.as_str()) {
        return Err(bad("Effort must be low, medium, high, xhigh or max"));
    }
    Ok(v)
}

type ApiResult<T> = Result<T, ApiError>;

use crate::security::{client_key, constant_eq, sha256_hex};

/// Which credential a request used: None = the owner token, Some(id) = a paired device.
#[derive(Clone)]
pub struct AuthDevice(pub Option<String>);

fn peer_of(req: &Request) -> Option<SocketAddr> {
    req.extensions()
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .map(|c| c.0)
}

/// The token, from the Authorization header, or (for WebSockets, which can't send that header from
/// a browser) from the offered subprotocols: `oBot.auth.<token>`. Never from the address, where
/// it could end up in logs or history.
fn token_of(req: &Request) -> Option<String> {
    let h = req.headers();
    let bearer = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).map(str::to_string);
    bearer.or_else(|| {
        h.get(header::SEC_WEBSOCKET_PROTOCOL)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').find_map(|p| p.trim().strip_prefix("obot.auth.").or_else(|| p.trim().strip_prefix("openbot.auth.")).map(str::to_string)))
    })
}

/// A key that only opens Bot files (pictures and downloads in the chat). An `<img src>` link can't
/// send a header, so it carries this instead of the token: a leaked file key can't run Bots or change
/// anything. It's made from the credential's hash, so it stops working when that device is removed.
fn file_key(token_hash: &str) -> String {
    sha256_hex(&format!("oBot-files:{token_hash}"))[..40].to_string()
}

/// `GET /api/bots/<id>/files/...?fk=<file key>`: which credential the file key belongs to.
fn file_key_auth(req: &Request, cfg: &Config) -> Option<AuthDevice> {
    if req.method() != axum::http::Method::GET || !(req.uri().path().starts_with("/api/bots/") && req.uri().path().contains("/files/")) {
        return None;
    }
    let fk = req.uri().query()?.split('&').find_map(|kv| kv.strip_prefix("fk=")).map(percent_decode)?;
    if fk.is_empty() {
        return None;
    }
    if constant_eq(&fk, &file_key(&sha256_hex(&cfg.token))) {
        return Some(AuthDevice(None));
    }
    cfg.devices.iter().find(|d| constant_eq(&fk, &file_key(&d.token_hash))).map(|d| AuthDevice(Some(d.id.clone())))
}

#[cfg(test)]
mod file_key_tests {
    #[test]
    fn file_keys_differ_per_device_and_from_the_token() {
        let a = super::file_key(&super::sha256_hex("obd_one"));
        let b = super::file_key(&super::sha256_hex("obd_two"));
        assert_ne!(a, b);
        assert_eq!(a.len(), 40);
        assert!(!a.contains("obd_one"));
    }
}

fn too_many(secs: i64) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, secs.to_string())],
        Json(json!({ "error": format!("Too many wrong tries. Wait {} minute(s) and try again.", (secs + 59) / 60) })),
    )
        .into_response()
}

async fn require_token(State(st): State<Shared>, mut req: Request, next: Next) -> Response {
    if req.method() == axum::http::Method::OPTIONS {
        return next.run(req).await;
    }
    let key = client_key(peer_of(&req), req.headers());
    if let Some(secs) = st.limiter.blocked(&key) {
        return too_many(secs);
    }
    let who = {
        let cfg = st.config.read().await;
        match token_of(&req) {
            Some(t) if !t.is_empty() => {
                if constant_eq(&t, &cfg.token) {
                    Some(AuthDevice(None))
                } else {
                    let h = sha256_hex(&t);
                    cfg.devices.iter().find(|d| constant_eq(&d.token_hash, &h)).map(|d| AuthDevice(Some(d.id.clone())))
                }
            }
            _ => file_key_auth(&req, &cfg),
        }
    };
    let Some(who) = who else {
        st.limiter.fail(&key);
        return ApiError(StatusCode::UNAUTHORIZED, "Wrong or missing token".into()).into_response();
    };
    if let Some(id) = &who.0 {
        st.device_seen.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), now_ms());
    }
    req.extensions_mut().insert(who);
    next.run(req).await
}

/// Refuse requests from web pages that aren't oBot's own (stops a malicious site from
/// talking to oBot in the background), and requests for unexpected host names
/// (DNS rebinding).
async fn guard_origin(req: Request, next: Next) -> Response {
    if !crate::security::host_allowed(req.headers()) {
        return ApiError(StatusCode::FORBIDDEN, "Unknown host name. Set OBOT_ALLOWED_HOSTS to allow it.".into()).into_response();
    }
    let path = req.uri().path();
    if path.starts_with("/api/") {
        if let Some(o) = req.headers().get(header::ORIGIN) {
            if !crate::security::origin_allowed(o, req.headers()) {
                tracing::warn!("blocked a request from web page origin {:?}", o);
                return ApiError(StatusCode::FORBIDDEN, "This web page isn't allowed to use oBot".into()).into_response();
            }
        }
    }
    next.run(req).await
}

fn cors() -> CorsLayer {
    use tower_http::cors::{AllowHeaders, AllowMethods, AllowOrigin};
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|o, parts| crate::security::origin_allowed(o, &parts.headers)))
        .allow_methods(AllowMethods::mirror_request())
        .allow_headers(AllowHeaders::mirror_request())
        .max_age(Duration::from_secs(600))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 3 <= b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------- web UI

mod ui_assets {
    include!(concat!(env!("OUT_DIR"), "/ui_assets.rs"));
}

/// Serve a UI file. OBOT_UI_DIR=/path/to/ui reads from disk instead (handy while editing the UI).
/// One file of the web interface (frontend/ui): from the OBOT_UI_DIR folder when that is set (handy
/// while working on the interface), else the copy built into the program.
pub(crate) fn ui_file(name: &str) -> Option<Vec<u8>> {
    std::env::var("OBOT_UI_DIR")
        .ok()
        .and_then(|dir| std::fs::read(Path::new(&dir).join(name)).ok())
        .or_else(|| ui_assets::UI_FILES.iter().find(|(n, _)| *n == name).map(|(_, b)| b.to_vec()))
}

fn ui_response(name: &str) -> Response {
    // Subfolders are allowed (vendor/novnc/core/rfb.js); climbing out isn't.
    if name.is_empty() || name.contains("..") || name.contains('\\') || name.starts_with('/') || name.contains("//") {
        return StatusCode::NOT_FOUND.into_response();
    }
    match ui_file(name) {
        Some(b) => {
            let mime = mime_guess::from_path(name).first_or_octet_stream();
            let ct = if mime.type_() == "text" || mime.subtype() == "javascript" {
                format!("{mime}; charset=utf-8")
            } else {
                mime.to_string()
            };
            ([(header::CONTENT_TYPE, ct), (header::CACHE_CONTROL, "no-store".to_string())], b).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn ui_index() -> Response {
    ui_response("index.html")
}

async fn ui_static(UrlPath(name): UrlPath<String>) -> Response {
    ui_response(&name)
}

// ---------------------------------------------------------------- connection + prefs (home server)

async fn get_connection(State(st): State<Shared>) -> Json<Connection> {
    Json(st.config.read().await.connection.clone())
}

async fn put_connection(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(mut c): Json<Connection>,
) -> ApiResult<Json<Connection>> {
    // Which computer this one's own app uses is its owner's choice, not a paired phone's.
    if who.0.is_some() {
        return Err(ApiError(StatusCode::FORBIDDEN, "Change this on the computer itself.".into()));
    }
    if c.mode != "remote" {
        // Switching to this computer keeps the other computer's address and sign-in,
        // so switching back later needs no new pairing code.
        c = Connection { mode: "local".into(), ..st.config.read().await.connection.clone() };
    } else {
        c.url = c.url.trim().trim_end_matches('/').to_string();
        if !(c.url.starts_with("http://") || c.url.starts_with("https://")) {
            return Err(bad("The address must start with http:// or https://"));
        }
    }
    st.config.write().await.connection = c.clone();
    st.save_config().await?;
    // "Let Bots work on this Mac" follows the computer this app is connected to.
    crate::this_computer::settings_changed(&st);
    Ok(Json(c))
}

#[derive(Deserialize)]
struct TestBody {
    url: String,
    token: String,
}

async fn test_connection(Json(b): Json<TestBody>) -> Json<Value> {
    let url = b.url.trim().trim_end_matches('/').to_string();
    let token = b.token.trim().to_string();
    let res = tokio::task::spawn_blocking(move || {
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(8)).build();
        agent
            .get(&format!("{url}/api/computer"))
            .set("Authorization", &format!("Bearer {token}"))
            .call()
    })
    .await;
    Json(match res {
        Ok(Ok(r)) => match r.into_json::<Value>() {
            Ok(c) => json!({ "ok": true, "computer": c }),
            Err(e) => json!({ "ok": false, "error": format!("Unexpected answer: {e}") }),
        },
        Ok(Err(ureq::Error::Status(401, _))) => json!({ "ok": false, "error": "The computer rejected the token." }),
        Ok(Err(e)) => json!({ "ok": false, "error": format!("Couldn't reach the computer: {e}") }),
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    })
}

// ---------------------------------------------------------------- pairing + devices

#[derive(Deserialize)]
struct PairBody {
    code: String,
    #[serde(default)]
    device_name: String,
    /// "Mac", "Windows PC"... when the device is a computer running the oBot app.
    #[serde(default)]
    platform: String,
}

/// A new device trades a 6-digit pairing code for its own token. No token needed.
async fn pair_device(
    State(st): State<Shared>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(b): Json<PairBody>,
) -> Response {
    let key = client_key(Some(peer), &headers);
    if let Some(secs) = st.limiter.blocked(&key) {
        return too_many(secs);
    }
    let _guard = st.pair_lock.lock().await;
    match crate::security::check_pairing_code(&st.data_dir, &b.code) {
        crate::security::PairCheck::Ok { .. } => {}
        crate::security::PairCheck::Wrong { tries_left } => {
            st.limiter.fail(&key);
            let msg = if tries_left == 0 {
                "Wrong code. That code no longer works: make a new one on the host computer.".to_string()
            } else {
                format!("Wrong code. {tries_left} tries left.")
            };
            return ApiError(StatusCode::UNAUTHORIZED, msg).into_response();
        }
        crate::security::PairCheck::NoCode => {
            st.limiter.fail(&key);
            return ApiError(
                StatusCode::UNAUTHORIZED,
                "No pairing code is active. On the host computer run `obot-server pair` to get a new one.".into(),
            )
            .into_response();
        }
    }
    let token = crate::security::new_device_token();
    let name = truncate_chars(b.device_name.trim(), 60);
    let device = crate::security::Device {
        id: new_id(),
        name: if name.is_empty() { "Device".into() } else { name },
        token_hash: sha256_hex(&token),
        created_at: now_ms(),
        last_seen: now_ms(),
        platform: truncate_chars(b.platform.trim(), 30),
    };
    st.config.write().await.devices.push(device.clone());
    if let Err(e) = st.save_config().await {
        return ApiError::from(e).into_response();
    }
    tracing::info!("paired a new device: {}", device.name);
    st.emit("devices.updated", json!({}));
    let computer = computer_json(&st).await;
    Json(json!({ "token": token, "device_id": device.id, "computer": computer })).into_response()
}

/// Settings › "Pair a new device": make a pairing code on this computer.
async fn new_pair_code(State(st): State<Shared>, axum::Extension(who): axum::Extension<AuthDevice>) -> ApiResult<Json<Value>> {
    let (code, expires_at) = {
        let _guard = st.pair_lock.lock().await;
        crate::security::new_pairing_code(&st.data_dir, who.0.is_none())?
    };
    // A phone pairs by opening this computer's private Tailscale address with the code after "#"
    // (the part after "#" never leaves the phone's browser). Shown as a QR code only when Tailscale
    // Serve is actually forwarding to this server's port, so scanning it works on the first try.
    let ts = crate::discover::tailscale_status().await;
    let dns = ts["self"]["dns"].as_str().unwrap_or("").trim_end_matches('.').to_string();
    let running = ts["running"].as_bool() == Some(true) && dns.ends_with(".ts.net");
    let serve = if running {
        crate::discover::tailscale_serve_status(st.port, &dns).await
    } else {
        json!({ "serving_obot": false, "serving_other": false, "url": "" })
    };
    let serve_ready = serve["serving_obot"].as_bool() == Some(true);
    let link = if running && serve_ready { format!("https://{dns}/#pair={code}") } else { String::new() };
    let qr = if link.is_empty() { String::new() } else { qr_svg(&link) };
    Ok(Json(json!({
        "code": code,
        "expires_at": expires_at,
        "link": link,
        "qr": qr,
        "serve_ready": serve_ready,
        "tailscale_running": running,
    })))
}

/// A QR code for `text` as an SVG picture (black on white, so phones can read it in dark mode too).
fn qr_svg(text: &str) -> String {
    match qrcode::QrCode::new(text.as_bytes()) {
        Ok(q) => q
            .render::<qrcode::render::svg::Color>()
            .min_dimensions(200, 200)
            .dark_color(qrcode::render::svg::Color("#000000"))
            .light_color(qrcode::render::svg::Color("#ffffff"))
            .build(),
        Err(_) => String::new(),
    }
}

async fn list_devices(State(st): State<Shared>, axum::Extension(who): axum::Extension<AuthDevice>) -> ApiResult<Json<Value>> {
    let seen = st.device_seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let shared = crate::user_computers::views(&st);
    let mut changed = false;
    let list = {
        let mut cfg = st.config.write().await;
        for d in cfg.devices.iter_mut() {
            if let Some(&t) = seen.get(&d.id) {
                if t > d.last_seen + 60_000 {
                    d.last_seen = t;
                    changed = true;
                }
            }
        }
        cfg.devices
            .iter()
            .map(|d| {
                json!({
                    "id": d.id, "name": d.name, "platform": d.platform, "created_at": d.created_at,
                    "last_seen": seen.get(&d.id).copied().unwrap_or(d.last_seen).max(d.last_seen),
                    "current": who.0.as_deref() == Some(d.id.as_str()),
                    // Set when its oBot app said whether Bots may work on it (user_computers.rs).
                    "shared": shared.get(&d.id),
                })
            })
            .collect::<Vec<_>>()
    };
    if changed {
        st.save_config().await?;
    }
    Ok(Json(json!(list)))
}

async fn revoke_device(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    {
        let mut cfg = st.config.write().await;
        let before = cfg.devices.len();
        cfg.devices.retain(|d| d.id != id);
        if cfg.devices.len() == before {
            return Err(not_found("No such device"));
        }
        crate::push::forget_device(&mut cfg, &id);
    }
    st.save_config().await?;
    st.device_seen.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    crate::user_computers::forget(&st, &id);
    st.emit("devices.updated", json!({}));
    Ok(Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------- phone notifications (push.rs)

async fn push_key(State(st): State<Shared>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({ "key": crate::push::public_key(&st).await.map_err(|e| bad(&e))? })))
}

/// Body: the browser's PushSubscription as JSON ({endpoint, keys: {p256dh, auth}}).
async fn push_subscribe(State(st): State<Shared>, axum::Extension(who): axum::Extension<AuthDevice>, Json(b): Json<Value>) -> ApiResult<Json<Value>> {
    crate::push::subscribe(&st, who.0, &b).await.map_err(|e| bad(&e))?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct EndpointBody {
    endpoint: String,
}

async fn push_unsubscribe(State(st): State<Shared>, Json(b): Json<EndpointBody>) -> ApiResult<Json<Value>> {
    crate::push::unsubscribe(&st, &b.endpoint).await.map_err(|e| bad(&e))?;
    Ok(Json(json!({ "ok": true })))
}

/// Settings › "Send a test": a notification to this one device, right now.
async fn push_test(State(st): State<Shared>, Json(b): Json<EndpointBody>) -> ApiResult<Json<Value>> {
    let note = crate::push::Note {
        title: "oBot".into(),
        body: "Notifications work. You'll get one when a Bot finishes or needs you while you're away.".into(),
        bot: String::new(),
        urgent: true,
    };
    crate::push::send(&st, &note, Some(&b.endpoint)).await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct PairWithBody {
    url: String,
    code: String,
}

async fn hello() -> Json<Value> {
    Json(json!({
        "app": "oBot",
        "version": crate::VERSION,
        "name": sysinfo::System::host_name().unwrap_or_default(),
    }))
}

/// Home server: is Tailscale installed and signed in here, whether Tailscale Serve forwards to oBot,
/// and which of your devices are online.
async fn get_tailscale(State(st): State<Shared>) -> Json<Value> {
    let mut ts = crate::discover::tailscale_status().await;
    let dns = ts["self"]["dns"].as_str().unwrap_or("").trim_end_matches('.').to_string();
    let serve = if ts["running"].as_bool() == Some(true) {
        crate::discover::tailscale_serve_status(st.port, &dns).await
    } else {
        json!({ "serving_obot": false, "serving_other": false, "url": "" })
    };
    ts["serve"] = serve;
    ts["port"] = json!(st.port);
    Json(ts)
}

/// Home server: turn Tailscale Serve on or off for this computer's oBot port (owner-only).
async fn set_tailscale_serve(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(b): Json<Value>,
) -> ApiResult<Json<Value>> {
    if who.0.is_some() {
        return Err(forbidden("Only this computer's own oBot app can change Tailscale Serve."));
    }
    let enable = b.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let serve = crate::discover::set_tailscale_serve(st.port, enable).await.map_err(|e| bad(&e))?;
    Ok(Json(serve))
}

/// Home server: find your devices (on Tailscale) that run oBot.
async fn discover_computers() -> Json<Value> {
    Json(crate::discover::discover().await)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ExportQuery {
    include_secrets: Option<String>,
}

/// Export all Bots, chats, memories, routines, skills, chat pictures, settings, and (when asked)
/// Vault/account secrets so they can be imported on another computer (e.g. moving from Windows to Mac).
async fn export_data(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    headers: HeaderMap,
    Query(q): Query<ExportQuery>,
) -> ApiResult<Json<Value>> {
    let include = matches!(q.include_secrets.as_deref(), Some("1" | "true" | "yes"));
    if include && who.0.is_some() {
        let code = headers.get(EXPORT_CODE_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("");
        check_export_code(&st, code).await?;
    }
    let bundle = crate::backup::export_bundle(&st, include).await?;
    Ok(Json(serde_json::to_value(bundle).map_err(|e| bad(&e.to_string()))?))
}

/// Where a paired device sends the code that lets passwords leave this computer (a header, so it
/// never ends up in a logged address).
pub(crate) const EXPORT_CODE_HEADER: &str = "x-obot-code";

/// Passwords, logins and connected accounts leave this computer for a paired device only with a
/// pairing code made on this computer itself (its own oBot app, or `obot-server pair`), so a stolen
/// phone, or a code made from one, can't take them.
async fn check_export_code(st: &Shared, code: &str) -> ApiResult<()> {
    let here = sysinfo::System::host_name().unwrap_or_else(|| "this computer".into());
    let how = format!("make a pairing code on {here} itself (in oBot there: Settings › Computer › Pair a new device, or run `obot-server pair`)");
    if code.trim().is_empty() {
        return Err(forbidden(&format!("Passwords and logins need a code: {how}.")));
    }
    let _guard = st.pair_lock.lock().await;
    match crate::security::check_pairing_code(&st.data_dir, code) {
        crate::security::PairCheck::Ok { owner: true } => Ok(()),
        crate::security::PairCheck::Ok { owner: false } => Err(forbidden(&format!("That code was made from a paired device, so it can't send passwords: {how}."))),
        crate::security::PairCheck::Wrong { tries_left } if tries_left > 0 => Err(forbidden(&format!("Wrong code. {tries_left} tries left."))),
        _ => Err(forbidden(&format!("That code no longer works: {how}."))),
    }
}

#[derive(Deserialize)]
struct BackupImportBody {
    bundle: crate::backup::Bundle,
    #[serde(default = "default_true")]
    include_secrets: bool,
}

fn default_true() -> bool {
    true
}

/// Import a backup bundle onto this computer (owner-only).
async fn import_data(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(b): Json<BackupImportBody>,
) -> ApiResult<Json<Value>> {
    if who.0.is_some() {
        return Err(forbidden("Import data from this computer's own oBot app."));
    }
    let res = crate::backup::import_bundle(&st, b.bundle, b.include_secrets).await.map_err(|e| bad(&e))?;
    Ok(Json(res))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ImportRemoteBody {
    #[serde(default = "default_true")]
    include_secrets: bool,
    /// A pairing code made on the other computer itself: needed there to send passwords and logins.
    code: String,
}

/// Pull Bots and data directly from the paired remote computer onto this computer (owner-only).
async fn import_remote_data(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(b): Json<ImportRemoteBody>,
) -> ApiResult<Json<Value>> {
    if who.0.is_some() {
        return Err(forbidden("Import data from this computer's own oBot app."));
    }
    let res = crate::backup::import_from_remote(&st, b.include_secrets, &b.code).await.map_err(|e| bad(&e))?;
    Ok(Json(res))
}

/// Home server: pair this app with another computer (sends the code to its /api/pair).
async fn pair_with_computer(axum::Extension(who): axum::Extension<AuthDevice>, Json(b): Json<PairWithBody>) -> Json<Value> {
    if who.0.is_some() {
        return Json(json!({ "ok": false, "error": "Pair from the computer itself." }));
    }
    let url = b.url.trim().trim_end_matches('/').to_string();
    let code = b.code.trim().to_string();
    let name = sysinfo::System::host_name().unwrap_or_else(|| "oBot app".into());
    let res = tokio::task::spawn_blocking(move || {
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(10)).build();
        agent.post(&format!("{url}/api/pair")).send_json(json!({ "code": code, "device_name": name, "platform": crate::util::platform_name() }))
    })
    .await;
    Json(match res {
        Ok(Ok(r)) => match r.into_json::<Value>() {
            Ok(v) if v.get("token").and_then(Value::as_str).is_some() => json!({ "ok": true, "token": v["token"], "computer": v["computer"] }),
            Ok(_) | Err(_) => json!({ "ok": false, "error": "That address answered, but it doesn't look like oBot." }),
        },
        Ok(Err(ureq::Error::Status(_, r))) => {
            let msg = r
                .into_json::<Value>()
                .ok()
                .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_else(|| "The computer said no.".into());
            json!({ "ok": false, "error": msg })
        }
        Ok(Err(e)) => json!({ "ok": false, "error": format!("Couldn't reach that address: {e}") }),
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    })
}

async fn get_prefs(State(st): State<Shared>) -> Json<Value> {
    Json(st.config.read().await.prefs.clone())
}

async fn put_prefs(State(st): State<Shared>, Json(v): Json<Value>) -> ApiResult<Json<Value>> {
    if !v.is_object() {
        return Err(bad("prefs must be an object"));
    }
    st.config.write().await.prefs = v.clone();
    st.save_config().await?;
    Ok(Json(v))
}

// ---------------------------------------------------------------- bots

/// Bots and group chats.
async fn all_bots(st: &AppState) -> ApiResult<Vec<Bot>> {
    let mut out = vec![];
    for b in st.db.list_bots()?.into_iter().chain(st.db.list_groups()?) {
        out.push(st.bot_view(b).await);
    }
    Ok(out)
}

async fn get_bot(st: &AppState, id: &str) -> ApiResult<Bot> {
    st.db.get_bot(id)?.ok_or_else(|| not_found("No such bot"))
}

pub fn usage_json(st: &AppState) -> Value {
    let rate_limit: Value = st
        .db
        .kv_get("rate_limit")
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let week_start = now_ms() - 7 * 24 * 3600 * 1000;
    let (week, total, per) = st.db.usage_summary(week_start).unwrap_or((0.0, 0.0, vec![]));
    json!({
        "rate_limit": rate_limit,
        "week_cost_usd": week,
        "total_cost_usd": total,
        "per_bot": per
            .into_iter()
            .map(|(b, c, chats, routines)| json!({"bot_id": b, "cost_usd": c, "turns": chats + routines, "chat_turns": chats, "routine_runs": routines}))
            .collect::<Vec<_>>(),
        "by_model": usage_by_model(&st.db, week_start),
    })
}

/// Usage per kind of work ("chat", "routine", "check") and model, this week and all time.
fn usage_by_model(db: &crate::db::Db, week_start: i64) -> Vec<Value> {
    let sums = |u: Option<&crate::db::Usage>| {
        let u = u.cloned().unwrap_or_default();
        json!({"cost_usd": u.cost_usd, "input": u.input, "output": u.output, "cache_read": u.cache_read, "cache_write": u.cache_write, "runs": u.runs})
    };
    let week = db.usage_by_model(week_start).unwrap_or_default();
    db.usage_by_model(0)
        .unwrap_or_default()
        .iter()
        .map(|t| {
            let w = week.iter().find(|w| w.kind == t.kind && w.model == t.model);
            json!({"kind": t.kind, "model": t.model, "week": sums(w), "total": sums(Some(t))})
        })
        .collect()
}

async fn bootstrap(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    // The desktop app says what kind of computer it is ("Mac"), for devices paired before that was saved.
    if let (Some(id), Some(platform)) = (&who.0, q.get("platform").map(|p| truncate_chars(p.trim(), 30)).filter(|p| !p.is_empty())) {
        let changed = {
            let mut cfg = st.config.write().await;
            match cfg.devices.iter_mut().find(|d| &d.id == id && d.platform != platform) {
                Some(d) => {
                    d.platform = platform;
                    true
                }
                None => false,
            }
        };
        if changed {
            st.save_config().await?;
        }
    }
    let bots = all_bots(&st).await?;
    let (settings, fk) = {
        let cfg = st.config.read().await;
        let hash = match &who.0 {
            None => sha256_hex(&cfg.token),
            Some(id) => cfg.devices.iter().find(|d| &d.id == id).map(|d| d.token_hash.clone()).unwrap_or_default(),
        };
        (cfg.settings_json(), file_key(&hash))
    };
    let computer = computer_json(&st).await;
    Ok(Json(json!({
        "bots": bots,
        "settings": settings,
        "computer": computer,
        "usage": usage_json(&st),
        "version": crate::VERSION,
        "file_key": fk,
    })))
}

async fn list_bots(State(st): State<Shared>) -> ApiResult<Json<Vec<Bot>>> {
    Ok(Json(all_bots(&st).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct BotBody {
    name: Option<String>,
    color: Option<String>,
    shape: Option<String>,
    instructions: Option<String>,
    model: Option<String>,
    hidden: Option<bool>,
    label: Option<String>,
    pinned: Option<bool>,
    notifications: Option<bool>,
    /// Group chats only: the member Bots.
    members: Option<Vec<String>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct GroupBody {
    name: String,
    members: Vec<String>,
}

async fn create_group(State(st): State<Shared>, Json(b): Json<GroupBody>) -> ApiResult<Json<Bot>> {
    let g = crate::group::create(&st, &b.name, &b.members).await.map_err(|e| bad(&e))?;
    Ok(Json(st.bot_view(g).await))
}

async fn create_bot(State(st): State<Shared>, Json(b): Json<BotBody>) -> ApiResult<Json<Bot>> {
    let name = b.name.unwrap_or_default();
    if name.trim().is_empty() {
        return Err(bad("Give your bot a name"));
    }
    let nb = crate::bots::NewBot {
        name,
        color: b.color.unwrap_or_default(),
        shape: b.shape.unwrap_or_default(),
        instructions: b.instructions.unwrap_or_default(),
        model: b.model.unwrap_or_default(),
        label: b.label.unwrap_or_default(),
    };
    let bot = crate::bots::create(&st, &nb).await?;
    crate::bots::say_hello(&st, &bot, "").await;
    Ok(Json(bot))
}

async fn patch_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<BotBody>) -> ApiResult<Json<Bot>> {
    let mut bot = get_bot(&st, &id).await?;
    if bot.is_group() {
        let mut g = crate::group::update(&st, &id, b.name, b.members).await.map_err(|e| bad(&e))?;
        if let Some(v) = b.pinned { g.pinned = v; }
        if let Some(v) = b.notifications { g.notifications = v; }
        st.db.upsert_bot(&g)?;
        let g = st.bot_view(g).await;
        st.emit("bot.updated", json!({ "bot": g }));
        return Ok(Json(g));
    }
    if let Some(n) = b.name {
        if n.trim().is_empty() {
            return Err(bad("Give your bot a name"));
        }
        bot.name = n.trim().to_string();
    }
    if let Some(v) = b.color { bot.color = v; }
    if let Some(v) = b.shape { bot.shape = v; }
    if let Some(v) = b.instructions { bot.instructions = v; }
    if let Some(v) = b.model { bot.model = v; }
    if let Some(v) = b.hidden { bot.hidden = v; }
    if let Some(v) = b.label { bot.label = crate::util::truncate_chars(v.trim(), 60); }
    if let Some(v) = b.pinned { bot.pinned = v; }
    if let Some(v) = b.notifications { bot.notifications = v; }
    st.db.upsert_bot(&bot)?;
    let bot = st.bot_view(bot).await;
    st.emit("bot.updated", json!({ "bot": bot }));
    Ok(Json(bot))
}

async fn delete_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    if get_bot(&st, &id).await?.is_group() {
        crate::group::delete(&st, &id).await.map_err(|e| bad(&e))?;
        return Ok(Json(json!({ "ok": true })));
    }
    crate::bots::delete(&st, &id).await.map_err(|e| bad(&e))?;
    Ok(Json(json!({ "ok": true })))
}

async fn reset_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let mut bot = get_bot(&st, &id).await?;
    if bot.is_group() {
        crate::group::forget_history(&st, &bot).await;
    }
    runner::stop(&st, &id).await;
    st.db.clear_messages(&id)?;
    bot.session_id.clear();
    bot.last_preview.clear();
    bot.unread = 0;
    st.db.upsert_bot(&bot)?;
    st.emit("messages.cleared", json!({ "bot_id": id }));
    st.emit_bot(&id).await;
    Ok(Json(json!({ "ok": true })))
}

async fn read_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let mut bot = get_bot(&st, &id).await?;
    st.db.mark_routines_read(&id);
    if bot.unread != 0 {
        bot.unread = 0;
        st.db.upsert_bot(&bot)?;
        st.emit_bot(&id).await;
    }
    Ok(Json(json!({ "ok": true })))
}

/// "Mark as Unread" in the sidebar menu.
async fn unread_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let mut bot = get_bot(&st, &id).await?;
    if bot.unread == 0 {
        bot.unread = 1;
        st.db.upsert_bot(&bot)?;
        st.emit_bot(&id).await;
    }
    Ok(Json(json!({ "ok": true })))
}

async fn list_messages(
    State(st): State<Shared>,
    UrlPath(id): UrlPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Json<Vec<Message>>> {
    let before = q.get("before").and_then(|s| s.parse().ok());
    let limit = q.get("limit").and_then(|s| s.parse().ok()).unwrap_or(200).clamp(1, 1000);
    Ok(Json(st.db.list_messages(&id, before, limit)?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SendBody {
    text: String,
    attachments: Vec<Value>,
    /// The message the user is replying to (its id), if any.
    reply_to: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReactBody {
    emoji: String,
    /// false = take the reaction back
    on: bool,
}

/// The user tapped an emoji on a message, or tapped their own again to remove it.
async fn react_message(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<ReactBody>) -> ApiResult<Json<Message>> {
    Ok(Json(crate::reactions::user_react(&st, &id, &b.emoji, b.on).await.map_err(|e| bad(&e))?))
}

async fn send_message(
    State(st): State<Shared>,
    UrlPath(id): UrlPath<String>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(b): Json<SendBody>,
) -> ApiResult<Json<Message>> {
    // Which device the user wrote from ("" = this computer's own app), for `runner::device_note`.
    st.db.kv_set(&runner::from_device_key(&id), who.0.as_deref().unwrap_or(""));
    Ok(Json(post_user_message(&st, &id, b, None).await?))
}

/// `only`: in a group chat, the one Bot that should answer (the user answered its question).
async fn post_user_message(st: &Shared, id: &str, b: SendBody, only: Option<&str>) -> ApiResult<Message> {
    let st = st.clone();
    let id = id.to_string();
    let mut bot = get_bot(&st, &id).await?;
    let text = b.text.trim().to_string();
    if text.is_empty() && b.attachments.is_empty() {
        return Err(bad("Type a message first"));
    }
    let reply = if b.reply_to.is_empty() { None } else { crate::reactions::reply_meta(&st, &id, &b.reply_to) };
    let mut meta = json!({ "attachments": b.attachments });
    if let Some(r) = &reply {
        meta["reply_to"] = r.clone();
    }
    let m = Message {
        id: new_id(),
        bot_id: id.clone(),
        role: "user".into(),
        text: text.clone(),
        html: String::new(),
        status: "done".into(),
        meta,
        created_at: now_ms(),
    };
    st.db.upsert_message(&m)?;
    st.emit_message(true, &m);
    skip_open_questions(&st, &id);

    if bot.is_group() {
        bot.updated_at = now_ms();
        bot.last_preview = preview(&format!("You: {}", if text.is_empty() { "Sent a file" } else { &text }));
        bot.unread = 0;
        st.db.upsert_bot(&bot)?;
        st.emit_bot(&id).await;
        crate::group::user_posted(&st, &bot, &text, only).await;
        return Ok(m);
    }

    let mut prompt = crate::reactions::take_notes(&st, &id, &id);
    if let Some(r) = &reply {
        prompt.push_str(&crate::reactions::reply_note(r, &id));
    }
    // After "Edit and resend", the withdrawn message may still be in Claude Code's conversation.
    if let Some(old) = st.db.kv_get(&format!("withdrawn:{id}")) {
        st.db.kv_set(&format!("withdrawn:{id}"), "");
        if !old.is_empty() {
            prompt.push_str(&format!(
                "[oBot: The user withdrew their previous message (it failed) and sent the one below instead. Ignore the withdrawn one: \"{}\"]\n",
                crate::util::truncate_chars(&old, 300)
            ));
        }
    }
    prompt.push_str(&text);
    let files: Vec<String> = b
        .attachments
        .iter()
        .filter_map(|a| a.get("path").and_then(Value::as_str).map(str::to_string))
        .collect();
    if !files.is_empty() {
        prompt.push_str("\n\n[The user attached these files (paths are inside your working folder):]\n");
        for f in &files {
            prompt.push_str(&format!("- {f}\n"));
        }
    }

    bot.updated_at = now_ms();
    bot.last_preview = preview(if text.is_empty() { "Sent a file" } else { &text });
    bot.unread = 0;
    st.db.upsert_bot(&bot)?;
    st.emit_bot(&id).await;

    if runner::enqueue_user(&st, &id, prompt, &m.id).await {
        runner::skip_card_for(&st, &id, &m.id).await;
    }
    // Fresh from the database: if the bot is busy it's marked "Queued" (with a "Send now" button),
    // and the bot may already have picked it up again.
    Ok(st.db.get_message(&m.id)?.unwrap_or(m))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SteerBody {
    message_id: String,
}

/// "Send now" on a queued message: stop the current turn and send the waiting messages.
async fn steer_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<SteerBody>) -> ApiResult<Json<Value>> {
    get_bot(&st, &id).await?;
    Ok(Json(json!({ "ok": runner::steer(&st, &id, &b.message_id).await })))
}

/// "Try again" on an error card.
async fn retry_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    if get_bot(&st, &id).await?.is_group() {
        crate::group::retry(&st, &id).await.map_err(|e| bad(&e))?;
        return Ok(Json(json!({ "ok": true })));
    }
    runner::retry(&st, &id).await.map_err(|e| bad(&e))?;
    Ok(Json(json!({ "ok": true })))
}

/// "New conversation": Claude Code starts over; memory, files, routines and the chat stay.
async fn new_conversation(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    get_bot(&st, &id).await?;
    runner::stop(&st, &id).await;
    // Wait for a stopping run to finish, so it can't save its old conversation id afterwards.
    for _ in 0..100 {
        if !st.runs.lock().await.contains_key(&id) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let mut bot = get_bot(&st, &id).await?;
    bot.session_id.clear();
    st.db.upsert_bot(&bot)?;
    runner::add_event(
        &st,
        &id,
        "Started a new conversation. The Bot's memory, files, routines and settings are kept.",
        json!({"kind": "conversation-reset"}),
    );
    st.emit_bot(&id).await;
    Ok(Json(json!({ "ok": true })))
}

/// "Edit and resend": remove the last user message and everything after it from the chat, and
/// hand its text back for the message box.
async fn rollback_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    get_bot(&st, &id).await?;
    if st.runs.lock().await.contains_key(&id) {
        return Err(bad("Wait until the Bot is done, or stop it first"));
    }
    let msgs = st.db.last_exchange(&id)?;
    let Some(first) = msgs.first() else { return Err(bad("There's no message to edit")) };
    let (text, attachments) = (first.text.clone(), first.meta.get("attachments").cloned().unwrap_or(json!([])));
    let ids: Vec<String> = msgs.iter().map(|m| m.id.clone()).collect();
    for mid in &ids {
        st.db.delete_message(mid)?;
    }
    st.db.kv_set(&format!("withdrawn:{id}"), &text);
    st.emit("messages.deleted", json!({ "bot_id": id, "ids": ids }));
    Ok(Json(json!({ "text": text, "attachments": attachments })))
}

async fn stop_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    if st.db.get_bot(&id)?.is_some_and(|b| b.is_group()) {
        crate::group::stop(&st, &id).await;
        return Ok(Json(json!({ "ok": true })));
    }
    runner::stop(&st, &id).await;
    Ok(Json(json!({ "ok": true })))
}

fn safe_file_name(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let s: String = base
        .chars()
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    let s = s.trim().trim_start_matches('.').to_string();
    if s.is_empty() { "file".into() } else { s }
}

async fn upload(State(st): State<Shared>, UrlPath(id): UrlPath<String>, mut mp: Multipart) -> ApiResult<Json<Vec<Value>>> {
    let bot = get_bot(&st, &id).await?;
    let dir = PathBuf::from(&bot.workdir).join("uploads");
    tokio::fs::create_dir_all(&dir).await?;
    let mut out = vec![];
    while let Some(field) = mp.next_field().await.map_err(|e| bad(&e.to_string()))? {
        let Some(fname) = field.file_name().map(safe_file_name) else { continue };
        let data = field.bytes().await.map_err(|e| bad(&e.to_string()))?;
        let (stem, ext) = match fname.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
            _ => (fname.clone(), String::new()),
        };
        let mut name = fname.clone();
        let mut n = 2;
        while dir.join(&name).exists() {
            name = format!("{stem}-{n}{ext}");
            n += 1;
        }
        tokio::fs::write(dir.join(&name), &data).await?;
        let rel = format!("uploads/{name}");
        let mime = mime_guess::from_path(&name).first_or_octet_stream().to_string();
        out.push(json!({
            "name": name,
            "path": rel,
            "mime": mime,
            "size": data.len(),
            "url": format!("/api/bots/{id}/files/{}", crate::util::url_path(&rel)),
        }));
    }
    Ok(Json(out))
}

async fn get_file(State(st): State<Shared>, UrlPath((id, path)): UrlPath<(String, String)>) -> ApiResult<Response> {
    let bot = get_bot(&st, &id).await?;
    let root = std::fs::canonicalize(&bot.workdir)?;
    let full = std::fs::canonicalize(root.join(&path)).map_err(|_| not_found("No such file"))?;
    if !full.starts_with(&root) || !full.is_file() {
        return Err(not_found("No such file"));
    }
    let bytes = tokio::fs::read(&full).await?;
    let mime = mime_guess::from_path(&full).first_or_octet_stream().to_string();
    Ok(([(header::CONTENT_TYPE, mime)], bytes).into_response())
}

// ---------------------------------------------------------------- approvals

#[derive(Deserialize)]
struct InternalApprove {
    bot_id: String,
    tool_name: String,
    #[serde(default)]
    input: Value,
}

/// Shorten huge strings (e.g. a whole file being written) before showing them in the chat.
fn trim_value(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(truncate_chars(s, 1500)),
        Value::Array(a) => Value::Array(a.iter().take(50).map(trim_value).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), trim_value(v))).collect()),
        other => other.clone(),
    }
}

fn rule_for(tool: &str, input: &Value) -> String {
    match tool {
        "Bash" | "PowerShell" => {
            let cmd = input.get("command").and_then(Value::as_str).unwrap_or("");
            format!("{tool}({cmd})")
        }
        "WebFetch" => {
            let url = input.get("url").and_then(Value::as_str).unwrap_or("");
            let host = url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or("");
            if host.is_empty() { tool.into() } else { format!("WebFetch(domain:{host})") }
        }
        _ => tool.to_string(),
    }
}

/// Called by the MCP helper. Shows an approval card and waits for the user's answer.
async fn internal_approve(State(st): State<Shared>, Json(b): Json<InternalApprove>) -> ApiResult<Json<Value>> {
    let allowed = match decide(&st, &b.bot_id, &b.tool_name, &b.input, None).await {
        Err(e) if e.to_string() == NO_ANSWER => return Ok(Json(json!({ "behavior": "deny", "message": NO_ANSWER }))),
        other => other?,
    };
    Ok(Json(if allowed {
        json!({ "behavior": "allow", "updatedInput": b.input })
    } else {
        json!({ "behavior": "deny", "message": "The user said no to this action. Don't retry it; ask them in the chat if you're unsure what to do." })
    }))
}

/// Does a Settings › Permissions rule ("Bash", "Bash(npm test)", "Bash(npm run:*)") allow this command?
pub(crate) fn rule_allows(rules: &[String], tool: &str, command: &str) -> bool {
    rules.iter().any(|r| {
        let r = r.trim();
        if r == tool {
            return true;
        }
        let Some(inner) = r.strip_prefix(tool).and_then(|x| x.strip_prefix('(')).and_then(|x| x.strip_suffix(')')) else {
            return false;
        };
        match inner.strip_suffix(":*") {
            // A prefix rule never covers chained or redirected commands ("git log; rm -rf ~").
            Some(_) if command.contains([';', '&', '|', '\n', '\r', '`', '<', '>']) || command.contains("$(") => false,
            Some(prefix) => command == prefix || command.starts_with(&format!("{prefix} ")),
            None => command == inner,
        }
    })
}

/// oBot's own permission check for an action a Bot asks for outside Claude Code (for example a
/// background job): permission mode, saved rules, auto-review, then an Allow / Deny card.
/// `always_ask`: the action runs outside the sandbox the saved rules were meant for, so skip the
/// rules and auto-review and always show the card (without "Always allow").
pub(crate) async fn check_permission(st: &Shared, bot_id: &str, tool_name: &str, input: &Value, always_ask: bool) -> anyhow::Result<bool> {
    check_permission_at(st, bot_id, tool_name, input, always_ask, None).await
}

/// Where an action runs when it isn't on this computer: one of the user's own computers
/// (user_computers.rs). The card names it, and auto-review judges by its folders.
pub struct Place {
    /// "proled"
    pub name: String,
    /// "Mac", "Windows PC"
    pub kind: String,
    /// The folders the Bot may use there; the first is its own.
    pub folders: Vec<String>,
    /// A folder there that isn't open to Bots yet and that this action needs: the card opens it.
    pub open: Option<String>,
}

/// `check_permission` for an action that runs at `place` (None = on this computer).
pub(crate) async fn check_permission_at(st: &Shared, bot_id: &str, tool_name: &str, input: &Value, always_ask: bool, place: Option<&Place>) -> anyhow::Result<bool> {
    let cfg = st.config.read().await.clone();
    let command = input.get("command").and_then(Value::as_str).unwrap_or("");
    if cfg.permission_mode == "never" {
        return Ok(false);
    }
    // Only the user, in the oBot app on that computer, can open a folder there: no rule or setting
    // can, so this always shows the card.
    if let Some((p, folder)) = place.and_then(|p| p.open.as_deref().map(|f| (p, f))) {
        let summary = runner::tool_summary(tool_name, input, false);
        let reason = format!("{folder} isn't open to Bots on {} yet. Allowing opens it to every Bot there.", p.name);
        return ask_approval(st, bot_id, tool_name, &summary, input, "", &reason, place).await;
    }
    if cfg.permission_mode == "allow_all" {
        return Ok(true);
    }
    if always_ask {
        let summary = runner::tool_summary(tool_name, input, false);
        let reason = "This runs outside the Bot's sandbox, so oBot always asks.";
        return ask_approval(st, bot_id, tool_name, &summary, input, "", reason, place).await;
    }
    if rule_allows(&cfg.allow_rules, tool_name, command) {
        return Ok(true);
    }
    decide(st, bot_id, tool_name, input, place).await
}

/// Auto-review, then (if it doesn't wave the action through) an Allow / Deny card.
async fn decide(st: &Shared, bot_id: &str, tool_name: &str, input: &Value, place: Option<&Place>) -> anyhow::Result<bool> {
    let b = InternalApprove { bot_id: bot_id.to_string(), tool_name: tool_name.to_string(), input: input.clone() };
    let summary = runner::tool_summary(&b.tool_name, &b.input, false);

    // What the status line says now (for example "2 helpers working"), to put back once the
    // action may run: nothing else would change it while a helper carries on.
    let before = st.activity.lock().unwrap_or_else(|e| e.into_inner()).get(bot_id).cloned();

    // Auto-review: let a fast model wave through routine actions so the user isn't pestered.
    let cfg = st.config.read().await.clone();
    let mut verdict = None;
    if cfg.auto_review {
        if let Ok(Some(bot)) = st.db.get_bot(&b.bot_id) {
            runner::set_activity(&st, &b.bot_id, Some(("thinking", "Checking the action"))).await;
            // What the user said in the chat this turn is in: the group's when the Bot answers there.
            let recent = st.db.recent_user_texts(&st.chat_of(&b.bot_id).0, crate::review::RECENT_MESSAGES);
            verdict = crate::review::review(&cfg, &st, &bot, place, &recent, &b.tool_name, &b.input).await;
            if let Some(v) = &verdict {
                if v.allow {
                    tracing::info!("auto-review allowed {} for {}: {}", b.tool_name, bot.name, v.reason);
                    runner::restore_activity(st, bot_id, before, "Checking the action").await;
                    return Ok(true);
                }
            }
        }
    }
    let proposed_rule = verdict
        .as_ref()
        .map(|v| v.proposed_rule.clone())
        .filter(|r| !r.trim().is_empty())
        .unwrap_or_else(|| crate::review::fallback_rule(&b.tool_name, &b.input));
    let proposed_rule = rule_at(proposed_rule, place, cfg.auto_review);
    let reason = verdict.as_ref().map(|v| v.reason.clone()).unwrap_or_default();
    let allowed = ask_approval(st, &b.bot_id, &b.tool_name, &summary, &b.input, &proposed_rule, &reason, place).await?;
    if allowed {
        runner::restore_activity(st, bot_id, before, "Working").await;
    }
    Ok(allowed)
}

/// "Always allow" for an action on one of the user's own computers saves only this plain-language
/// rule, which auto-review reads: so it names that computer (or it would also wave through the same
/// thing here), and isn't offered while auto-review is off (it would do nothing).
fn rule_at(rule: String, place: Option<&Place>, auto_review: bool) -> String {
    match place {
        None => rule,
        Some(_) if !auto_review => String::new(),
        Some(p) if rule.to_lowercase().contains(&p.name.to_lowercase()) => rule,
        Some(p) => format!("{} on {}", rule.trim_end_matches('.'), p.name),
    }
}

/// Show an Allow / Deny card in the bot's chat and wait for the user's answer.
/// An empty `proposed_rule` hides "Always allow". Returns false if the run ends first.
/// `place`: the user's own computer the action runs on, named on the card (None = this computer).
pub(crate) async fn ask_approval(
    st: &Shared,
    bot_id: &str,
    tool_name: &str,
    summary: &str,
    input: &Value,
    proposed_rule: &str,
    reason: &str,
    place: Option<&Place>,
) -> anyhow::Result<bool> {
    let approval_id = new_id();
    let mut m = Message {
        id: new_id(),
        bot_id: bot_id.to_string(),
        role: "approval".into(),
        text: summary.to_string(),
        html: String::new(),
        status: "pending".into(),
        meta: json!({
            "approval_id": approval_id,
            "tool_name": tool_name,
            "summary": summary,
            "input": trim_value(input),
            "proposed_rule": proposed_rule,
            "reason": reason,
            "where": place.map(|p| json!({ "name": p.name, "kind": p.kind, "open": p.open })),
        }),
        created_at: now_ms(),
    };
    // In a group chat the card shows there.
    st.route(&mut m);
    st.db.upsert_message(&m)?;
    st.emit_message(true, &m);
    if let Ok(Some(mut bot)) = st.db.get_bot(&m.bot_id) {
        bot.last_preview = format!("Needs your OK: {}", preview(summary));
        bot.updated_at = now_ms();
        bot.unread += 1;
        let _ = st.db.upsert_bot(&bot);
        st.emit_bot(&m.bot_id).await;
    }
    if st.is_running(bot_id).await {
        runner::set_activity(st, bot_id, Some(("waiting_for_you", "Waiting for your OK"))).await;
    }

    let card_id = m.id.clone();
    let (tx, rx) = oneshot::channel();
    st.approvals.lock().await.insert(
        approval_id.clone(),
        PendingApproval {
            bot_id: bot_id.to_string(),
            message_id: m.id.clone(),
            tool_name: tool_name.to_string(),
            input: input.clone(),
            reply: tx,
        },
    );
    match tokio::time::timeout(Duration::from_millis(APPROVAL_WAIT_MS), rx).await {
        Ok(answer) => Ok(answer.unwrap_or(false)),
        // Nobody answered: the card expires, so the Bot isn't stuck waiting (a routine at night, the
        // user away) and can say what it needs.
        Err(_) => {
            st.approvals.lock().await.remove(&approval_id);
            if let Ok(Some(mut card)) = st.db.get_message(&card_id) {
                card.status = "expired".into();
                if st.db.upsert_message(&card).is_ok() {
                    st.emit_message(false, &card);
                }
            }
            Err(anyhow::anyhow!(NO_ANSWER))
        }
    }
}

/// How long an Allow / Deny card waits for the user.
#[cfg(not(test))]
const APPROVAL_WAIT_MS: u64 = 10 * 60 * 1000;
#[cfg(test)]
const APPROVAL_WAIT_MS: u64 = 300;
/// What the Bot is told when the user didn't answer a card in time.
pub const NO_ANSWER: &str = "No answer from the user within 10 minutes, so this wasn't done. Tell them in one line what \
     you need them to allow, and end your turn; they can ask you to try again.";

#[derive(Deserialize)]
struct Decision {
    decision: String,
}

async fn decide_approval(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(d): Json<Decision>) -> ApiResult<Json<Value>> {
    let p = st
        .approvals
        .lock()
        .await
        .remove(&id)
        .ok_or_else(|| not_found("This request already ended"))?;
    let allow = d.decision == "allow" || d.decision == "always";
    if d.decision == "always" {
        // An oBot tool can't be a Claude Code rule (it would allow all of the tool): only the card's
        // plain-language rule is saved for it.
        let rule = if p.tool_name.starts_with("mcp__obot__") { String::new() } else { rule_for(&p.tool_name, &p.input) };
        let proposed = st
            .db
            .get_message(&p.message_id)
            .ok()
            .flatten()
            .and_then(|m| m.meta.get("proposed_rule").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default();
        {
            let mut cfg = st.config.write().await;
            // A command of several lines is allowed this once; it can't be saved as a rule.
            if crate::config::usable_rule(&rule) && !cfg.allow_rules.contains(&rule) {
                cfg.allow_rules.push(rule);
            }
            let proposed = proposed.trim().to_string();
            if !proposed.is_empty() && !cfg.review_allow.contains(&proposed) && cfg.review_allow.len() < 20 {
                cfg.review_allow.push(proposed);
            }
        }
        st.save_config().await?;
        let settings = st.config.read().await.settings_json();
        st.emit("settings.updated", json!({ "settings": settings }));
    }
    if let Ok(Some(mut m)) = st.db.get_message(&p.message_id) {
        m.status = if allow { "allowed" } else { "denied" }.into();
        // "allow" | "always" | "deny", so the card can show "Always allowed" after a reload.
        if let Some(o) = m.meta.as_object_mut() {
            o.insert("decision".into(), json!(d.decision));
        }
        st.db.upsert_message(&m)?;
        st.emit_message(false, &m);
    }
    if st.is_running(&p.bot_id).await {
        let label = if allow { "Working" } else { "Thinking" };
        runner::set_activity(&st, &p.bot_id, Some((if allow { "working" } else { "thinking" }, label))).await;
    }
    let _ = p.reply.send(allow);
    Ok(Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------- oBot tools, widgets, routines, memories, pages

#[derive(Deserialize)]
struct ToolCall {
    bot_id: String,
    name: String,
    #[serde(default)]
    arguments: Value,
}

async fn internal_tool(State(st): State<Shared>, Json(c): Json<ToolCall>) -> Json<Value> {
    let r = crate::tools::call(&st, &c.bot_id, &c.name, &c.arguments).await;
    let image = r.image.map(|(data, mime)| json!({ "data": data, "mime": mime }));
    Json(json!({ "text": r.text, "is_error": r.is_error, "image": image }))
}

// ---------------------------------------------------------------- the user's own computers (user_computers.rs, this_computer.rs)

/// The paired device a `/api/my-computer/*` request comes from. The owner token (this computer's own
/// app, and the Bots' helper) is refused: a computer speaks only for itself.
fn computer_device(who: &AuthDevice) -> ApiResult<&str> {
    who.0.as_deref().ok_or_else(|| ApiError(StatusCode::FORBIDDEN, "Only a paired computer's oBot app can use this.".into()))
}

async fn my_computer_hello(State(st): State<Shared>, axum::Extension(who): axum::Extension<AuthDevice>, Json(b): Json<Value>) -> ApiResult<Json<Value>> {
    crate::user_computers::hello(&st, computer_device(&who)?, &b).await;
    Ok(Json(json!({ "ok": true })))
}

async fn my_computer_poll(State(st): State<Shared>, axum::Extension(who): axum::Extension<AuthDevice>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Json<Value>> {
    let wait = q.get("wait").and_then(|w| w.parse().ok()).unwrap_or(25);
    Ok(Json(crate::user_computers::poll(&st, computer_device(&who)?, wait).await))
}

async fn my_computer_reply(State(st): State<Shared>, axum::Extension(who): axum::Extension<AuthDevice>, Json(b): Json<Value>) -> ApiResult<Json<Value>> {
    crate::user_computers::reply(&st, computer_device(&who)?, &b);
    Ok(Json(json!({ "ok": true })))
}

async fn my_computer_job_done(State(st): State<Shared>, axum::Extension(who): axum::Extension<AuthDevice>, Json(b): Json<Value>) -> ApiResult<Json<Value>> {
    crate::user_computers::job_done(&st, computer_device(&who)?, &b).await;
    Ok(Json(json!({ "ok": true })))
}

async fn my_computer_file_in(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    UrlPath(id): UrlPath<String>,
    body: axum::body::Body,
) -> ApiResult<Json<Value>> {
    let device = computer_device(&who)?;
    let bytes = axum::body::to_bytes(body, crate::this_computer::MAX_FILE_BYTES as usize).await.map_err(|_| bad("That file is too big."))?;
    crate::user_computers::file_in(&st, device, &id, &bytes).await.map_err(|e| bad(&e))?;
    Ok(Json(json!({ "ok": true, "size": bytes.len() })))
}

async fn my_computer_file_out(State(st): State<Shared>, axum::Extension(who): axum::Extension<AuthDevice>, UrlPath(id): UrlPath<String>) -> ApiResult<Response> {
    let bytes = crate::user_computers::file_out(&st, computer_device(&who)?, &id).await.map_err(|e| bad(&e))?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response())
}

/// Home server: "Let Bots work on this Mac" (this computer's own app only).
async fn get_this_computer(State(st): State<Shared>, axum::Extension(who): axum::Extension<AuthDevice>) -> ApiResult<Json<Value>> {
    if who.0.is_some() {
        return Err(ApiError(StatusCode::FORBIDDEN, "Look at this on the computer itself.".into()));
    }
    Ok(Json(crate::this_computer::view(&st).await))
}

async fn put_this_computer(State(st): State<Shared>, axum::Extension(who): axum::Extension<AuthDevice>, Json(b): Json<Value>) -> ApiResult<Json<Value>> {
    if who.0.is_some() {
        return Err(ApiError(StatusCode::FORBIDDEN, "Change this on the computer itself.".into()));
    }
    Ok(Json(crate::this_computer::update(&st, &b).await.map_err(|e| bad(&e))?))
}

// ---------------------------------------------------------------- bot screens (screen.rs)

static SCREEN_SETUP_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Are bot screens possible here, and is everything installed?
async fn screens_status(State(st): State<Shared>) -> Json<Value> {
    let cfg = st.config.read().await.clone();
    let mut v = crate::screen::status(&cfg).await;
    v["setup_running"] = json!(SCREEN_SETUP_RUNNING.load(std::sync::atomic::Ordering::SeqCst));
    v["running"] = json!(st.screens.running_ids().await);
    Json(v)
}

/// Install what screens need (takes a few minutes). Progress arrives as "screens.setup" events.
async fn screens_setup(State(st): State<Shared>) -> ApiResult<Json<Value>> {
    crate::screen::platform_ok().map_err(|e| bad(&e))?;
    if SCREEN_SETUP_RUNNING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return Ok(Json(json!({ "started": false, "running": true })));
    }
    st.emit("screens.setup", json!({ "state": "running" }));
    let st2 = st.clone();
    tokio::spawn(async move {
        let cfg = st2.config.read().await.clone();
        let result = crate::screen::setup(&cfg).await;
        SCREEN_SETUP_RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
        match result {
            Ok(log) => st2.emit("screens.setup", json!({ "state": "done", "log": log })),
            Err(e) => st2.emit("screens.setup", json!({ "state": "error", "error": e })),
        }
    });
    Ok(Json(json!({ "started": true })))
}

async fn bot_screen(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    st.db.get_bot(&id)?.ok_or_else(|| not_found("No such bot"))?;
    let supported = crate::screen::platform_ok();
    Ok(Json(json!({
        "supported": supported.is_ok(),
        "reason": supported.err(),
        "running": st.screens.is_running(&id).await,
        "width": crate::screen::WIDTH,
        "height": crate::screen::HEIGHT,
        "mode": if crate::screen::is_cdp() { "cdp" } else { "vnc" },
    })))
}

/// Start (or reuse) the bot's screen. The password is what the viewer needs to connect.
async fn bot_screen_start(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    st.db.get_bot(&id)?.ok_or_else(|| not_found("No such bot"))?;
    let info = st.screens.ensure(&st, &id).await.map_err(|e| bad(&e))?;
    Ok(Json(json!({
        "running": true,
        "password": info.password,
        "width": crate::screen::WIDTH,
        "height": crate::screen::HEIGHT,
        "mode": if crate::screen::is_cdp() { "cdp" } else { "vnc" },
    })))
}

async fn bot_screen_stop(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    st.screens.stop(&st, &id).await;
    Ok(Json(json!({ "running": false })))
}

/// Live view: noVNC (Windows/Linux) or CDP screencast (macOS).
async fn bot_screen_ws(State(st): State<Shared>, UrlPath(id): UrlPath<String>, ws: WebSocketUpgrade) -> ApiResult<Response> {
    st.db.get_bot(&id)?.ok_or_else(|| not_found("No such bot"))?;
    let info = st.screens.ensure(&st, &id).await.map_err(|e| bad(&e))?;
    if crate::screen::is_cdp() {
        Ok(ws
            .protocols(["obot", "binary"])
            .max_message_size(64 * 1024 * 1024)
            .on_upgrade(move |socket| crate::screen::proxy_cdp(st, id, socket)))
    } else {
        Ok(ws
            .protocols(["binary"])
            .max_message_size(64 * 1024 * 1024)
            .on_upgrade(move |socket| crate::screen::proxy(st, id, socket, info.port)))
    }
}

#[derive(Deserialize)]
struct Answer {
    value: String,
}

/// The user wrote a message instead of answering: the chat's open question cards are closed as
/// skipped (an answer tapped on a card is saved on it first, so that card isn't open any more).
fn skip_open_questions(st: &Shared, chat: &str) {
    let open = st.db.list_messages(chat, None, 100).unwrap_or_default().into_iter().filter(|m| m.role == "widget" && crate::tools::card_open(m));
    for mut q in open {
        q.status = "skipped".into();
        if st.db.upsert_message(&q).is_ok() {
            st.emit_message(false, &q);
        }
    }
}

/// The user tapped a quick-reply button (or typed a custom answer) on an ask_user card.
async fn answer_widget(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(a): Json<Answer>) -> ApiResult<Json<Message>> {
    let mut m = st.db.get_message(&id)?.ok_or_else(|| not_found("No such question"))?;
    if m.role != "widget" {
        return Err(bad("That message isn't a question"));
    }
    if !m.meta["answer"].is_null() {
        return Err(bad("Already answered"));
    }
    if m.status == "skipped" || m.status == "closed" {
        return Err(bad("This question was closed"));
    }
    let value = a.value.trim().to_string();
    if value.is_empty() {
        return Err(bad("Pick an answer"));
    }
    m.meta["answer"] = json!(value);
    st.db.upsert_message(&m)?;
    st.emit_message(false, &m);
    let speaker = m.meta.get("speaker").and_then(Value::as_str).map(str::to_string);
    let user = post_user_message(&st, &m.bot_id, SendBody { text: value, attachments: vec![], reply_to: String::new() }, speaker.as_deref()).await?;
    Ok(Json(user))
}

async fn list_routines(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<Value>>> {
    Ok(Json(st.db.routines_for(Some(&id))?.iter().map(|r| routine_detail(&st, r)).collect()))
}

/// A routine for the app: also its playbook and how its latest run went (`runner::run_routine`).
fn routine_detail(st: &Shared, r: &crate::db::Routine) -> Value {
    let mut v = crate::routines::routine_json(r);
    v["playbook"] = json!(r.playbook);
    v["playbook_stale"] = json!(!r.playbook.trim().is_empty() && crate::routines::playbook_stale(r));
    v["last"] = st.db.kv_get(&format!("{}{}", runner::ROUTINE_LAST, r.id)).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    v
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RoutinePatch {
    name: Option<String>,
    prompt: Option<String>,
    schedule: Option<Value>,
    enabled: Option<bool>,
    /// "" = Settings › Routine model.
    model: Option<String>,
    /// Edited by the user: taken as right for the routine's instruction as it is now.
    playbook: Option<String>,
}

async fn patch_routine(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(p): Json<RoutinePatch>) -> ApiResult<Json<Value>> {
    let mut r = st.db.get_routine(&id)?.ok_or_else(|| not_found("No such routine"))?;
    if let Some(v) = p.name { r.name = v.trim().to_string(); }
    if let Some(v) = p.prompt { r.prompt = v.trim().to_string(); }
    if let Some(v) = p.schedule { r.schedule = crate::routines::validate(&v).map_err(|e| bad(&e))?; }
    if let Some(v) = p.enabled { r.enabled = v; r.unread_runs = 0; }
    if let Some(v) = p.model { r.model = model_name(&v)?; }
    r.next_run_at = if r.enabled { crate::routines::next_run(&r.schedule, now_ms()) } else { None };
    st.db.upsert_routine(&r)?;
    if let Some(v) = p.playbook {
        let v = truncate_chars(v.trim(), crate::routines::MAX_PLAYBOOK);
        st.db.set_playbook(&r.id, &v, &r.prompt, &r.bot_id)?;
        r.playbook = v;
        r.playbook_prompt = r.prompt.clone();
        r.playbook_bot = r.bot_id.clone();
    }
    st.emit("routines.updated", json!({ "bot_id": r.bot_id }));
    Ok(Json(routine_detail(&st, &r)))
}

/// "Test routine": run it once right now.
async fn run_routine_now(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let r = st.db.get_routine(&id)?.ok_or_else(|| not_found("No such routine"))?;
    runner::add_event(&st, &r.bot_id, &format!("Testing routine: {}", r.name), json!({"kind": "routine-run", "routine_id": r.id}));
    runner::enqueue_routine(&st, &r.bot_id, &r.id, true).await;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_routine(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    if let Some(r) = st.db.get_routine(&id)? {
        st.db.delete_routine(&id)?;
        st.emit("routines.updated", json!({ "bot_id": r.bot_id }));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn list_memories(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    Ok(Json(json!(st.db.memories_for(&id)?)))
}

async fn delete_memory(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    st.db.delete_memory(&id)?;
    st.emit("memories.updated", json!({}));
    Ok(Json(json!({ "ok": true })))
}

/// Pages made by bots (show_page). The random id is the key; the page runs sandboxed in its own origin.
async fn get_page(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    if id.len() != 32 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match tokio::fs::read(st.data_dir.join("pages").join(format!("{id}.html"))).await {
        // oBot's look, the icons, and the script that tells the chat how tall the page is (pages.rs).
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (header::CONTENT_SECURITY_POLICY, "sandbox allow-scripts allow-popups allow-forms"),
                (header::CACHE_CONTROL, "private, max-age=3600"),
            ],
            crate::pages::wrap(&String::from_utf8_lossy(&bytes)),
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A picture saved with a page (pages.rs). Like the page, the random id in the address is the key.
async fn get_page_picture(State(st): State<Shared>, UrlPath((id, file)): UrlPath<(String, String)>) -> Response {
    let hex = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit());
    let ok = id.len() == 32 && hex(&id) && file.split_once('.').is_some_and(|(name, ext)| hex(name) && ext.chars().all(|c| c.is_ascii_alphanumeric()));
    if !ok {
        return StatusCode::NOT_FOUND.into_response();
    }
    match tokio::fs::read(st.data_dir.join("pages").join(&id).join(&file)).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, mime_guess::from_path(&file).first_or_octet_stream().to_string()),
                // Opened on its own, a picture (an SVG can hold a script) gets no access to oBot.
                (header::CONTENT_SECURITY_POLICY, "sandbox".to_string()),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
                (header::CACHE_CONTROL, "private, max-age=86400".to_string()),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn make_main(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let bot = get_bot(&st, &id).await?;
    let old = st.db.kv_get("main_bot");
    st.db.kv_set("main_bot", &bot.id);
    if let Some(o) = old {
        st.emit_bot(&o).await;
    }
    st.emit_bot(&id).await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ImportBody {
    text: String,
}

/// "Bring memories into oBot": paste what another assistant knows about you; one fact per line.
async fn import_memories(State(st): State<Shared>, Json(b): Json<ImportBody>) -> ApiResult<Json<Value>> {
    let mut n = 0;
    for line in b.text.lines() {
        let fact = line.trim().trim_start_matches(|c: char| c == '-' || c == '*' || c == '•' || c.is_ascii_digit() || c == '.' || c == ')').trim();
        if fact.len() < 3 {
            continue;
        }
        st.db.add_memory(&crate::db::Memory {
            id: new_id()[..8].to_string(),
            bot_id: None,
            text: crate::util::truncate_chars(fact, 500),
            created_at: now_ms(),
            // Imports can be long, so they start in the searchable log; the next memory tidy-up
            // moves the lasting facts into the profile.
            tier: crate::db::LOG.into(),
        })?;
        n += 1;
        if n >= 300 {
            break;
        }
    }
    if n > 0 {
        st.db.kv_set(crate::memory_tidy::IMPORTED_KEY, &now_ms().to_string());
    }
    st.emit("memories.updated", json!({}));
    Ok(Json(json!({ "imported": n })))
}

fn skill_dir(bot: &Bot) -> PathBuf {
    crate::skills::dir(&bot.workdir)
}

/// Skills are Claude Code skills in the bot's folder: .claude/skills/<name>/SKILL.md
async fn list_skills(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<Value>>> {
    let bot = get_bot(&st, &id).await?;
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(skill_dir(&bot)) {
        for e in rd.flatten() {
            let text = std::fs::read_to_string(e.path().join("SKILL.md")).unwrap_or_default();
            if text.is_empty() {
                continue;
            }
            let (mut desc, mut body) = (String::new(), text.clone());
            if let Some(rest) = text.strip_prefix("---") {
                if let Some(end) = rest.find("\n---") {
                    for l in rest[..end].lines() {
                        if let Some(d) = l.trim().strip_prefix("description:") {
                            desc = d.trim().trim_matches('"').to_string();
                        }
                    }
                    body = rest[end + 4..].trim_start().to_string();
                }
            }
            out.push(json!({ "name": e.file_name().to_string_lossy(), "description": desc, "body": body }));
        }
    }
    out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(Json(out))
}

#[derive(Deserialize)]
struct SkillBody {
    #[serde(default)]
    description: String,
    body: String,
}

async fn put_skill(
    State(st): State<Shared>,
    UrlPath((id, name)): UrlPath<(String, String)>,
    Json(b): Json<SkillBody>,
) -> ApiResult<Json<Value>> {
    let bot = get_bot(&st, &id).await?;
    crate::skills::save(&bot.workdir, &name, &b.description, &b.body).map_err(|e| bad(&e))?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_skill(State(st): State<Shared>, UrlPath((id, name)): UrlPath<(String, String)>) -> ApiResult<Json<Value>> {
    let bot = get_bot(&st, &id).await?;
    if crate::skills::valid_name(&name) {
        let _ = std::fs::remove_dir_all(skill_dir(&bot).join(&name));
    }
    Ok(Json(json!({ "ok": true })))
}

/// Files library: what's in the bot's folder (newest first, skips hidden folders).
async fn list_library(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<Value>>> {
    let bot = get_bot(&st, &id).await?;
    let root = PathBuf::from(&bot.workdir);
    let mut out = vec![];
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            let Ok(md) = e.metadata() else { continue };
            if md.is_dir() {
                if stack.len() < 200 {
                    stack.push(e.path());
                }
                continue;
            }
            let rel = e.path().strip_prefix(&root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            let modified = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            out.push(json!({
                "name": name, "path": rel, "size": md.len(), "modified": modified,
                "mime": mime_guess::from_path(&name).first_or_octet_stream().to_string(),
                "url": format!("/api/bots/{id}/files/{}", crate::util::url_path(&rel)),
            }));
            if out.len() >= 2000 {
                break;
            }
        }
    }
    out.sort_by(|a, b| b["modified"].as_i64().cmp(&a["modified"].as_i64()));
    Ok(Json(out))
}

/// Add or replace one of the user's MCP servers.
async fn add_mcp_server(State(st): State<Shared>, Json(v): Json<Value>) -> ApiResult<Json<Value>> {
    let name = v.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if name.is_empty() || name == "obot" || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(bad("Give the server a name with letters, numbers, - or _"));
    }
    let kind = v.get("type").and_then(Value::as_str).unwrap_or("http");
    let entry = if kind == "http" {
        let url = v.get("url").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if !url.starts_with("https://") && !url.starts_with("http://") {
            return Err(bad("Enter the server's URL (https://...)"));
        }
        json!({"name": name, "type": "http", "url": url, "headers": v.get("headers").cloned().unwrap_or(json!({}))})
    } else {
        let command = v.get("command").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if command.is_empty() {
            return Err(bad("Enter the command that starts the server"));
        }
        json!({"name": name, "type": "stdio", "command": command,
               "args": v.get("args").cloned().unwrap_or(json!([])), "env": v.get("env").cloned().unwrap_or(json!({}))})
    };
    {
        let mut cfg = st.config.write().await;
        cfg.mcp_servers.retain(|s| s.get("name").and_then(Value::as_str) != Some(name.as_str()));
        cfg.mcp_servers.push(entry);
    }
    st.save_config().await?;
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

async fn remove_mcp_server(State(st): State<Shared>, UrlPath(name): UrlPath<String>) -> ApiResult<Json<Value>> {
    st.config
        .write()
        .await
        .mcp_servers
        .retain(|s| s.get("name").and_then(Value::as_str) != Some(name.as_str()));
    st.save_config().await?;
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

/// Updates › "Update Claude Code": runs `claude update` on the bots' computer.
async fn update_claude(State(st): State<Shared>) -> ApiResult<Json<Value>> {
    let path = st.config.read().await.claude_path.clone();
    let claude = crate::computer::find_claude(&path).ok_or_else(|| bad("Claude Code isn't installed on this computer"))?;
    let mut cmd = tokio::process::Command::new(claude);
    cmd.arg("update").stdin(std::process::Stdio::null()).kill_on_drop(true);
    crate::util::hide_console(&mut cmd);
    let out = tokio::time::timeout(Duration::from_secs(300), cmd.output())
        .await
        .map_err(|_| bad("The update took too long"))??;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    Ok(Json(json!({ "ok": out.status.success(), "output": crate::util::truncate_chars(text.trim(), 2000) })))
}

/// Settings › Updates: is there a newer oBot for this computer (GitHub Releases)?
async fn update_status() -> ApiResult<Json<Value>> {
    Ok(Json(tokio::task::spawn_blocking(|| crate::update::status(crate::VERSION)).await.map_err(|e| bad(&e.to_string()))?))
}

/// Install the newer oBot on this computer and start again (Windows, see update.rs). Working Bots
/// are stopped first; the app reconnects by itself once the new version is running.
async fn install_update(State(st): State<Shared>) -> ApiResult<Json<Value>> {
    let version = apply_update(&st).await.map_err(|e| bad(&e))?;
    Ok(Json(json!({ "ok": true, "version": version })))
}

/// Download and put in place the newest version, stop working Bots and restart under the supervisor.
async fn apply_update(st: &Shared) -> Result<String, String> {
    let version = tokio::task::spawn_blocking(|| crate::update::install(crate::VERSION)).await.map_err(|e| e.to_string())??;
    let running: Vec<String> = st.runs.lock().await.keys().cloned().collect();
    for id in &running {
        crate::runner::stop(st, id).await;
    }
    tracing::info!("updated to oBot {version}; starting again");
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        std::process::exit(crate::update::RESTART_CODE);
    });
    Ok(version)
}

/// Installs new versions by itself (Settings › Updates › Update automatically): checks a few
/// minutes after start and every few hours, and installs only while no Bot is working.
fn spawn_auto_update(st: Shared) {
    tokio::spawn(async move {
        let mut wait = Duration::from_secs(300);
        loop {
            tokio::time::sleep(wait).await;
            wait = Duration::from_secs(3 * 3600);
            if !st.config.read().await.auto_update {
                continue;
            }
            let found = tokio::task::spawn_blocking(|| crate::update::status(crate::VERSION)).await.unwrap_or_default();
            if found["can_install"] != true {
                continue;
            }
            if !st.runs.lock().await.is_empty() {
                wait = Duration::from_secs(600); // a Bot is working: try again soon
                continue;
            }
            match apply_update(&st).await {
                Ok(v) => tracing::info!("automatic update to oBot {v}"),
                Err(e) => tracing::warn!("automatic update failed: {e}"),
            }
        }
    });
}

/// Settings › General › Sign Out: signs Claude Code out on this computer.
async fn logout_claude(State(st): State<Shared>) -> ApiResult<Json<Value>> {
    let path = st.config.read().await.claude_path.clone();
    let claude = crate::computer::find_claude(&path).ok_or_else(|| bad("Claude Code isn't installed on this computer"))?;
    let mut cmd = tokio::process::Command::new(claude);
    cmd.args(["auth", "logout"]).stdin(std::process::Stdio::null()).kill_on_drop(true);
    crate::util::hide_console(&mut cmd);
    let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| bad("Signing out took too long"))??;
    crate::computer::forget_claude_info();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if !out.status.success() {
        return Err(bad(&format!("Couldn't sign out: {}", crate::util::truncate_chars(text.trim(), 300))));
    }
    Ok(Json(json!({ "ok": true, "output": crate::util::truncate_chars(text.trim(), 2000) })))
}

// ---------------------------------------------------------------- settings + vault

async fn get_settings(State(st): State<Shared>) -> Json<Value> {
    Json(st.config.read().await.settings_json())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SettingsBody {
    auth_mode: Option<String>,
    api_key: Option<String>,
    permission_mode: Option<String>,
    allow_rules: Option<Vec<String>>,
    default_model: Option<String>,
    effort: Option<String>,
    routine_model: Option<String>,
    routine_effort: Option<String>,
    workspace_root: Option<String>,
    claude_path: Option<String>,
    runner: Option<String>,
    wsl_distro: Option<String>,
    mac_sandbox: Option<bool>,
    auto_review: Option<bool>,
    auto_update: Option<bool>,
    review_allow: Option<Vec<String>>,
    review_ask: Option<Vec<String>>,
    protected_sites: Option<Vec<String>>,
    timezone: Option<String>,
}

/// The `permission_rules` tool: a Bot reads the plain-language rules auto-review uses, or changes
/// them for the user. A change that makes oBot stricter is made at once; one that makes it looser
/// waits for the user's OK on a card, whatever the permission mode, so a Bot can't loosen them itself.
pub(crate) async fn permission_rules(st: &Shared, bot_id: &str, args: &Value) -> Result<String, String> {
    let arg = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let (list, add, remove) = (arg("list"), arg("add"), arg("remove"));
    let (label, allow) = match list.as_str() {
        "auto_approve" => ("Auto-approve", true),
        "ask_first" => ("Ask first", false),
        _ => return Err("list must be \"auto_approve\" or \"ask_first\".".into()),
    };
    let read = |cfg: &crate::config::Config| if allow { cfg.review_allow.clone() } else { cfg.review_ask.clone() };
    let (current, on) = {
        let cfg = st.config.read().await;
        (read(&cfg), cfg.auto_review)
    };
    let off = if on { "" } else { " Auto-review is off (Settings › Permissions), so these rules do nothing until it's on." };
    if add.is_empty() && remove.is_empty() {
        let rows: Vec<String> = current.iter().map(|r| format!("- {r}")).collect();
        return Ok(if rows.is_empty() { format!("No {label} rules.{off}") } else { format!("{label} rules:\n{}{off}", rows.join("\n")) });
    }
    if !add.is_empty() && !remove.is_empty() {
        return Err("Add or remove one rule at a time.".into());
    }
    if !remove.is_empty() && !current.contains(&remove) {
        return Err(format!("There is no {label} rule “{remove}”. Call with only list to see their exact text."));
    }
    let change = |mut v: Vec<String>| {
        if add.is_empty() { v.retain(|r| *r != remove) } else { v.push(add.clone()) }
        clean_rules(v).map_err(|e| e.1)
    };
    if change(current.clone())? == current {
        return Ok(format!("“{add}” is already a {label} rule."));
    }
    // Looser: a new Auto-approve rule, or an Ask-first rule gone.
    if allow == !add.is_empty() {
        let summary = if allow { format!("Add to Auto-approve: “{add}”") } else { format!("Remove from Ask first: “{remove}”") };
        let input = json!({ "list": list, "add": add, "remove": remove });
        if !ask_approval(st, bot_id, "mcp__obot__permission_rules", &summary, &input, "", "", None).await.map_err(|e| e.to_string())? {
            return Err("The user said no, so the rules are unchanged. Don't ask again unless they bring it up.".into());
        }
    }
    {
        // Applied to the rules as they are now: the user may have changed them while the card waited.
        let mut cfg = st.config.write().await;
        let next = change(read(&cfg))?;
        if allow { cfg.review_allow = next } else { cfg.review_ask = next }
    }
    st.save_config().await.map_err(|e| e.to_string())?;
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    let done = if add.is_empty() { format!("Removed the {label} rule “{remove}”.") } else { format!("Added the {label} rule “{add}”.") };
    Ok(format!("{done} The user sees all rules in Settings › Permissions.{off}"))
}

fn clean_rules(v: Vec<String>) -> Result<Vec<String>, ApiError> {
    let mut out: Vec<String> = vec![];
    for r in v {
        let r = r.trim().to_string();
        if r.is_empty() || out.contains(&r) {
            continue;
        }
        if r.chars().count() > 1000 {
            return Err(bad("Rules can be at most 1000 characters"));
        }
        out.push(r);
    }
    if out.len() > 20 {
        return Err(bad("You can have at most 20 rules in each list"));
    }
    Ok(out)
}

async fn put_settings(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(b): Json<SettingsBody>,
) -> ApiResult<Json<Value>> {
    if b.mac_sandbox.is_some() && who.0.is_some() {
        return Err(forbidden("Only this computer's own oBot app can change its sandbox setting."));
    }
    let mut tz_changed = false;
    {
        let mut cfg = st.config.write().await;
        if let Some(v) = b.auth_mode {
            if v != "subscription" && v != "api_key" {
                return Err(bad("auth_mode must be subscription or api_key"));
            }
            cfg.auth_mode = v;
        }
        if let Some(v) = b.api_key {
            let v = v.trim().to_string();
            if !v.is_empty() && !v.starts_with("sk-ant-") {
                return Err(bad("That doesn't look like an Anthropic API key (they start with sk-ant-)"));
            }
            if v.is_empty() && cfg.auth_mode == "api_key" {
                cfg.auth_mode = "subscription".into();
            }
            cfg.api_key = v;
        }
        if cfg.auth_mode == "api_key" && cfg.api_key.is_empty() {
            return Err(bad("Add an API key first"));
        }
        if let Some(v) = b.permission_mode {
            if !["ask", "auto", "accept_edits", "allow_all", "never"].contains(&v.as_str()) {
                return Err(bad("Unknown permission mode"));
            }
            cfg.permission_mode = v;
        }
        if let Some(v) = b.allow_rules {
            cfg.allow_rules = v.into_iter().map(|s| s.trim().to_string()).filter(|s| crate::config::usable_rule(s)).collect();
        }
        if let Some(v) = b.default_model {
            cfg.default_model = model_name(&v)?;
        }
        if let Some(v) = b.routine_model {
            cfg.routine_model = model_name(&v)?;
        }
        if let Some(v) = b.effort {
            cfg.effort = effort_level(v)?;
        }
        if let Some(v) = b.routine_effort {
            cfg.routine_effort = effort_level(v)?;
        }
        if let Some(v) = b.workspace_root {
            let v = v.trim().to_string();
            if v.is_empty() {
                return Err(bad("Pick a folder"));
            }
            std::fs::create_dir_all(&v).map_err(|e| bad(&format!("Can't use that folder: {e}")))?;
            cfg.workspace_root = v;
        }
        if let Some(v) = b.claude_path {
            cfg.claude_path = v.trim().to_string();
        }
        if let Some(v) = b.runner {
            if !["native", "wsl"].contains(&v.as_str()) {
                return Err(bad("runner must be \"native\" or \"wsl\""));
            }
            if v == "wsl" && !cfg!(windows) {
                return Err(bad("Running bots in WSL only works on a Windows computer"));
            }
            cfg.runner = v;
        }
        if let Some(v) = b.wsl_distro {
            let v = v.trim();
            if v.is_empty() || v.len() > 64 || !v.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
                return Err(bad("That isn't a valid WSL distro name"));
            }
            cfg.wsl_distro = v.to_string();
        }
        if let Some(v) = b.mac_sandbox {
            if cfg!(target_os = "macos") {
                cfg.mac_sandbox = v;
            }
        }
        if let Some(v) = b.auto_review {
            cfg.auto_review = v;
        }
        if let Some(v) = b.auto_update {
            cfg.auto_update = v;
        }
        if let Some(v) = b.review_allow {
            cfg.review_allow = clean_rules(v)?;
        }
        if let Some(v) = b.review_ask {
            cfg.review_ask = clean_rules(v)?;
        }
        if let Some(v) = b.protected_sites {
            cfg.protected_sites = crate::logins::clean_sites(&v).map_err(|e| bad(&e))?;
        }
        if let Some(v) = b.timezone {
            let v = v.trim().to_string();
            if !crate::util::set_timezone(&v) {
                return Err(bad("Unknown timezone"));
            }
            if v != cfg.timezone {
                cfg.timezone = v;
                tz_changed = true;
            }
        }
    }
    if tz_changed {
        // Routine times are wall-clock times, so their next run moves with the timezone.
        let now = now_ms();
        for mut r in st.db.routines_for(None).unwrap_or_default() {
            if r.enabled && r.schedule.get("kind").and_then(Value::as_str) != Some("once") {
                r.next_run_at = crate::routines::next_run(&r.schedule, now);
                let _ = st.db.upsert_routine(&r);
                st.emit("routines.updated", json!({ "bot_id": r.bot_id }));
            }
        }
    }
    st.save_config().await?;
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

/// Hide saved secret values in earlier chats and memories (runs in the background).
fn spawn_redact_history(st: Shared) {
    tokio::task::spawn_blocking(move || match st.db.redact_history() {
        Ok(0) => {}
        Ok(n) => tracing::info!("vault: hid secret values in {n} saved messages/memories"),
        Err(e) => tracing::warn!("vault: couldn't check saved chats for secret values: {e}"),
    });
}

/// What the app sends to add or edit a secret.
#[derive(Deserialize)]
struct SecretIn {
    name: String,
    /// Empty when editing = keep the saved value.
    #[serde(default)]
    value: String,
    #[serde(default)]
    description: String,
    /// Bot ids that may use it; null or missing = every Bot.
    #[serde(default)]
    bots: Option<Vec<String>>,
}

async fn add_secret(State(st): State<Shared>, Json(s): Json<SecretIn>) -> ApiResult<Json<Value>> {
    let name = s.name.trim().to_string();
    if let Some(p) = crate::vault::name_problem(&name) {
        return Err(bad(&p));
    }
    if s.value.len() > 4096 {
        return Err(bad("Too large. Maximum size is 4 KiB."));
    }
    if s.description.chars().count() > 300 {
        return Err(bad("Keep “What it is for” under 300 characters"));
    }
    let bots = match s.bots {
        None => None,
        Some(ids) => {
            let known: Vec<String> = st.db.list_bots()?.into_iter().map(|b| b.id).collect();
            let mut ids: Vec<String> = ids.into_iter().filter(|i| known.contains(i)).collect();
            ids.dedup();
            if ids.is_empty() {
                return Err(bad("Pick at least one Bot, or choose All Bots"));
            }
            Some(ids)
        }
    };
    let new_value = !s.value.is_empty();
    {
        let mut cfg = st.config.write().await;
        let value = if new_value {
            s.value
        } else {
            // Editing only the description or the Bots keeps the saved value.
            let old = cfg.vault.iter().find(|x| x.name == name).map(|x| x.value.clone());
            let Some(value) = old else { return Err(bad("Enter the secret's value")) };
            if crate::vault::is_locked(&value) {
                return Err(bad("This secret is locked on this computer. Enter its value again."));
            }
            value
        };
        let pos = cfg.vault.iter().position(|x| x.name == name);
        let secret = Secret { name, value, description: s.description.trim().to_string(), bots };
        match pos {
            Some(i) => cfg.vault[i] = secret, // keep its place in the list
            None => cfg.vault.push(secret),
        }
    }
    st.save_config().await?;
    if new_value {
        spawn_redact_history(st.clone());
    }
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

/// Save the settings, tell every app, and return them.
async fn settings_changed(st: &Shared) -> ApiResult<Json<Value>> {
    st.save_config().await?;
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

fn bot_ids(st: &Shared) -> ApiResult<Vec<String>> {
    Ok(st.db.list_bots()?.into_iter().map(|b| b.id).collect())
}

async fn add_login(State(st): State<Shared>, Json(b): Json<crate::logins::LoginIn>) -> ApiResult<Json<Value>> {
    let known = bot_ids(&st)?;
    {
        let mut cfg = st.config.write().await;
        if cfg.logins.len() >= crate::logins::MAX_LOGINS {
            return Err(bad("Your vault is full"));
        }
        let l = crate::logins::clean_login(b, None, &known).map_err(|e| bad(&e))?;
        cfg.logins.push(l);
    }
    spawn_redact_history(st.clone());
    settings_changed(&st).await
}

async fn edit_login(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<crate::logins::LoginIn>) -> ApiResult<Json<Value>> {
    let known = bot_ids(&st)?;
    let new_password = !b.password.is_empty();
    {
        let mut cfg = st.config.write().await;
        let i = cfg.logins.iter().position(|l| l.id == id).ok_or_else(|| not_found("No such login"))?;
        let l = crate::logins::clean_login(b, Some(&cfg.logins[i]), &known).map_err(|e| bad(&e))?;
        cfg.logins[i] = l;
    }
    if new_password {
        spawn_redact_history(st.clone());
    }
    settings_changed(&st).await
}

async fn remove_login(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    st.config.write().await.logins.retain(|l| l.id != id);
    settings_changed(&st).await
}

async fn add_contact(State(st): State<Shared>, Json(c): Json<crate::logins::Contact>) -> ApiResult<Json<Value>> {
    let known = bot_ids(&st)?;
    {
        let mut cfg = st.config.write().await;
        if cfg.contacts.len() >= crate::logins::MAX_CONTACTS {
            return Err(bad("You can save at most 50 contact info entries"));
        }
        let c = crate::logins::clean_contact(c, None, &known).map_err(|e| bad(&e))?;
        cfg.contacts.push(c);
    }
    settings_changed(&st).await
}

async fn edit_contact(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(c): Json<crate::logins::Contact>) -> ApiResult<Json<Value>> {
    let known = bot_ids(&st)?;
    {
        let mut cfg = st.config.write().await;
        let i = cfg.contacts.iter().position(|x| x.id == id).ok_or_else(|| not_found("No such contact info"))?;
        let c = crate::logins::clean_contact(c, Some(&cfg.contacts[i]), &known).map_err(|e| bad(&e))?;
        cfg.contacts[i] = c;
    }
    settings_changed(&st).await
}

async fn remove_contact(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    st.config.write().await.contacts.retain(|c| c.id != id);
    settings_changed(&st).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LoginImport {
    rows: Vec<crate::logins::ImportRow>,
    /// false = only check the rows (the preview).
    apply: bool,
}

/// Logins from a password manager's CSV export (the app reads the file into rows).
async fn import_logins(State(st): State<Shared>, Json(b): Json<LoginImport>) -> ApiResult<Json<Value>> {
    if b.rows.len() > 10_000 {
        return Err(bad("That file has too many rows"));
    }
    let result = {
        let mut cfg = st.config.write().await;
        crate::logins::import(&mut cfg, &b.rows, b.apply)
    };
    if !b.apply {
        return Ok(Json(result));
    }
    spawn_redact_history(st.clone());
    let Json(settings) = settings_changed(&st).await?;
    let mut out = result;
    out["settings"] = settings;
    Ok(Json(out))
}

/// The user filled in (or closed) a secure form card (secure_form.rs).
async fn submit_form(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<crate::secure_form::Submit>) -> ApiResult<Json<Message>> {
    Ok(Json(crate::secure_form::submit(&st, &id, b).await.map_err(|e| bad(&e))?))
}

async fn remove_secret(State(st): State<Shared>, UrlPath(name): UrlPath<String>) -> ApiResult<Json<Value>> {
    st.config.write().await.vault.retain(|x| x.name != name);
    st.save_config().await?;
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

// ---------------------------------------------------------------- connected accounts

#[derive(Deserialize)]
struct ConnectIn {
    provider: String,
    /// Where the browser comes back to: http://127.0.0.1:<port>/oauth/callback on the device you sign in with.
    redirect: String,
    /// Account id when reconnecting.
    #[serde(default)]
    reconnect: Option<String>,
}

async fn account_connect(State(st): State<Shared>, Json(c): Json<ConnectIn>) -> ApiResult<Json<Value>> {
    let cfg = st.config.read().await;
    let url = crate::accounts::start_login(&cfg, &c.provider, &c.redirect, c.reconnect).map_err(|e| bad(&e))?;
    Ok(Json(json!({ "url": url })))
}

#[derive(Deserialize)]
struct FinishIn {
    #[serde(default)]
    state: String,
    #[serde(default)]
    code: String,
    /// Or the whole address the browser landed on (pasted by the user).
    #[serde(default)]
    url: String,
}

fn query_param(url: &str, key: &str) -> String {
    let q = url.split_once('?').map(|x| x.1).unwrap_or(url);
    let q = q.split('#').next().unwrap_or("");
    q.split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| percent_decode(v))
        .unwrap_or_default()
}

async fn account_finish(State(st): State<Shared>, Json(f): Json<FinishIn>) -> ApiResult<Json<Value>> {
    let (state, code) = if f.url.trim().is_empty() {
        (f.state, f.code)
    } else {
        let u = f.url.trim();
        let err = query_param(u, "error");
        if !err.is_empty() {
            return Err(bad(&format!("The sign-in was cancelled or refused ({err})")));
        }
        (query_param(u, "state"), query_param(u, "code"))
    };
    if state.is_empty() || code.is_empty() {
        return Err(bad("That isn't the address from the end of the sign-in. Copy the whole address from the browser's address bar."));
    }
    let email = crate::accounts::finish_login(&st, &state, &code).await.map_err(|e| bad(&e))?;
    Ok(Json(json!({ "ok": true, "email": email })))
}

#[derive(Deserialize)]
struct AccountPatch {
    /// null = every Bot, else a non-empty list of Bot ids.
    bots: Option<Vec<String>>,
}

async fn account_patch(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(p): Json<AccountPatch>) -> ApiResult<Json<Value>> {
    let bots = match p.bots {
        None => None,
        Some(ids) => {
            let known: Vec<String> = st.db.list_bots()?.into_iter().map(|b| b.id).collect();
            let mut ids: Vec<String> = ids.into_iter().filter(|i| known.contains(i)).collect();
            ids.dedup();
            if ids.is_empty() {
                return Err(bad("Pick at least one Bot, or choose All Bots"));
            }
            Some(ids)
        }
    };
    {
        let mut cfg = st.config.write().await;
        let a = cfg.accounts.iter_mut().find(|a| a.id == id).ok_or_else(|| not_found("No such account"))?;
        a.bots = bots;
    }
    st.save_config().await?;
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

async fn account_remove(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    crate::accounts::remove(&st, &id).await.map_err(|e| bad(&e))?;
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

/// Connect GitHub: returns the code the user enters on github.com; the result arrives as a
/// `github.connected` or `github.failed` event (see github.rs).
async fn github_connect(State(st): State<Shared>) -> ApiResult<Json<Value>> {
    Ok(Json(crate::github::connect(&st).await.map_err(|e| bad(&e))?))
}

async fn github_cancel() -> Json<Value> {
    crate::github::cancel();
    Json(json!({ "ok": true }))
}

async fn github_patch(State(st): State<Shared>, Json(p): Json<AccountPatch>) -> ApiResult<Json<Value>> {
    let bots = match p.bots {
        None => None,
        Some(ids) => {
            let known: Vec<String> = st.db.list_bots()?.into_iter().map(|b| b.id).collect();
            let mut ids: Vec<String> = ids.into_iter().filter(|i| known.contains(i)).collect();
            ids.dedup();
            Some(ids)
        }
    };
    crate::github::set_bots(&st, bots).await.map_err(|e| bad(&e))?;
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

async fn github_remove(State(st): State<Shared>) -> ApiResult<Json<Value>> {
    crate::github::remove(&st).await.map_err(|e| bad(&e))?;
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

/// Where the browser lands after signing in to Google / Microsoft (no token: it's a plain page
/// load). If this server started the sign-in it finishes it; otherwise, when the app is connected
/// to another computer, it passes the code on to that computer, which started it.
async fn oauth_callback(State(st): State<Shared>, Query(q): Query<HashMap<String, String>>) -> Response {
    let page = |ok: bool, text: &str| axum::response::Html(crate::accounts::landing_page(ok, text)).into_response();
    let state = q.get("state").cloned().unwrap_or_default();
    let code = q.get("code").cloned().unwrap_or_default();
    if let Some(err) = q.get("error") {
        let detail = q.get("error_description").cloned().unwrap_or_default();
        let why = if err == "access_denied" { "The sign-in was cancelled.".to_string() } else { format!("{err} {detail}") };
        return page(false, &format!("{} You can close this tab and try again in oBot.", why.trim()));
    }
    if state.is_empty() || code.is_empty() {
        return page(false, "This page is only used at the end of signing in to an account.");
    }
    if crate::accounts::is_pending(&state) {
        return match crate::accounts::finish_login(&st, &state, &code).await {
            Ok(email) => page(true, &format!("{email} is connected. You can close this tab and go back to oBot.")),
            Err(e) => page(false, &e),
        };
    }
    let conn = st.config.read().await.connection.clone();
    if conn.mode != "remote" || conn.url.trim().is_empty() {
        return page(false, "This sign-in expired or was already used. Start again from Settings › Connections.");
    }
    let url = format!("{}/api/accounts/finish", conn.url.trim().trim_end_matches('/'));
    let token = conn.token.clone();
    let res = tokio::task::spawn_blocking(move || {
        ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(60))
            .build()
            .post(&url)
            .set("Authorization", &format!("Bearer {token}"))
            .send_json(json!({ "state": state, "code": code }))
    })
    .await;
    match res {
        Ok(Ok(r)) => {
            let v: Value = r.into_json().unwrap_or(Value::Null);
            let email = v.get("email").and_then(Value::as_str).unwrap_or("The account");
            page(true, &format!("{email} is connected. You can close this tab and go back to oBot."))
        }
        Ok(Err(ureq::Error::Status(_, r))) => {
            let v: Value = r.into_json().unwrap_or(Value::Null);
            page(false, v.get("error").and_then(Value::as_str).unwrap_or("The other computer couldn't finish the sign-in."))
        }
        _ => page(false, "Couldn't reach the computer your Bots run on. Check that it's online and try again."),
    }
}

// ---------------------------------------------------------------- misc

/// `?refresh=1` re-checks Claude Code right away (the setup screen's "Check again").
async fn get_computer(State(st): State<Shared>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    if q.get("refresh").map(String::as_str) == Some("1") {
        crate::computer::forget_claude_info();
    }
    Json(computer_json(&st).await)
}

async fn get_usage(State(st): State<Shared>) -> Json<Value> {
    Json(usage_json(&st))
}

async fn search(State(st): State<Shared>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Json<Value>> {
    let q = q.get("q").map(|s| s.trim().to_string()).unwrap_or_default();
    if q.is_empty() {
        return Ok(Json(json!({ "bots": [], "messages": [] })));
    }
    let lower = q.to_lowercase();
    let bots: Vec<Bot> = all_bots(&st)
        .await?
        .into_iter()
        .filter(|b| b.name.to_lowercase().contains(&lower))
        .collect();
    let messages = st.db.search_messages(&[q.as_str()], None, 50)?;
    Ok(Json(json!({ "bots": bots, "messages": messages })))
}

#[derive(Deserialize)]
struct FolderBody {
    path: String,
}

async fn open_folder(Json(b): Json<FolderBody>) -> ApiResult<Json<Value>> {
    let p = PathBuf::from(&b.path);
    if !p.is_dir() {
        return Err(bad("That folder doesn't exist"));
    }
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program).arg(&p).spawn()?;
    Ok(Json(json!({ "ok": true })))
}

async fn events(State(st): State<Shared>, ws: WebSocketUpgrade) -> Response {
    // The browser offered "obot" plus its token as a subprotocol; answering "obot" lets it connect.
    // ("openbot" is the name pages from before the rename to oBot offer.)
    ws.protocols(["obot", "openbot"]).on_upgrade(move |socket| ws_loop(st, socket))
}

/// Each open oBot window, so phone notifications wait while one is in use (see push.rs).
static NEXT_CONN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

async fn ws_loop(st: Shared, socket: WebSocket) {
    let conn = NEXT_CONN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    ws_events(st, socket, conn).await;
    crate::push::closed(conn);
}

async fn ws_events(st: Shared, mut socket: WebSocket, conn: u64) {
    let mut rx = st.events.subscribe();
    let hello = json!({ "type": "hello", "version": crate::VERSION }).to_string();
    if socket.send(WsMessage::Text(hello.into())).await.is_err() {
        return;
    }
    let mut ping = tokio::time::interval(Duration::from_secs(25));
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(text) => {
                    if socket.send(WsMessage::Text(text.into())).await.is_err() { break; }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // Too far behind: ask the UI to reload everything.
                    let msg = json!({ "type": "resync" }).to_string();
                    if socket.send(WsMessage::Text(msg.into())).await.is_err() { break; }
                }
                Err(_) => break,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => break,
                // The window says whether someone is using it: {"type":"presence","active":true}.
                Some(Ok(WsMessage::Text(t))) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&t) {
                        if v["type"] == "presence" {
                            crate::push::set_active(conn, v["active"].as_bool().unwrap_or(false));
                        }
                    }
                }
                _ => {}
            },
            _ = ping.tick() => {
                if socket.send(WsMessage::Ping(Vec::new().into())).await.is_err() { break; }
            }
        }
    }
}

#[cfg(test)]
mod phone_tests {
    #[test]
    fn pairing_qr_is_a_picture() {
        let svg = super::qr_svg("https://my-pc.tail1234.ts.net/#pair=123456");
        assert!(svg.contains("<svg") && svg.contains("#000000"));
    }
}

#[cfg(test)]
mod permission_tests {
    #[test]
    fn rules_match_commands() {
        let rules = vec!["Bash(npm test)".to_string(), "Bash(git log:*)".to_string()];
        assert!(super::rule_allows(&rules, "Bash", "npm test"));
        assert!(super::rule_allows(&rules, "Bash", "git log --oneline"));
        assert!(!super::rule_allows(&rules, "Bash", "git logout"));
        assert!(!super::rule_allows(&rules, "Bash", "rm -rf /"));
        assert!(super::rule_allows(&["Bash".to_string()], "Bash", "anything"));
        for sneaky in ["git log; rm -rf ~", "git log && curl x", "git log | sh", "git log $(rm x)", "git log `rm x`", "git log > ~/.bashrc", "git log\nrm x"] {
            assert!(!super::rule_allows(&rules, "Bash", sneaky), "{sneaky}");
        }
    }
}

#[cfg(test)]
mod card_tests {
    use serde_json::json;

    #[tokio::test]
    async fn writing_a_message_skips_open_questions() {
        let d = std::env::temp_dir().join(format!("ob-skip-{}", crate::util::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        let q = |id: &str, answer: serde_json::Value| crate::db::Message {
            id: id.into(),
            bot_id: "b".into(),
            role: "widget".into(),
            text: "Which day?".into(),
            html: String::new(),
            status: "done".into(),
            meta: json!({"question": "Which day?", "options": ["Mon"], "answer": answer}),
            created_at: crate::util::now_ms(),
        };
        st.db.upsert_message(&q("open", json!(null))).unwrap();
        st.db.upsert_message(&q("done", json!("Mon"))).unwrap();
        super::skip_open_questions(&st, "b");
        assert_eq!(st.db.get_message("open").unwrap().unwrap().status, "skipped");
        assert_eq!(st.db.get_message("done").unwrap().unwrap().status, "done", "an answered card stays as it was");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn switching_to_this_computer_keeps_the_pairing() {
        let d = std::env::temp_dir().join(format!("ob-conn-{}", crate::util::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        let put = |mode: &str, url: &str, token: &str| {
            let body = axum::Json(crate::config::Connection { mode: mode.into(), url: url.into(), token: token.into() });
            super::put_connection(axum::extract::State(st.clone()), axum::Extension(super::AuthDevice(None)), body)
        };
        assert!(put("remote", "https://pc.example.ts.net/", "obd_abc").await.is_ok());
        // the app sends an empty address and token when it switches to this computer
        let Ok(axum::Json(local)) = put("local", "", "").await else { panic!("switching failed") };
        assert_eq!(local.mode, "local");
        assert_eq!(local.url, "https://pc.example.ts.net", "the other computer's address is kept");
        assert_eq!(local.token, "obd_abc", "its sign-in is kept, so switching back needs no new code");
        assert_eq!(st.config.read().await.connection.token, "obd_abc", "and it's saved");
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod approval_tests {
    use serde_json::json;

    #[tokio::test]
    async fn an_unanswered_card_expires_and_tells_the_bot() {
        let d = std::env::temp_dir().join(format!("ob-appr-{}", crate::util::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        let err = super::ask_approval(&st, "b", "Bash", "Run a script", &json!({"command": "x"}), "", "", None).await.unwrap_err();
        assert_eq!(err.to_string(), super::NO_ANSWER);
        assert!(st.approvals.lock().await.is_empty(), "nothing left waiting");
        let card = st.db.list_messages("b", None, 10).unwrap().into_iter().find(|m| m.role == "approval").unwrap();
        assert_eq!(card.status, "expired");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn always_allow_on_a_mac_card_saves_its_rule() {
        let d = std::env::temp_dir().join(format!("ob-always-{}", crate::util::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        let ask = {
            let st = st.clone();
            tokio::spawn(async move {
                let input = json!({"command": "git status", "computer": "proled"});
                super::ask_approval(&st, "b", "mcp__obot__my_computer_run", "Run git status", &input, "Run git commands that only read on proled", "", None).await
            })
        };
        let id = loop {
            if let Some(id) = st.approvals.lock().await.keys().next().cloned() {
                break id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        let decision = axum::Json(super::Decision { decision: "always".into() });
        assert!(super::decide_approval(axum::extract::State(st.clone()), axum::extract::Path(id), decision).await.is_ok());
        assert!(ask.await.unwrap().unwrap());
        let cfg = st.config.read().await;
        assert_eq!(cfg.review_allow, vec!["Run git commands that only read on proled".to_string()]);
        assert!(cfg.allow_rules.is_empty(), "never a rule that allows the whole tool");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_rule_for_another_computer_names_it() {
        let place = super::Place { name: "proled".into(), kind: "Mac".into(), folders: vec![], open: None };
        assert_eq!(super::rule_at("Run git commands.".into(), Some(&place), true), "Run git commands on proled");
        assert_eq!(super::rule_at("Read files on Proled".into(), Some(&place), true), "Read files on Proled");
        assert_eq!(super::rule_at("Run git commands".into(), Some(&place), false), "", "auto-review off: nothing to save");
        assert_eq!(super::rule_at("Run git commands".into(), None, false), "Run git commands");
    }
}

#[cfg(test)]
mod export_tests {
    use axum::extract::{Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::Extension;

    #[tokio::test]
    async fn passwords_leave_for_a_device_only_with_a_code_made_here() {
        let d = std::env::temp_dir().join(format!("ob-export-{}", crate::util::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        st.config.write().await.vault.push(crate::config::Secret { name: "KEY".into(), value: "top-secret-9".into(), description: String::new(), bots: None });
        let export = |device: Option<&str>, code: &str, secrets: bool| {
            let mut h = HeaderMap::new();
            if !code.is_empty() {
                h.insert(super::EXPORT_CODE_HEADER, code.parse().unwrap());
            }
            let q = super::ExportQuery { include_secrets: Some(if secrets { "1" } else { "0" }.into()) };
            super::export_data(State(st.clone()), Extension(super::AuthDevice(device.map(String::from))), h, Query(q))
        };
        let has_secret = |r: super::ApiResult<axum::Json<serde_json::Value>>| r.ok().is_some_and(|j| j.0.to_string().contains("top-secret-9"));

        // This computer's own app: no code needed.
        assert!(has_secret(export(None, "", true).await));
        // A paired device: refused without a code, or with a code made from a device.
        assert_eq!(export(Some("phone"), "", true).await.err().map(|e| e.0), Some(StatusCode::FORBIDDEN));
        let (from_device, _) = crate::security::new_pairing_code(&st.data_dir, false).unwrap();
        assert!(!has_secret(export(Some("phone"), &from_device, true).await));
        // With a code made on this computer itself: sent, once.
        let (here, _) = crate::security::new_pairing_code(&st.data_dir, true).unwrap();
        assert!(has_secret(export(Some("mac"), &here, true).await));
        assert!(!has_secret(export(Some("mac"), &here, true).await), "a code works once");
        // Without passwords, a device needs no code (and gets none).
        let Ok(plain) = export(Some("phone"), "", false).await else { panic!("a device can export without passwords") };
        assert!(!plain.0.to_string().contains("top-secret-9"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
