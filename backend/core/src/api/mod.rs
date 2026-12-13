//! HTTP + WebSocket API server startup, router, auth middleware, structured errors, and event stream.

pub(crate) mod bots;
pub(crate) mod chat;
pub(crate) mod integrations;
pub(crate) mod settings;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::{broadcast, Mutex, RwLock};
use tower_http::cors::CorsLayer;

use crate::config::{default_data_dir, Config};
use crate::db::Db;
use crate::runner;
use crate::security::{client_key, constant_eq, sha256_hex};
use crate::state::{AppState, Shared};
use crate::util::now_ms;

// Thin compatibility re-exports for untouched integration modules (`accounts`, `drive`, `github`,
// `jobs`, `user_computers`) until they switch directly to `crate::review::*`.
pub(crate) use crate::review::{ask_approval, check_permission, check_permission_at, Place};
pub use crate::runner::usage_json;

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
    let bots_list = db.list_bots()?;
    let main_ok = db.kv_get("main_bot").is_some_and(|m| bots_list.iter().any(|b| b.id == m));
    if !main_ok {
        if let Some(oldest) = bots_list.iter().min_by_key(|b| b.created_at) {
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

    let claude_path = state.config.read().await.claude_path.clone();
    tokio::spawn(async move {
        crate::computer::claude_info(&claude_path).await;
    });

    settings::spawn_redact_history(state.clone());

    crate::accounts::spawn_keep_alive(state.clone());
    crate::routines::spawn_scheduler(state.clone());
    crate::memory_tidy::spawn(state.clone());
    crate::update::spawn_auto_update(state.clone());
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
        .route("/api/connection", get(integrations::get_connection).put(integrations::put_connection))
        .route("/api/connection/test", post(integrations::test_connection))
        .route("/api/prefs", get(settings::get_prefs).put(settings::put_prefs))
        .route("/api/bootstrap", get(bots::bootstrap))
        .route("/api/bots", get(bots::list_bots).post(bots::create_bot))
        .route("/api/groups", post(bots::create_group))
        .route("/api/bots/{id}", axum::routing::patch(bots::patch_bot).delete(bots::delete_bot))
        .route("/api/bots/{id}/reset", post(bots::reset_bot))
        .route("/api/bots/{id}/read", post(bots::read_bot))
        .route("/api/bots/{id}/unread", post(bots::unread_bot))
        .route("/api/bots/{id}/messages", get(chat::list_messages).post(chat::send_message))
        .route("/api/bots/{id}/stop", post(chat::stop_bot))
        .route("/api/bots/{id}/steer", post(chat::steer_bot))
        .route("/api/bots/{id}/retry", post(chat::retry_bot))
        .route("/api/bots/{id}/new-conversation", post(chat::new_conversation))
        .route("/api/bots/{id}/rollback", post(chat::rollback_bot))
        .route(
            "/api/bots/{id}/upload",
            post(chat::upload).layer(DefaultBodyLimit::max(512 * 1024 * 1024)),
        )
        .route("/api/bots/{id}/files/{*path}", get(chat::get_file))
        .route("/api/approvals/{id}", post(chat::decide_approval))
        .route("/api/internal/approve", post(chat::internal_approve))
        .route("/api/internal/tool", post(chat::internal_tool))
        .route("/api/screens/status", get(integrations::screens_status))
        .route("/api/screens/setup", post(integrations::screens_setup))
        .route("/api/bots/{id}/screen", get(integrations::bot_screen))
        .route("/api/bots/{id}/screen/start", post(integrations::bot_screen_start))
        .route("/api/bots/{id}/screen/stop", post(integrations::bot_screen_stop))
        .route("/api/bots/{id}/screen/ws", get(integrations::bot_screen_ws))
        .route("/api/messages/{id}/answer", post(chat::answer_widget))
        .route("/api/messages/{id}/react", post(chat::react_message))
        .route("/api/bots/{id}/routines", get(bots::list_routines))
        .route("/api/routines/{id}", axum::routing::patch(bots::patch_routine).delete(bots::delete_routine))
        .route("/api/routines/{id}/run", post(bots::run_routine_now))
        .route("/api/bots/{id}/memories", get(bots::list_memories))
        .route("/api/memories/import", post(bots::import_memories))
        .route("/api/bots/{id}/make-main", post(bots::make_main))
        .route("/api/bots/{id}/skills", get(bots::list_skills))
        .route("/api/bots/{id}/skills/{name}", axum::routing::put(bots::put_skill).delete(bots::delete_skill))
        .route("/api/bots/{id}/library", get(bots::list_library))
        .route("/api/mcp-servers", post(settings::add_mcp_server))
        .route("/api/mcp-servers/{name}", delete(settings::remove_mcp_server))
        .route("/api/claude/update", post(settings::update_claude))
        .route("/api/update", get(settings::update_status).post(settings::install_update))
        .route("/api/claude/logout", post(settings::logout_claude))
        .route("/api/memories/{id}", delete(bots::delete_memory))
        .route("/api/settings", get(settings::get_settings).put(settings::put_settings))
        .route("/api/vault", post(settings::add_secret))
        .route("/api/vault/{name}", delete(settings::remove_secret))
        .route("/api/vault/logins", post(settings::add_login))
        .route("/api/vault/logins/{id}", post(settings::edit_login).delete(settings::remove_login))
        .route("/api/vault/contacts", post(settings::add_contact))
        .route("/api/vault/contacts/{id}", post(settings::edit_contact).delete(settings::remove_contact))
        .route("/api/vault/import", post(settings::import_logins))
        .route("/api/messages/{id}/form", post(settings::submit_form))
        .route("/api/accounts/connect", post(integrations::account_connect))
        .route("/api/accounts/finish", post(integrations::account_finish))
        .route("/api/accounts/{id}", axum::routing::patch(integrations::account_patch).delete(integrations::account_remove))
        .route("/api/github/connect", post(integrations::github_connect).delete(integrations::github_cancel))
        .route("/api/github", axum::routing::patch(integrations::github_patch).delete(integrations::github_remove))
        .route("/api/computer", get(settings::get_computer))
        .route("/api/usage", get(bots::get_usage))
        .route("/api/search", get(bots::search))
        .route("/api/open-folder", post(settings::open_folder))
        .route("/api/events", get(events))
        .route("/api/pair/code", post(integrations::new_pair_code))
        .route("/api/devices", get(integrations::list_devices))
        .route("/api/devices/{id}", delete(integrations::revoke_device))
        .route("/api/push/key", get(integrations::push_key))
        .route("/api/push/subscribe", post(integrations::push_subscribe))
        .route("/api/push/unsubscribe", post(integrations::push_unsubscribe))
        .route("/api/push/test", post(integrations::push_test))
        .route("/api/connection/pair", post(integrations::pair_with_computer))
        .route("/api/tailscale", get(integrations::get_tailscale))
        .route("/api/tailscale/serve", post(integrations::set_tailscale_serve))
        .route("/api/discover", post(integrations::discover_computers))
        .route("/api/export", get(integrations::export_data))
        .route("/api/import", post(integrations::import_data).layer(DefaultBodyLimit::max(160 * 1024 * 1024)))
        .route("/api/import/remote", post(integrations::import_remote_data))
        .route("/api/this-computer", get(integrations::get_this_computer).put(integrations::put_this_computer))
        .route("/api/my-computer/hello", post(integrations::my_computer_hello))
        .route("/api/my-computer/poll", get(integrations::my_computer_poll))
        .route("/api/my-computer/reply", post(integrations::my_computer_reply))
        .route("/api/my-computer/job-done", post(integrations::my_computer_job_done))
        .route("/api/my-computer/file/{id}", get(integrations::my_computer_file_out).post(integrations::my_computer_file_in).layer(DefaultBodyLimit::disable()))
        .layer(middleware::from_fn_with_state(state.clone(), require_token));

    Router::new()
        .route("/", get(ui_index))
        .route("/ui/{*path}", get(ui_static))
        .route("/vendor/{*path}", get(|UrlPath(p): UrlPath<String>| async move { ui_response(&format!("vendor/{p}")) }))
        .route("/app.css", get(|| async { ui_response("app.css") }))
        .route("/app.js", get(|| async { ui_response("app.js") }))
        .route("/avatar.js", get(|| async { ui_response("avatar.js") }))
        .route("/favicon.ico", get(|| async { StatusCode::NO_CONTENT }))
        .route("/manifest.webmanifest", get(|| async { ui_response("manifest.webmanifest") }))
        .route("/sw.js", get(|| async { ui_response("sw.js") }))
        .route("/icons/{name}", get(|UrlPath(n): UrlPath<String>| async move { ui_response(&format!("icons/{n}")) }))
        .route("/pages/{id}", get(chat::get_page))
        .route("/pages/{id}/{file}", get(chat::get_page_picture))
        .route("/api/pair", post(integrations::pair_device))
        .route("/api/hello", get(integrations::hello))
        .route("/oauth/callback", get(integrations::oauth_callback))
        .merge(api)
        .layer(cors())
        .layer(middleware::from_fn(guard_origin))
        .with_state(state)
}

// ---------------------------------------------------------------- errors, config helper & auth

#[derive(Debug)]
pub struct ApiError {
    pub(crate) status: StatusCode,
    pub(crate) message: String,
    pub(crate) code: Option<&'static str>,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self { status, message: message.into(), code: None }
    }

    pub(crate) fn with_code(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self { status, message: message.into(), code: Some(code) }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = match self.code {
            Some(code) => json!({ "error": self.message, "code": code }),
            None => json!({ "error": self.message }),
        };
        (self.status, Json(body)).into_response()
    }
}

