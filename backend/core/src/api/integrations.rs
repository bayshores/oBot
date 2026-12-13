//! Connection, pairing, devices, push notifications, backup export/import, accounts, GitHub, screens, and remote computer API handlers.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;

use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::{
    bad, bad_code, forbidden, not_found, percent_decode, too_many, update_config, ApiError,
    ApiResult, AuthDevice,
};
use crate::computer::computer_json;
use crate::config::Connection;
use crate::security::{client_key, sha256_hex};
use crate::state::Shared;
use crate::util::{http_agent_with_timeout, new_id, now_ms, truncate_chars};

/// Where a paired device sends the code that lets passwords leave this computer (a header, so it
/// never ends up in a logged address).
pub(crate) const EXPORT_CODE_HEADER: &str = "x-obot-code";

// ---------------------------------------------------------------- connection & pairing

pub(crate) async fn get_connection(State(st): State<Shared>) -> Json<Connection> {
    Json(st.config.read().await.connection.clone())
}

pub(crate) async fn put_connection(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(mut c): Json<Connection>,
) -> ApiResult<Json<Connection>> {
    if who.0.is_some() {
        return Err(forbidden("Change this on the computer itself."));
    }
    if c.mode == "remote" {
        c.url = c.url.trim().trim_end_matches('/').to_string();
        if !(c.url.starts_with("http://") || c.url.starts_with("https://")) {
            return Err(bad("The address must start with http:// or https://"));
        }
    }
    let saved = update_config(&st, move |cfg| {
        let next = if c.mode != "remote" {
            Connection { mode: "local".into(), ..cfg.connection.clone() }
        } else {
            c
        };
        cfg.connection = next.clone();
        Ok(next)
    })
    .await?;
    crate::this_computer::settings_changed(&st);
    Ok(Json(saved))
}

#[derive(Deserialize)]
pub(crate) struct TestBody {
    url: String,
    token: String,
}

pub(crate) async fn test_connection(Json(b): Json<TestBody>) -> Json<Value> {
    let url = b.url.trim().trim_end_matches('/').to_string();
    let token = b.token.trim().to_string();
    let res = tokio::task::spawn_blocking(move || {
        http_agent_with_timeout(Duration::from_secs(8), Duration::from_secs(8))
            .get(&format!("{url}/api/computer"))
            .set("Authorization", &format!("Bearer {token}"))
            .call()
            .map_err(Box::new)
    })
    .await;
    Json(match res {
        Ok(Ok(r)) => match r.into_json::<Value>() {
            Ok(c) => json!({ "ok": true, "computer": c }),
            Err(e) => json!({ "ok": false, "error": format!("Unexpected answer: {e}") }),
        },
        Ok(Err(e)) => match *e {
            ureq::Error::Status(401, _) => json!({ "ok": false, "error": "The computer rejected the token." }),
            other => json!({ "ok": false, "error": format!("Couldn't reach the computer: {other}") }),
        },
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    })
}

#[derive(Deserialize)]
pub(crate) struct PairBody {
    code: String,
    #[serde(default)]
    device_name: String,
    #[serde(default)]
    platform: String,
}

