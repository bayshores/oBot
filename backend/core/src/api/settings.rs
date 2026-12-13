//! Settings, preferences, vault, logins, contacts, MCP server, update, and local folder API handlers.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::extract::{Path as UrlPath, Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::{
    bad, bad_code, effort_level, forbidden, model_name, not_found, update_config, ApiResult,
    AuthDevice,
};
use crate::computer::computer_json;
use crate::config::Secret;
use crate::db::Message;
use crate::state::Shared;
use crate::util::now_ms;

// ---------------------------------------------------------------- prefs & settings

pub(crate) async fn get_prefs(State(st): State<Shared>) -> Json<Value> {
    Json(st.config.read().await.prefs.clone())
}

pub(crate) async fn put_prefs(State(st): State<Shared>, Json(v): Json<Value>) -> ApiResult<Json<Value>> {
    if !v.is_object() {
        return Err(bad("prefs must be an object"));
    }
    let saved = v.clone();
    update_config(&st, move |cfg| {
        cfg.prefs = saved;
        Ok(())
    })
    .await?;
    Ok(Json(v))
}

pub(crate) async fn get_settings(State(st): State<Shared>) -> Json<Value> {
    Json(st.config.read().await.settings_json())
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct SettingsBody {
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
    keep_awake: Option<bool>,
    auto_review: Option<bool>,
    auto_update: Option<bool>,
    review_allow: Option<Vec<String>>,
    review_ask: Option<Vec<String>>,
    protected_sites: Option<Vec<String>>,
    timezone: Option<String>,
}

pub(crate) async fn put_settings(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(b): Json<SettingsBody>,
) -> ApiResult<Json<Value>> {
    if b.mac_sandbox.is_some() && who.0.is_some() {
        return Err(forbidden("Only this computer's own oBot app can change its sandbox setting."));
    }
    if b.keep_awake.is_some() && who.0.is_some() {
        return Err(forbidden("Only this computer's own oBot app can change its keep-awake setting."));
    }
    let tz_changed = update_config(&st, move |cfg| {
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
            cfg.allow_rules = v
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| crate::config::usable_rule(s))
                .collect();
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
        if let Some(v) = b.keep_awake {
            cfg.keep_awake = v;
        }
        if let Some(v) = b.auto_review {
            cfg.auto_review = v;
        }
        if let Some(v) = b.auto_update {
            cfg.auto_update = v;
        }
        if let Some(v) = b.review_allow {
            cfg.review_allow = crate::review::clean_rules(v).map_err(|e| bad(&e))?;
        }
        if let Some(v) = b.review_ask {
            cfg.review_ask = crate::review::clean_rules(v).map_err(|e| bad(&e))?;
        }
        if let Some(v) = b.protected_sites {
            cfg.protected_sites = crate::logins::clean_sites(&v).map_err(|e| bad(&e))?;
        }
        // Validate timezone last so process-wide timezone only updates once all fields pass.
        let mut tz_changed = false;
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
        Ok(tz_changed)
    })
    .await?;

    if tz_changed {
        let now = now_ms();
        for mut r in st.db.routines_for(None).unwrap_or_default() {
            if r.enabled && !crate::routines::Schedule::parse(&r.schedule).is_ok_and(|s| s.is_once()) {
                r.next_run_at = crate::routines::next_run(&r.schedule, now);
                let _ = st.db.upsert_routine(&r);
                st.emit("routines.updated", json!({ "bot_id": r.bot_id }));
            }
        }
    }
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Ok(Json(settings))
}

async fn emit_settings(st: &Shared) -> Json<Value> {
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    Json(settings)
}

// ---------------------------------------------------------------- MCP servers & updates

/// Add or replace one of the user's MCP servers.
pub(crate) async fn add_mcp_server(State(st): State<Shared>, Json(v): Json<Value>) -> ApiResult<Json<Value>> {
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
        json!({
            "name": name,
            "type": "stdio",
            "command": command,
            "args": v.get("args").cloned().unwrap_or(json!([])),
            "env": v.get("env").cloned().unwrap_or(json!({})),
        })
    };
    update_config(&st, move |cfg| {
        cfg.mcp_servers.retain(|s| s.get("name").and_then(Value::as_str) != Some(name.as_str()));
        cfg.mcp_servers.push(entry);
        Ok(())
    })
    .await?;
    Ok(emit_settings(&st).await)
}