impl<E: std::fmt::Display> From<E> for ApiError {
    fn from(e: E) -> Self {
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

pub(crate) type ApiResult<T> = Result<T, ApiError>;

pub(crate) fn bad(msg: &str) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, msg)
}
pub(crate) fn bad_code(code: &'static str, msg: &str) -> ApiError {
    ApiError::with_code(StatusCode::BAD_REQUEST, code, msg)
}
pub(crate) fn forbidden(msg: &str) -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, msg)
}
pub(crate) fn not_found(msg: &str) -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, msg)
}

pub(crate) fn model_name(v: &str) -> ApiResult<String> {
    let v = v.trim().to_string();
    if v.len() > 80 || v.contains(char::is_whitespace) {
        return Err(bad("That isn't a model name"));
    }
    Ok(v)
}

pub(crate) fn effort_level(v: String) -> ApiResult<String> {
    if !crate::config::EFFORTS.contains(&v.as_str()) {
        return Err(bad("Effort must be low, medium, high, xhigh or max"));
    }
    Ok(v)
}

/// Run a transactional config update that preserves typed `ApiError`s and rolls back cleanly on error.
pub(crate) async fn update_config<F, T>(st: &Shared, f: F) -> ApiResult<T>
where
    F: FnOnce(&mut Config) -> ApiResult<T>,
{
    let mut api_err: Option<ApiError> = None;
    let res = st
        .update_config(|cfg| match f(cfg) {
            Ok(v) => Ok(v),
            Err(e) => {
                api_err = Some(e);
                Err(anyhow::anyhow!("config update rejected"))
            }
        })
        .await;
    match res {
        Ok(v) => Ok(v),
        Err(e) => Err(api_err.unwrap_or_else(|| ApiError::from(e))),
    }
}