/// A new device trades a 6-digit pairing code for its own token. No token needed.
pub(crate) async fn pair_device(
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
            return ApiError::new(StatusCode::UNAUTHORIZED, msg).into_response();
        }
        crate::security::PairCheck::NoCode => {
            st.limiter.fail(&key);
            return ApiError::new(
                StatusCode::UNAUTHORIZED,
                "No pairing code is active. On the host computer run `obot-server pair` to get a new one.",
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
    let dev_clone = device.clone();
    if let Err(e) = update_config(&st, move |cfg| {
        cfg.devices.push(dev_clone);
        Ok(())
    })
    .await
    {
        return e.into_response();
    }
    tracing::info!("paired a new device: {}", device.name);
    st.emit("devices.updated", json!({}));
    let computer = computer_json(&st).await;
    Json(json!({ "token": token, "device_id": device.id, "computer": computer })).into_response()
}

/// Settings › "Pair a new device": make a pairing code on this computer.
pub(crate) async fn new_pair_code(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
) -> ApiResult<Json<Value>> {
    let (code, expires_at) = {
        let _guard = st.pair_lock.lock().await;
        crate::security::new_pairing_code(&st.data_dir, who.0.is_none())?
    };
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
pub(crate) fn qr_svg(text: &str) -> String {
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

pub(crate) async fn list_devices(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
) -> ApiResult<Json<Value>> {
    let seen = st.device_seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let shared = crate::user_computers::views(&st);
    let needs_save = {
        let cfg = st.config.read().await;
        cfg.devices
            .iter()
            .any(|d| seen.get(&d.id).is_some_and(|&t| t > d.last_seen + 60_000))
    };
    if needs_save {
        let seen_save = seen.clone();
        update_config(&st, move |cfg| {
            for d in cfg.devices.iter_mut() {
                if let Some(&t) = seen_save.get(&d.id) {
                    if t > d.last_seen + 60_000 {
                        d.last_seen = t;
                    }
                }
            }
            Ok(())
        })
        .await?;
    }
    let cfg = st.config.read().await;
    let list: Vec<Value> = cfg
        .devices
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "name": d.name,
                "platform": d.platform,
                "created_at": d.created_at,
                "last_seen": seen.get(&d.id).copied().unwrap_or(d.last_seen).max(d.last_seen),
                "current": who.0.as_deref() == Some(d.id.as_str()),
                "shared": shared.get(&d.id),
            })
        })
        .collect();
    Ok(Json(json!(list)))
}