pub(crate) async fn remove_mcp_server(State(st): State<Shared>, UrlPath(name): UrlPath<String>) -> ApiResult<Json<Value>> {
    update_config(&st, move |cfg| {
        cfg.mcp_servers.retain(|s| s.get("name").and_then(Value::as_str) != Some(name.as_str()));
        Ok(())
    })
    .await?;
    Ok(emit_settings(&st).await)
}

/// Updates › "Update Claude Code": runs `claude update` on the bots' computer.
pub(crate) async fn update_claude(State(st): State<Shared>) -> ApiResult<Json<Value>> {
    let path = st.config.read().await.claude_path.clone();
    let claude = crate::computer::find_claude(&path)
        .ok_or_else(|| bad_code("setup_required", "Claude Code isn't installed on this computer"))?;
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
pub(crate) async fn update_status() -> ApiResult<Json<Value>> {
    Ok(Json(
        tokio::task::spawn_blocking(|| crate::update::status(crate::VERSION))
            .await
            .map_err(|e| bad(&e.to_string()))?,
    ))
}

/// Install the newer oBot on this computer and start again (Windows, see update.rs).
pub(crate) async fn install_update(State(st): State<Shared>) -> ApiResult<Json<Value>> {
    let version = crate::update::apply_update(&st).await.map_err(|e| {
        if e.contains("already the newest version") {
            bad_code("up_to_date", &e)
        } else {
            bad(&e)
        }
    })?;
    Ok(Json(json!({ "ok": true, "version": version })))
}

/// Settings › General › Sign Out: signs Claude Code out on this computer.
pub(crate) async fn logout_claude(State(st): State<Shared>) -> ApiResult<Json<Value>> {
    let path = st.config.read().await.claude_path.clone();
    let claude = crate::computer::find_claude(&path)
        .ok_or_else(|| bad_code("setup_required", "Claude Code isn't installed on this computer"))?;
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

// ---------------------------------------------------------------- vault, logins & contacts

/// Hide saved secret values in earlier chats and memories (runs in the background).
pub(crate) fn spawn_redact_history(st: Shared) {
    tokio::task::spawn_blocking(move || match st.db.redact_history() {
        Ok(0) => {}
        Ok(n) => tracing::info!("vault: hid secret values in {n} saved messages/memories"),
        Err(e) => tracing::warn!("vault: couldn't check saved chats for secret values: {e}"),
    });
}

#[derive(Deserialize)]
pub(crate) struct SecretIn {
    name: String,
    #[serde(default)]
    value: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    bots: Option<Vec<String>>,
}

pub(crate) async fn add_secret(State(st): State<Shared>, Json(s): Json<SecretIn>) -> ApiResult<Json<Value>> {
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
    let description = s.description.trim().to_string();
    let incoming_value = s.value;
    update_config(&st, move |cfg| {
        let value = if new_value {
            incoming_value
        } else {
            let old = cfg.vault.iter().find(|x| x.name == name).map(|x| x.value.clone());
            let Some(value) = old else { return Err(bad("Enter the secret's value")) };
            if crate::vault::is_locked(&value) {
                return Err(bad("This secret is locked on this computer. Enter its value again."));
            }
            value
        };
        let pos = cfg.vault.iter().position(|x| x.name == name);
        let secret = Secret { name, value, description, bots };
        match pos {
            Some(i) => cfg.vault[i] = secret,
            None => cfg.vault.push(secret),
        }
        Ok(())
    })
    .await?;
    if new_value {
        spawn_redact_history(st.clone());
    }
    Ok(emit_settings(&st).await)
}

pub(crate) async fn remove_secret(State(st): State<Shared>, UrlPath(name): UrlPath<String>) -> ApiResult<Json<Value>> {
    update_config(&st, move |cfg| {
        cfg.vault.retain(|x| x.name != name);
        Ok(())
    })
    .await?;
    Ok(emit_settings(&st).await)
}

fn bot_ids(st: &Shared) -> ApiResult<Vec<String>> {
    Ok(st.db.list_bots()?.into_iter().map(|b| b.id).collect())
}

pub(crate) async fn add_login(State(st): State<Shared>, Json(b): Json<crate::logins::LoginIn>) -> ApiResult<Json<Value>> {
    let known = bot_ids(&st)?;
    update_config(&st, move |cfg| {
        if cfg.logins.len() >= crate::logins::MAX_LOGINS {
            return Err(bad("Your vault is full"));
        }
        let l = crate::logins::clean_login(b, None, &known).map_err(|e| bad(&e))?;
        cfg.logins.push(l);
        Ok(())
    })
    .await?;
    spawn_redact_history(st.clone());
    Ok(emit_settings(&st).await)
}

pub(crate) async fn edit_login(
    State(st): State<Shared>,
    UrlPath(id): UrlPath<String>,
    Json(b): Json<crate::logins::LoginIn>,
) -> ApiResult<Json<Value>> {
    let known = bot_ids(&st)?;
    let new_password = !b.password.is_empty();
    update_config(&st, move |cfg| {
        let i = cfg.logins.iter().position(|l| l.id == id).ok_or_else(|| not_found("No such login"))?;
        let l = crate::logins::clean_login(b, Some(&cfg.logins[i]), &known).map_err(|e| bad(&e))?;
        cfg.logins[i] = l;
        Ok(())
    })
    .await?;
    if new_password {
        spawn_redact_history(st.clone());
    }
    Ok(emit_settings(&st).await)
}

pub(crate) async fn remove_login(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    update_config(&st, move |cfg| {
        cfg.logins.retain(|l| l.id != id);
        Ok(())
    })
    .await?;
    Ok(emit_settings(&st).await)
}

pub(crate) async fn add_contact(State(st): State<Shared>, Json(c): Json<crate::logins::Contact>) -> ApiResult<Json<Value>> {
    let known = bot_ids(&st)?;
    update_config(&st, move |cfg| {
        if cfg.contacts.len() >= crate::logins::MAX_CONTACTS {
            return Err(bad("You can save at most 50 contact info entries"));
        }
        let c = crate::logins::clean_contact(c, None, &known).map_err(|e| bad(&e))?;
        cfg.contacts.push(c);
        Ok(())
    })
    .await?;
    Ok(emit_settings(&st).await)
}

pub(crate) async fn edit_contact(
    State(st): State<Shared>,
    UrlPath(id): UrlPath<String>,
    Json(c): Json<crate::logins::Contact>,
) -> ApiResult<Json<Value>> {
    let known = bot_ids(&st)?;
    update_config(&st, move |cfg| {
        let i = cfg.contacts.iter().position(|x| x.id == id).ok_or_else(|| not_found("No such contact info"))?;
        let c = crate::logins::clean_contact(c, Some(&cfg.contacts[i]), &known).map_err(|e| bad(&e))?;
        cfg.contacts[i] = c;
        Ok(())
    })
    .await?;
    Ok(emit_settings(&st).await)
}

pub(crate) async fn remove_contact(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    update_config(&st, move |cfg| {
        cfg.contacts.retain(|c| c.id != id);
        Ok(())
    })
    .await?;
    Ok(emit_settings(&st).await)
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct LoginImport {
    rows: Vec<crate::logins::ImportRow>,
    apply: bool,
}

/// Logins from a password manager's CSV export (the app reads the file into rows).
pub(crate) async fn import_logins(State(st): State<Shared>, Json(b): Json<LoginImport>) -> ApiResult<Json<Value>> {
    if b.rows.len() > 10_000 {
        return Err(bad("That file has too many rows"));
    }
    if !b.apply {
        let mut cfg = st.config.read().await.clone();
        return Ok(Json(crate::logins::import(&mut cfg, &b.rows, false)));
    }
    let rows = b.rows;
    let mut out = update_config(&st, move |cfg| Ok(crate::logins::import(cfg, &rows, true))).await?;
    spawn_redact_history(st.clone());
    let Json(settings) = emit_settings(&st).await;
    out["settings"] = settings;
    Ok(Json(out))
}

/// The user filled in (or closed) a secure form card (secure_form.rs).
pub(crate) async fn submit_form(
    State(st): State<Shared>,
    UrlPath(id): UrlPath<String>,
    Json(b): Json<crate::secure_form::Submit>,
) -> ApiResult<Json<Message>> {
    Ok(Json(crate::secure_form::submit(&st, &id, b).await.map_err(|e| bad(&e))?))
}

// ---------------------------------------------------------------- computer & local folders

/// `?refresh=1` re-checks Claude Code right away (the setup screen's "Check again").
pub(crate) async fn get_computer(State(st): State<Shared>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    if q.get("refresh").map(String::as_str) == Some("1") {
        crate::computer::forget_claude_info();
    }
    Json(computer_json(&st).await)
}

#[derive(Deserialize)]
pub(crate) struct FolderBody {
    path: String,
}

async fn validate_open_folder_path(st: &Shared, raw: &str) -> ApiResult<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(bad("That folder doesn't exist"));
    }
    let target = PathBuf::from(trimmed);
    if !target.is_dir() {
        return Err(bad("That folder doesn't exist"));
    }
    let canon = std::fs::canonicalize(&target).map_err(|_| bad("That folder doesn't exist"))?;

    let mut roots: Vec<PathBuf> = vec![st.data_dir.clone()];
    {
        let cfg = st.config.read().await;
        if !cfg.workspace_root.trim().is_empty() {
            roots.push(PathBuf::from(&cfg.workspace_root));
        }
        if !cfg.this_computer.home.trim().is_empty() {
            roots.push(PathBuf::from(&cfg.this_computer.home));
        }
        for f in &cfg.this_computer.folders {
            if !f.trim().is_empty() {
                roots.push(PathBuf::from(f));
            }
        }
    }
    for b in st.db.list_bots().unwrap_or_default() {
        if !b.workdir.trim().is_empty() {
            roots.push(PathBuf::from(b.workdir));
        }
    }

    let allowed = roots.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|r| canon == r || canon.starts_with(&r))
            .unwrap_or_else(|_| Path::new(&canon).starts_with(root))
    });
    if !allowed {
        return Err(forbidden("That folder isn't inside an oBot workspace or shared folder."));
    }
    Ok(canon)
}

