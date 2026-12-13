//! Bot, group, routine, memory, skill, library, bootstrap, search, and usage API handlers.

use std::collections::HashMap;
use std::path::PathBuf;

use axum::extract::{Path as UrlPath, Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::{bad, file_key, model_name, not_found, update_config, ApiResult, AuthDevice};
use crate::computer::computer_json;
use crate::db::{Bot, Memory, Routine};
use crate::runner;
use crate::security::sha256_hex;
use crate::state::{AppState, Shared};
use crate::util::{new_id, now_ms, truncate_chars};

pub(crate) async fn get_bot(st: &AppState, id: &str) -> ApiResult<Bot> {
    st.db.get_bot(id)?.ok_or_else(|| not_found("No such bot"))
}

async fn waiting_reason_for(st: &AppState, view: &Bot) -> Option<&'static str> {
    let has_approval = {
        let approvals = st.approvals.lock().await;
        if view.is_group() {
            approvals.values().any(|p| view.members.contains(&p.bot_id))
        } else {
            approvals.values().any(|p| p.bot_id == view.id)
        }
    };
    if has_approval || view.activity.get("label").and_then(Value::as_str) == Some("Waiting for your OK") {
        return Some("approval");
    }
    if view.running && view.activity.get("kind").and_then(Value::as_str) == Some("waiting_for_you") {
        return Some("question");
    }
    None
}

/// Bot JSON view with live status + structured `waiting_reason` ("approval" | "question" | null).
pub(crate) async fn bot_json(st: &AppState, bot: Bot) -> Value {
    let view = st.bot_view(bot).await;
    let waiting_reason = waiting_reason_for(st, &view).await;
    let mut v = serde_json::to_value(&view).unwrap_or_else(|_| json!({}));
    if let Some(o) = v.as_object_mut() {
        o.insert("waiting_reason".into(), json!(waiting_reason));
    }
    v
}

async fn all_bots(st: &AppState) -> ApiResult<Vec<Value>> {
    let mut out = vec![];
    for b in st.db.list_bots()?.into_iter().chain(st.db.list_groups()?) {
        out.push(bot_json(st, b).await);
    }
    Ok(out)
}

pub(crate) async fn bootstrap(
    State(st): State<Shared>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    if let (Some(id), Some(platform)) = (&who.0, q.get("platform").map(|p| truncate_chars(p.trim(), 30)).filter(|p| !p.is_empty())) {
        let needs_save = st
            .config
            .read()
            .await
            .devices
            .iter()
            .any(|d| &d.id == id && d.platform != platform);
        if needs_save {
            let id = id.clone();
            update_config(&st, move |cfg| {
                if let Some(d) = cfg.devices.iter_mut().find(|d| d.id == id) {
                    d.platform = platform;
                }
                Ok(())
            })
            .await?;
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
        "usage": runner::usage_json(&st),
        "version": crate::VERSION,
        "file_key": fk,
    })))
}

pub(crate) async fn list_bots(State(st): State<Shared>) -> ApiResult<Json<Vec<Value>>> {
    Ok(Json(all_bots(&st).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct BotBody {
    name: Option<String>,
    color: Option<String>,
    shape: Option<String>,
    instructions: Option<String>,
    model: Option<String>,
    hidden: Option<bool>,
    label: Option<String>,
    pinned: Option<bool>,
    notifications: Option<bool>,
    members: Option<Vec<String>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct GroupBody {
    name: String,
    members: Vec<String>,
}

pub(crate) async fn create_group(State(st): State<Shared>, Json(b): Json<GroupBody>) -> ApiResult<Json<Value>> {
    let g = crate::group::create(&st, &b.name, &b.members).await.map_err(|e| bad(&e))?;
    Ok(Json(bot_json(&st, g).await))
}

pub(crate) async fn create_bot(State(st): State<Shared>, Json(b): Json<BotBody>) -> ApiResult<Json<Value>> {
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
    Ok(Json(bot_json(&st, bot).await))
}

pub(crate) async fn patch_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<BotBody>) -> ApiResult<Json<Value>> {
    let mut bot = get_bot(&st, &id).await?;
    if bot.is_group() {
        let mut g = crate::group::update(&st, &id, b.name, b.members).await.map_err(|e| bad(&e))?;
        if let Some(v) = b.pinned { g.pinned = v; }
        if let Some(v) = b.notifications { g.notifications = v; }
        st.db.upsert_bot(&g)?;
        let g = bot_json(&st, g).await;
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
    if let Some(v) = b.label { bot.label = truncate_chars(v.trim(), 60); }
    if let Some(v) = b.pinned { bot.pinned = v; }
    if let Some(v) = b.notifications { bot.notifications = v; }
    st.db.upsert_bot(&bot)?;
    let view = bot_json(&st, bot).await;
    st.emit("bot.updated", json!({ "bot": view }));
    Ok(Json(view))
}

pub(crate) async fn delete_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    if get_bot(&st, &id).await?.is_group() {
        crate::group::delete(&st, &id).await.map_err(|e| bad(&e))?;
        return Ok(Json(json!({ "ok": true })));
    }
    crate::bots::delete(&st, &id).await.map_err(|e| bad(&e))?;
    Ok(Json(json!({ "ok": true })))
}

pub(crate) async fn reset_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let mut bot = get_bot(&st, &id).await?;
    if bot.is_group() {
        crate::group::forget_history(&st, &bot).await;
    } else {
        runner::stop_and_wait(&st, &id).await;
    }
    st.db.clear_messages(&id)?;
    bot.session_id.clear();
    bot.last_preview.clear();
    bot.unread = 0;
    st.db.upsert_bot(&bot)?;
    st.emit("messages.cleared", json!({ "bot_id": id }));
    st.emit_bot(&id).await;
    Ok(Json(json!({ "ok": true })))
}

pub(crate) async fn read_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let mut bot = get_bot(&st, &id).await?;
    st.db.mark_routines_read(&id);
    if bot.unread != 0 {
        bot.unread = 0;
        st.db.upsert_bot(&bot)?;
        st.emit_bot(&id).await;
    }
    Ok(Json(json!({ "ok": true })))
}

pub(crate) async fn unread_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let mut bot = get_bot(&st, &id).await?;
    if bot.unread == 0 {
        bot.unread = 1;
        st.db.upsert_bot(&bot)?;
        st.emit_bot(&id).await;
    }
    Ok(Json(json!({ "ok": true })))
}