/// Which credential a request used: None = the owner token, Some(id) = a paired device.
#[derive(Clone)]
pub struct AuthDevice(pub Option<String>);

fn peer_of(req: &Request) -> Option<SocketAddr> {
    req.extensions().get::<axum::extract::ConnectInfo<SocketAddr>>().map(|c| c.0)
}

fn token_of(req: &Request) -> Option<String> {
    let h = req.headers();
    let bearer = h
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_string);
    bearer.or_else(|| {
        h.get(header::SEC_WEBSOCKET_PROTOCOL)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| {
                v.split(',').find_map(|p| {
                    p.trim()
                        .strip_prefix("obot.auth.")
                        .or_else(|| p.trim().strip_prefix("openbot.auth."))
                        .map(str::to_string)
                })
            })
    })
}

pub(crate) fn file_key(token_hash: &str) -> String {
    sha256_hex(&format!("oBot-files:{token_hash}"))[..40].to_string()
}

fn file_key_auth(req: &Request, cfg: &Config) -> Option<AuthDevice> {
    if req.method() != axum::http::Method::GET
        || !(req.uri().path().starts_with("/api/bots/") && req.uri().path().contains("/files/"))
    {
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

pub(crate) fn too_many(secs: i64) -> Response {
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
        return ApiError::with_code(StatusCode::UNAUTHORIZED, "unpaired", "Wrong or missing token").into_response();
    };
    if let Some(id) = &who.0 {
        st.device_seen.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), now_ms());
    }
    req.extensions_mut().insert(who);
    next.run(req).await
}

async fn guard_origin(req: Request, next: Next) -> Response {
    if !crate::security::host_allowed(req.headers()) {
        return ApiError::new(StatusCode::FORBIDDEN, "Unknown host name. Set OBOT_ALLOWED_HOSTS to allow it.").into_response();
    }
    let path = req.uri().path();
    if path.starts_with("/api/") {
        if let Some(o) = req.headers().get(header::ORIGIN) {
            if !crate::security::origin_allowed(o, req.headers()) {
                tracing::warn!("blocked a request from web page origin {:?}", o);
                return ApiError::new(StatusCode::FORBIDDEN, "This web page isn't allowed to use oBot").into_response();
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

pub(crate) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 3 <= b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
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

// ---------------------------------------------------------------- web UI & live WebSocket events

fn ui_response(name: &str) -> Response {
    if name.is_empty() || name.contains("..") || name.contains('\\') || name.starts_with('/') || name.contains("//") {
        return StatusCode::NOT_FOUND.into_response();
    }
    match crate::pages::ui_file(name) {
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

async fn events(State(st): State<Shared>, ws: WebSocketUpgrade) -> Response {
    ws.protocols(["obot", "openbot"]).on_upgrade(move |socket| ws_loop(st, socket))
}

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
                    let msg = json!({ "type": "resync" }).to_string();
                    if socket.send(WsMessage::Text(msg.into())).await.is_err() { break; }
                }
                Err(_) => break,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => break,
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