pub(crate) async fn open_folder(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(b): Json<FolderBody>,
) -> ApiResult<Json<Value>> {
    if who.0.is_some() {
        return Err(forbidden("Only this computer's own oBot app can open local folders."));
    }
    let p = validate_open_folder_path(&st, &b.path).await?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    #[tokio::test]
    async fn put_settings_invalid_timezone_leaves_config_untouched() {
        let dir = std::env::temp_dir().join(format!("ob-settings-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let st = crate::state::test_state(&dir);
        let before_review = st.config.read().await.auto_review;
        let before_tz = st.config.read().await.timezone.clone();

        let body = SettingsBody {
            auto_review: Some(!before_review),
            timezone: Some("Not/A_Real_Timezone".into()),
            ..Default::default()
        };
        let err = put_settings(State(st.clone()), axum::Extension(AuthDevice(None)), Json(body))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("timezone") || err.message.contains("Timezone"));

        let cfg = st.config.read().await;
        assert_eq!(cfg.auto_review, before_review, "failed put_settings must not leave memory half-mutated");
        assert_eq!(cfg.timezone, before_tz);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn open_folder_rejects_paired_device_and_outside_paths() {
        let dir = std::env::temp_dir().join(format!("ob-settings-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let st = crate::state::test_state(&dir);
        let workspace = dir.join("workspace");
        let outside = std::env::temp_dir().join(format!("obot-outside-{}", crate::util::new_id()));
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        {
            let mut cfg = st.config.write().await;
            cfg.workspace_root = workspace.to_string_lossy().into_owned();
        }

        // Paired device must be rejected even for an allowed workspace folder.
        let err = open_folder(
            State(st.clone()),
            axum::Extension(AuthDevice(Some("phone".into()))),
            Json(FolderBody { path: workspace.to_string_lossy().into_owned() }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::FORBIDDEN);

        // Path outside allowed roots must be rejected.
        let outside_err = validate_open_folder_path(&st, &outside.to_string_lossy()).await.unwrap_err();
        assert_eq!(outside_err.status, StatusCode::FORBIDDEN);

        // Path inside workspace_root is allowed.
        let ok = validate_open_folder_path(&st, &workspace.to_string_lossy()).await;
        assert!(ok.is_ok());

        let _ = std::fs::remove_dir_all(&outside);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