pub(crate) async fn make_main(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let bot = get_bot(&st, &id).await?;
    let old = st.db.kv_get("main_bot");
    st.db.kv_set("main_bot", &bot.id);
    if let Some(o) = old {
        st.emit_bot(&o).await;
    }
    st.emit_bot(&id).await;
    Ok(Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------- routines & memories

fn routine_detail(st: &Shared, r: &Routine) -> Value {
    let mut v = crate::routines::routine_json(r);
    v["playbook"] = json!(r.playbook);
    v["playbook_stale"] = json!(!r.playbook.trim().is_empty() && crate::routines::playbook_stale(r));
    v["last"] = st
        .db
        .kv_get(&format!("{}{}", runner::ROUTINE_LAST, r.id))
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    v
}

pub(crate) async fn list_routines(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<Value>>> {
    Ok(Json(st.db.routines_for(Some(&id))?.iter().map(|r| routine_detail(&st, r)).collect()))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct RoutinePatch {
    name: Option<String>,
    prompt: Option<String>,
    schedule: Option<Value>,
    enabled: Option<bool>,
    model: Option<String>,
    playbook: Option<String>,
}

pub(crate) async fn patch_routine(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(p): Json<RoutinePatch>) -> ApiResult<Json<Value>> {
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

pub(crate) async fn run_routine_now(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    let r = st.db.get_routine(&id)?.ok_or_else(|| not_found("No such routine"))?;
    runner::add_event(&st, &r.bot_id, &format!("Testing routine: {}", r.name), json!({"kind": "routine-run", "routine_id": r.id}));
    runner::enqueue_routine(&st, &r.bot_id, &r.id, true).await;
    Ok(Json(json!({ "ok": true })))
}

pub(crate) async fn delete_routine(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    if let Some(r) = st.db.get_routine(&id)? {
        st.db.delete_routine(&id)?;
        st.emit("routines.updated", json!({ "bot_id": r.bot_id }));
    }
    Ok(Json(json!({ "ok": true })))
}

pub(crate) async fn list_memories(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    Ok(Json(json!(st.db.memories_for(&id)?)))
}

pub(crate) async fn delete_memory(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    st.db.delete_memory(&id)?;
    st.emit("memories.updated", json!({}));
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub(crate) struct ImportBody {
    text: String,
}

pub(crate) async fn import_memories(State(st): State<Shared>, Json(b): Json<ImportBody>) -> ApiResult<Json<Value>> {
    let mut n = 0;
    for line in b.text.lines() {
        let fact = line
            .trim()
            .trim_start_matches(|c: char| c == '-' || c == '*' || c == '•' || c.is_ascii_digit() || c == '.' || c == ')')
            .trim();
        if fact.len() < 3 {
            continue;
        }
        st.db.add_memory(&Memory {
            id: new_id()[..8].to_string(),
            bot_id: None,
            text: truncate_chars(fact, 500),
            created_at: now_ms(),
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

// ---------------------------------------------------------------- skills, library, usage, search

pub(crate) async fn list_skills(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<Value>>> {
    let bot = get_bot(&st, &id).await?;
    Ok(Json(crate::skills::list(&bot.workdir)))
}

#[derive(Deserialize)]
pub(crate) struct SkillBody {
    #[serde(default)]
    description: String,
    body: String,
}

pub(crate) async fn put_skill(
    State(st): State<Shared>,
    UrlPath((id, name)): UrlPath<(String, String)>,
    Json(b): Json<SkillBody>,
) -> ApiResult<Json<Value>> {
    let bot = get_bot(&st, &id).await?;
    crate::skills::save(&bot.workdir, &name, &b.description, &b.body).map_err(|e| bad(&e))?;
    Ok(Json(json!({ "ok": true })))
}

pub(crate) async fn delete_skill(State(st): State<Shared>, UrlPath((id, name)): UrlPath<(String, String)>) -> ApiResult<Json<Value>> {
    let bot = get_bot(&st, &id).await?;
    if crate::skills::valid_name(&name) {
        let _ = std::fs::remove_dir_all(crate::skills::dir(&bot.workdir).join(&name));
    }
    Ok(Json(json!({ "ok": true })))
}

pub(crate) async fn list_library(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<Value>>> {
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

pub(crate) async fn get_usage(State(st): State<Shared>) -> Json<Value> {
    Json(runner::usage_json(&st))
}

pub(crate) async fn search(State(st): State<Shared>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Json<Value>> {
    let q = q.get("q").map(|s| s.trim().to_string()).unwrap_or_default();
    if q.is_empty() {
        return Ok(Json(json!({ "bots": [], "messages": [] })));
    }
    let lower = q.to_lowercase();
    let bots: Vec<Value> = all_bots(&st)
        .await?
        .into_iter()
        .filter(|b| b["name"].as_str().unwrap_or("").to_lowercase().contains(&lower))
        .collect();
    let messages = st.db.search_messages(&[q.as_str()], None, 50)?;
    Ok(Json(json!({ "bots": bots, "messages": messages })))
}