pub(crate) async fn revoke_device(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let id_save = id.clone();
    update_config(&st, move |cfg| {
        let before = cfg.devices.len();
        cfg.devices.retain(|d| d.id != id_save);
        if cfg.devices.len() == before {
            return Err(not_found("No such device"));
        }
        crate::push::forget_device(cfg, &id_save);
        Ok(())
    })
    .await?;
    st.device_seen.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    crate::user_computers::forget(&st, &id);
    st.emit("devices.updated", json!({}));
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub(crate) struct PairWithBody {
    url: String,
    code: String,
}

/// Home server: pair this app with another computer (sends the code to its /api/pair).
pub(crate) async fn pair_with_computer(
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(b): Json<PairWithBody>,
) -> Json<Value> {
    if who.0.is_some() {
        return Json(json!({ "ok": false, "error": "Pair from the computer itself." }));
    }
    let url = b.url.trim().trim_end_matches('/').to_string();
    let code = b.code.trim().to_string();
    let name = sysinfo::System::host_name().unwrap_or_else(|| "oBot app".into());
    let res = tokio::task::spawn_blocking(move || {
        http_agent_with_timeout(Duration::from_secs(10), Duration::from_secs(10))
            .post(&format!("{url}/api/pair"))
            .send_json(json!({ "code": code, "device_name": name, "platform": crate::util::platform_name() }))
            .map_err(Box::new)
    })
    .await;
    Json(match res {
        Ok(Ok(r)) => match r.into_json::<Value>() {
            Ok(v) if v.get("token").and_then(Value::as_str).is_some() => {
                json!({ "ok": true, "token": v["token"], "computer": v["computer"] })
            }
            Ok(_) | Err(_) => json!({ "ok": false, "error": "That address answered, but it doesn't look like oBot." }),
        },
        Ok(Err(e)) => match *e {
            ureq::Error::Status(_, r) => {
                let msg = r
                    .into_json::<Value>()
                    .ok()
                    .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_else(|| "The computer said no.".into());
                json!({ "ok": false, "error": msg })
            }
            other => json!({ "ok": false, "error": format!("Couldn't reach that address: {other}") }),
        },
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    })
}

pub(crate) async fn hello() -> Json<Value> {
    Json(json!({
        "app": "oBot",
        "version": crate::VERSION,
        "name": sysinfo::System::host_name().unwrap_or_default(),
    }))
}

pub(crate) async fn get_tailscale(State(st): State<Shared>) -> Json<Value> {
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

pub(crate) async fn set_tailscale_serve(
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

pub(crate) async fn discover_computers() -> Json<Value> {
    Json(crate::discover::discover().await)
}

// ---------------------------------------------------------------- backup export & import

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct ExportQuery {
    include_secrets: Option<String>,
}

pub(crate) async fn export_data(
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

async fn check_export_code(st: &Shared, code: &str) -> ApiResult<()> {
    let here = sysinfo::System::host_name().unwrap_or_else(|| "this computer".into());
    let how = format!("make a pairing code on {here} itself (in oBot there: Settings › Computer › Pair a new device, or run `obot-server pair`)");
    if code.trim().is_empty() {
        return Err(forbidden(&format!("Passwords and logins need a code: {how}.")));
    }
    let _guard = st.pair_lock.lock().await;
    match crate::security::check_pairing_code(&st.data_dir, code) {
        crate::security::PairCheck::Ok { owner: true } => Ok(()),
        crate::security::PairCheck::Ok { owner: false } => {
            Err(forbidden(&format!("That code was made from a paired device, so it can't send passwords: {how}.")))
        }
        crate::security::PairCheck::Wrong { tries_left } if tries_left > 0 => {
            Err(forbidden(&format!("Wrong code. {tries_left} tries left.")))
        }
        _ => Err(forbidden(&format!("That code no longer works: {how}."))),
    }
}

#[derive(Deserialize)]
pub(crate) struct BackupImportBody {
    bundle: crate::backup::Bundle,
    #[serde(default = "default_true")]
    include_secrets: bool,
}

fn default_true() -> bool {
    true
}

pub(crate) async fn import_data(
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
pub(crate) struct ImportRemoteBody {
    #[serde(default = "default_true")]
    include_secrets: bool,
    code: String,
}

pub(crate) async fn import_remote_data(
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

// ---------------------------------------------------------------- phone notifications (push.rs)

pub(crate) async fn push_key(State(st): State<Shared>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({ "key": crate::push::public_key(&st).await.map_err(|e| bad(&e))? })))
}

pub(crate) async fn push_subscribe(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(b): Json<Value>,
) -> ApiResult<Json<Value>> {
    crate::push::subscribe(&st, who.0, &b).await.map_err(|e| bad(&e))?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub(crate) struct EndpointBody {
    endpoint: String,
}

pub(crate) async fn push_unsubscribe(State(st): State<Shared>, Json(b): Json<EndpointBody>) -> ApiResult<Json<Value>> {
    crate::push::unsubscribe(&st, &b.endpoint).await.map_err(|e| bad(&e))?;
    Ok(Json(json!({ "ok": true })))
}

pub(crate) async fn push_test(State(st): State<Shared>, Json(b): Json<EndpointBody>) -> ApiResult<Json<Value>> {
    let note = crate::push::Note {
        title: "oBot".into(),
        body: "Notifications work. You'll get one when a Bot finishes or needs you while you're away.".into(),
        bot: String::new(),
        urgent: true,
    };
    crate::push::send(&st, &note, Some(&b.endpoint)).await.map_err(|e| {
        if e.contains("isn't subscribed") || e.contains("disabled") || e.contains("no push") {
            ApiError::with_code(StatusCode::BAD_GATEWAY, "push_disabled", e)
        } else {
            ApiError::new(StatusCode::BAD_GATEWAY, e)
        }
    })?;
    Ok(Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------- connected accounts & GitHub

#[derive(Deserialize)]
pub(crate) struct ConnectIn {
    provider: String,
    redirect: String,
    #[serde(default)]
    reconnect: Option<String>,
}

pub(crate) async fn account_connect(State(st): State<Shared>, Json(c): Json<ConnectIn>) -> ApiResult<Json<Value>> {
    let cfg = st.config.read().await;
    let url = crate::accounts::start_login(&cfg, &c.provider, &c.redirect, c.reconnect).map_err(|e| bad(&e))?;
    Ok(Json(json!({ "url": url })))
}

#[derive(Deserialize)]
pub(crate) struct FinishIn {
    #[serde(default)]
    state: String,
    #[serde(default)]
    code: String,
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

pub(crate) async fn account_finish(State(st): State<Shared>, Json(f): Json<FinishIn>) -> ApiResult<Json<Value>> {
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
pub(crate) struct AccountPatch {
    bots: Option<Vec<String>>,
}

fn clean_bot_scope(st: &Shared, bots: Option<Vec<String>>) -> ApiResult<Option<Vec<String>>> {
    match bots {
        None => Ok(None),
        Some(ids) => {
            let known: Vec<String> = st.db.list_bots()?.into_iter().map(|b| b.id).collect();
            let mut ids: Vec<String> = ids.into_iter().filter(|i| known.contains(i)).collect();
            ids.dedup();
            if ids.is_empty() {
                return Err(bad("Pick at least one Bot, or choose All Bots"));
            }
            Ok(Some(ids))
        }
    }
}

pub(crate) async fn account_patch(
    State(st): State<Shared>,
    UrlPath(id): UrlPath<String>,
    Json(p): Json<AccountPatch>,
) -> ApiResult<Json<Value>> {
    let bots = clean_bot_scope(&st, p.bots)?;
    update_config(&st, move |cfg| {
        let a = cfg.accounts.iter_mut().find(|a| a.id == id).ok_or_else(|| not_found("No such account"))?;
        a.bots = bots;
        Ok(())
    })
    .await?;
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

pub(crate) async fn account_remove(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    crate::accounts::remove(&st, &id).await.map_err(|e| bad(&e))?;
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

pub(crate) async fn github_connect(State(st): State<Shared>) -> ApiResult<Json<Value>> {
    Ok(Json(crate::github::connect(&st).await.map_err(|e| bad(&e))?))
}

pub(crate) async fn github_cancel() -> Json<Value> {
    crate::github::cancel();
    Json(json!({ "ok": true }))
}

pub(crate) async fn github_patch(State(st): State<Shared>, Json(p): Json<AccountPatch>) -> ApiResult<Json<Value>> {
    let bots = clean_bot_scope(&st, p.bots)?;
    crate::github::set_bots(&st, bots).await.map_err(|e| bad(&e))?;
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

pub(crate) async fn github_remove(State(st): State<Shared>) -> ApiResult<Json<Value>> {
    crate::github::remove(&st).await.map_err(|e| bad(&e))?;
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

/// Where the browser lands after signing in to Google / Microsoft.
pub(crate) async fn oauth_callback(State(st): State<Shared>, Query(q): Query<HashMap<String, String>>) -> Response {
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
        http_agent_with_timeout(Duration::from_secs(10), Duration::from_secs(60))
            .post(&url)
            .set("Authorization", &format!("Bearer {token}"))
            .send_json(json!({ "state": state, "code": code }))
            .map_err(Box::new)
    })
    .await;
    match res {
        Ok(Ok(r)) => {
            let v: Value = r.into_json().unwrap_or(Value::Null);
            let email = v.get("email").and_then(Value::as_str).unwrap_or("The account");
            page(true, &format!("{email} is connected. You can close this tab and go back to oBot."))
        }
        Ok(Err(e)) => match *e {
            ureq::Error::Status(_, r) => {
                let v: Value = r.into_json().unwrap_or(Value::Null);
                page(false, v.get("error").and_then(Value::as_str).unwrap_or("The other computer couldn't finish the sign-in."))
            }
            _ => page(false, "Couldn't reach the computer your Bots run on. Check that it's online and try again."),
        },
        _ => page(false, "Couldn't reach the computer your Bots run on. Check that it's online and try again."),
    }
}

// ---------------------------------------------------------------- bot screens (screen.rs)

static SCREEN_SETUP_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) async fn screens_status(State(st): State<Shared>) -> Json<Value> {
    let cfg = st.config.read().await.clone();
    let mut v = crate::screen::status(&cfg).await;
    v["setup_running"] = json!(SCREEN_SETUP_RUNNING.load(std::sync::atomic::Ordering::SeqCst));
    v["running"] = json!(st.screens.running_ids().await);
    Json(v)
}

pub(crate) async fn screens_setup(State(st): State<Shared>) -> ApiResult<Json<Value>> {
    crate::screen::platform_ok().map_err(|e| bad_code("setup_required", &e))?;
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

pub(crate) async fn bot_screen(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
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

pub(crate) async fn bot_screen_start(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    st.db.get_bot(&id)?.ok_or_else(|| not_found("No such bot"))?;
    let info = st.screens.ensure(&st, &id).await.map_err(|e| bad_code("setup_required", &e))?;
    Ok(Json(json!({
        "running": true,
        "password": info.password,
        "width": crate::screen::WIDTH,
        "height": crate::screen::HEIGHT,
        "mode": if crate::screen::is_cdp() { "cdp" } else { "vnc" },
    })))
}

pub(crate) async fn bot_screen_stop(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    st.screens.stop(&st, &id).await;
    Ok(Json(json!({ "running": false })))
}

pub(crate) async fn bot_screen_ws(
    State(st): State<Shared>,
    UrlPath(id): UrlPath<String>,
    ws: WebSocketUpgrade,
) -> ApiResult<Response> {
    st.db.get_bot(&id)?.ok_or_else(|| not_found("No such bot"))?;
    let info = st.screens.ensure(&st, &id).await.map_err(|e| bad_code("setup_required", &e))?;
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

// ---------------------------------------------------------------- user computers / this computer

fn computer_device(who: &AuthDevice) -> ApiResult<&str> {
    who.0.as_deref().ok_or_else(|| forbidden("Only a paired computer's oBot app can use this."))
}

pub(crate) async fn my_computer_hello(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(b): Json<Value>,
) -> ApiResult<Json<Value>> {
    crate::user_computers::hello(&st, computer_device(&who)?, &b).await;
    Ok(Json(json!({ "ok": true })))
}

pub(crate) async fn my_computer_poll(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    let wait = q.get("wait").and_then(|w| w.parse().ok()).unwrap_or(25);
    Ok(Json(crate::user_computers::poll(&st, computer_device(&who)?, wait).await))
}

pub(crate) async fn my_computer_reply(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(b): Json<Value>,
) -> ApiResult<Json<Value>> {
    crate::user_computers::reply(&st, computer_device(&who)?, &b);
    Ok(Json(json!({ "ok": true })))
}

pub(crate) async fn my_computer_job_done(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(b): Json<Value>,
) -> ApiResult<Json<Value>> {
    crate::user_computers::job_done(&st, computer_device(&who)?, &b).await;
    Ok(Json(json!({ "ok": true })))
}

pub(crate) async fn my_computer_file_in(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    UrlPath(id): UrlPath<String>,
    body: axum::body::Body,
) -> ApiResult<Json<Value>> {
    let device = computer_device(&who)?;
    let bytes = axum::body::to_bytes(body, crate::this_computer::MAX_FILE_BYTES as usize)
        .await
        .map_err(|_| bad("That file is too big."))?;
    crate::user_computers::file_in(&st, device, &id, &bytes).await.map_err(|e| bad(&e))?;
    Ok(Json(json!({ "ok": true, "size": bytes.len() })))
}

pub(crate) async fn my_computer_file_out(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    UrlPath(id): UrlPath<String>,
) -> ApiResult<Response> {
    let bytes = crate::user_computers::file_out(&st, computer_device(&who)?, &id).await.map_err(|e| bad(&e))?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response())
}

pub(crate) async fn get_this_computer(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
) -> ApiResult<Json<Value>> {
    if who.0.is_some() {
        return Err(forbidden("Look at this on the computer itself."));
    }
    Ok(Json(crate::this_computer::view(&st).await))
}

pub(crate) async fn put_this_computer(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(b): Json<Value>,
) -> ApiResult<Json<Value>> {
    if who.0.is_some() {
        return Err(forbidden("Change this on the computer itself."));
    }
    Ok(Json(crate::this_computer::update(&st, &b).await.map_err(|e| bad(&e))?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Extension;

    #[test]
    fn pairing_qr_is_a_picture() {
        let svg = qr_svg("https://my-pc.tail1234.ts.net/#pair=123456");
        assert!(svg.contains("<svg") && svg.contains("#000000"));
    }

    #[tokio::test]
    async fn switching_to_this_computer_keeps_the_pairing() {
        let d = std::env::temp_dir().join(format!("ob-conn-{}", new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        let put = |mode: &str, url: &str, token: &str| {
            let body = Json(Connection { mode: mode.into(), url: url.into(), token: token.into() });
            put_connection(State(st.clone()), Extension(AuthDevice(None)), body)
        };
        assert!(put("remote", "https://pc.example.ts.net/", "obd_abc").await.is_ok());
        let Ok(Json(local)) = put("local", "", "").await else { panic!("switching failed") };
        assert_eq!(local.mode, "local");
        assert_eq!(local.url, "https://pc.example.ts.net");
        assert_eq!(local.token, "obd_abc");
        assert_eq!(st.config.read().await.connection.token, "obd_abc");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn passwords_leave_for_a_device_only_with_a_code_made_here() {
        let d = std::env::temp_dir().join(format!("ob-export-{}", new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        st.config.write().await.vault.push(crate::config::Secret {
            name: "KEY".into(),
            value: "top-secret-9".into(),
            description: String::new(),
            bots: None,
        });
        let export = |device: Option<&str>, code: &str, secrets: bool| {
            let mut h = HeaderMap::new();
            if !code.is_empty() {
                h.insert(EXPORT_CODE_HEADER, code.parse().unwrap());
            }
            let q = ExportQuery { include_secrets: Some(if secrets { "1" } else { "0" }.into()) };
            export_data(State(st.clone()), Extension(AuthDevice(device.map(String::from))), h, Query(q))
        };
        let has_secret = |r: ApiResult<Json<Value>>| r.ok().is_some_and(|j| j.0.to_string().contains("top-secret-9"));

        assert!(has_secret(export(None, "", true).await));
        assert_eq!(export(Some("phone"), "", true).await.err().map(|e| e.status), Some(StatusCode::FORBIDDEN));
        let (from_device, _) = crate::security::new_pairing_code(&st.data_dir, false).unwrap();
        assert!(!has_secret(export(Some("phone"), &from_device, true).await));
        let (here, _) = crate::security::new_pairing_code(&st.data_dir, true).unwrap();
        assert!(has_secret(export(Some("mac"), &here, true).await));
        assert!(!has_secret(export(Some("mac"), &here, true).await));
        let Ok(plain) = export(Some("phone"), "", false).await else { panic!("a device can export without passwords") };
        assert!(!plain.0.to_string().contains("top-secret-9"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn github_patch_rejects_empty_bot_list() {
        let d = std::env::temp_dir().join(format!("ob-gh-{}", new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);

        let err_empty = github_patch(State(st.clone()), Json(AccountPatch { bots: Some(vec![]) }))
            .await
            .unwrap_err();
        assert_eq!(err_empty.status, StatusCode::BAD_REQUEST);
        assert!(err_empty.message.contains("Pick at least one Bot"));

        let err_unknown = github_patch(State(st.clone()), Json(AccountPatch { bots: Some(vec!["no-such-bot".into()]) }))
            .await
            .unwrap_err();
        assert_eq!(err_unknown.status, StatusCode::BAD_REQUEST);
        assert!(err_unknown.message.contains("Pick at least one Bot"));

        let _ = std::fs::remove_dir_all(&d);
    }
}
