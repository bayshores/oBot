//! Chat message, file upload/download, interactive card, page, approval, and internal MCP tool API handlers.

use std::collections::HashMap;
use std::path::PathBuf;

use axum::extract::{Multipart, Path as UrlPath, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::bots::get_bot;
use crate::api::{bad, not_found, ApiError, ApiResult, AuthDevice};
use crate::db::Message;
use crate::persona::obot_note;
use crate::review::{self, ApprovalError, NO_ANSWER};
use crate::runner;
use crate::state::Shared;
use crate::util::{new_id, now_ms, preview, truncate_chars, unique_path};

pub(crate) async fn list_messages(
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
pub(crate) struct SendBody {
    text: String,
    attachments: Vec<Value>,
    reply_to: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct ReactBody {
    emoji: String,
    on: bool,
}

pub(crate) async fn react_message(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<ReactBody>) -> ApiResult<Json<Message>> {
    Ok(Json(crate::reactions::user_react(&st, &id, &b.emoji, b.on).await.map_err(|e| bad(&e))?))
}

pub(crate) async fn send_message(
    State(st): State<Shared>,
    UrlPath(id): UrlPath<String>,
    axum::Extension(who): axum::Extension<AuthDevice>,
    Json(b): Json<SendBody>,
) -> ApiResult<Json<Message>> {
    st.db.kv_set(&runner::from_device_key(&id), who.0.as_deref().unwrap_or(""));
    Ok(Json(post_user_message(&st, &id, b, None).await?))
}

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
    if let Some(old) = st.db.kv_get(&format!("withdrawn:{id}")) {
        st.db.kv_set(&format!("withdrawn:{id}"), "");
        if !old.is_empty() {
            prompt.push_str(&obot_note(&format!(
                "The user withdrew their previous message (it failed) and sent the one below instead. Ignore the withdrawn one: \"{}\"",
                truncate_chars(&old, 300)
            )));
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
    Ok(st.db.get_message(&m.id)?.unwrap_or(m))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct SteerBody {
    message_id: String,
}

pub(crate) async fn steer_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(b): Json<SteerBody>) -> ApiResult<Json<Value>> {
    get_bot(&st, &id).await?;
    Ok(Json(json!({ "ok": runner::steer(&st, &id, &b.message_id).await })))
}

pub(crate) async fn retry_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    if get_bot(&st, &id).await?.is_group() {
        crate::group::retry(&st, &id).await.map_err(|e| bad(&e))?;
        return Ok(Json(json!({ "ok": true })));
    }
    runner::retry(&st, &id).await.map_err(|e| bad(&e))?;
    Ok(Json(json!({ "ok": true })))
}

pub(crate) async fn new_conversation(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    get_bot(&st, &id).await?;
    runner::stop_and_wait(&st, &id).await;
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

pub(crate) async fn rollback_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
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

pub(crate) async fn stop_bot(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    if st.db.get_bot(&id)?.is_some_and(|b| b.is_group()) {
        crate::group::stop(&st, &id).await;
        return Ok(Json(json!({ "ok": true })));
    }
    runner::stop(&st, &id).await;
    Ok(Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------- files & pages

pub(crate) async fn upload(State(st): State<Shared>, UrlPath(id): UrlPath<String>, mut mp: Multipart) -> ApiResult<Json<Vec<Value>>> {
    let bot = get_bot(&st, &id).await?;
    let dir = PathBuf::from(&bot.workdir).join("uploads");
    tokio::fs::create_dir_all(&dir).await?;
    let mut out = vec![];
    while let Some(field) = mp.next_field().await.map_err(|e| bad(&e.to_string()))? {
        let Some(raw) = field.file_name().map(str::to_string) else { continue };
        let data = field.bytes().await.map_err(|e| bad(&e.to_string()))?;
        let dest = unique_path(&dir, &raw);
        let name = dest.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        tokio::fs::write(&dest, &data).await?;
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

pub(crate) async fn get_file(State(st): State<Shared>, UrlPath((id, path)): UrlPath<(String, String)>) -> ApiResult<Response> {
    let bot = get_bot(&st, &id).await?;
    let root = std::fs::canonicalize(&bot.workdir)?;
    let full = std::fs::canonicalize(root.join(&path)).map_err(|_| not_found("No such file"))?;
    if !full.starts_with(&root) || !full.is_file() {
        return Err(not_found("No such file"));
    }
    let bytes = tokio::fs::read(&full).await?;
    let mime = mime_guess::from_path(&full).first_or_octet_stream().to_string();
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
            (header::CONTENT_SECURITY_POLICY, "sandbox".to_string()),
        ],
        bytes,
    )
        .into_response())
}

pub(crate) async fn get_page(State(st): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    if id.len() != 32 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match tokio::fs::read(st.data_dir.join("pages").join(format!("{id}.html"))).await {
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

pub(crate) async fn get_page_picture(State(st): State<Shared>, UrlPath((id, file)): UrlPath<(String, String)>) -> Response {
    let hex = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit());
    let ok = id.len() == 32 && hex(&id) && file.split_once('.').is_some_and(|(name, ext)| hex(name) && ext.chars().all(|c| c.is_ascii_alphanumeric()));
    if !ok {
        return StatusCode::NOT_FOUND.into_response();
    }
    match tokio::fs::read(st.data_dir.join("pages").join(&id).join(&file)).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, mime_guess::from_path(&file).first_or_octet_stream().to_string()),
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

// ---------------------------------------------------------------- approvals, tools, widgets

#[derive(Deserialize)]
pub(crate) struct InternalApprove {
    bot_id: String,
    tool_name: String,
    #[serde(default)]
    input: Value,
}

pub(crate) async fn internal_approve(State(st): State<Shared>, Json(b): Json<InternalApprove>) -> ApiResult<Json<Value>> {
    let allowed = match review::decide(&st, &b.bot_id, &b.tool_name, &b.input, None).await {
        Ok(allow) => allow,
        Err(ApprovalError::TimedOut) => return Ok(Json(json!({ "behavior": "deny", "message": NO_ANSWER }))),
        Err(ApprovalError::Other(e)) => return Err(ApiError::from(e)),
    };
    Ok(Json(if allowed {
        json!({ "behavior": "allow", "updatedInput": b.input })
    } else {
        json!({ "behavior": "deny", "message": "The user said no to this action. Don't retry it; ask them in the chat if you're unsure what to do." })
    }))
}

#[derive(Deserialize)]
pub(crate) struct Decision {
    decision: String,
}

pub(crate) async fn decide_approval(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(d): Json<Decision>) -> ApiResult<Json<Value>> {
    let found = review::resolve_approval(&st, &id, &d.decision).await?;
    if found.is_none() {
        return Err(not_found("This request already ended"));
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub(crate) struct ToolCall {
    bot_id: String,
    name: String,
    #[serde(default)]
    arguments: Value,
}

pub(crate) async fn internal_tool(State(st): State<Shared>, Json(c): Json<ToolCall>) -> Json<Value> {
    let r = crate::tools::call(&st, &c.bot_id, &c.name, &c.arguments).await;
    let image = r.image.map(|(data, mime)| json!({ "data": data, "mime": mime }));
    Json(json!({ "text": r.text, "is_error": r.is_error, "image": image }))
}

#[derive(Deserialize)]
pub(crate) struct Answer {
    value: String,
}

fn skip_open_questions(st: &Shared, chat: &str) {
    let open = st
        .db
        .list_messages(chat, None, 100)
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.role == "widget" && crate::tools::card_open(m));
    for mut q in open {
        q.status = "skipped".into();
        if st.db.upsert_message(&q).is_ok() {
            st.emit_message(false, &q);
        }
    }
}

pub(crate) async fn answer_widget(State(st): State<Shared>, UrlPath(id): UrlPath<String>, Json(a): Json<Answer>) -> ApiResult<Json<Message>> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn writing_a_message_skips_open_questions() {
        let d = std::env::temp_dir().join(format!("ob-skip-{}", new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        let q = |id: &str, answer: Value| Message {
            id: id.into(),
            bot_id: "b".into(),
            role: "widget".into(),
            text: "Which day?".into(),
            html: String::new(),
            status: "done".into(),
            meta: json!({"question": "Which day?", "options": ["Mon"], "answer": answer}),
            created_at: now_ms(),
        };
        st.db.upsert_message(&q("open", json!(null))).unwrap();
        st.db.upsert_message(&q("done", json!("Mon"))).unwrap();
        skip_open_questions(&st, "b");
        assert_eq!(st.db.get_message("open").unwrap().unwrap().status, "skipped");
        assert_eq!(st.db.get_message("done").unwrap().unwrap().status, "done");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn get_file_sets_nosniff_and_sandbox_csp_headers() {
        let d = std::env::temp_dir().join(format!("ob-file-hdr-{}", new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        st.config.write().await.workspace_root = d.join("bots").to_string_lossy().into();
        let bot = crate::bots::create(&st, &crate::bots::NewBot { name: "F".into(), ..Default::default() }).await.unwrap();
        std::fs::write(PathBuf::from(&bot.workdir).join("note.html"), "<script>alert(1)</script>").unwrap();

        let resp = get_file(State(st), UrlPath((bot.id, "note.html".into()))).await.unwrap();
        assert_eq!(resp.headers().get(header::X_CONTENT_TYPE_OPTIONS).and_then(|v| v.to_str().ok()), Some("nosniff"));
        assert_eq!(resp.headers().get(header::CONTENT_SECURITY_POLICY).and_then(|v| v.to_str().ok()), Some("sandbox"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn always_allow_on_a_mac_card_saves_its_rule() {
        let d = std::env::temp_dir().join(format!("ob-always-{}", new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        let ask = {
            let st = st.clone();
            tokio::spawn(async move {
                let input = json!({"command": "git status", "computer": "proled"});
                review::ask_approval(&st, "b", "mcp__obot__my_computer_run", "Run git status", &input, "Run git commands that only read on proled", "", None).await
            })
        };
        let id = loop {
            if let Some(id) = st.approvals.lock().await.keys().next().cloned() {
                break id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        let decision = Json(Decision { decision: "always".into() });
        assert!(decide_approval(State(st.clone()), UrlPath(id), decision).await.is_ok());
        assert!(ask.await.unwrap().unwrap());
        let cfg = st.config.read().await;
        assert_eq!(cfg.review_allow, vec!["Run git commands that only read on proled".to_string()]);
        assert!(cfg.allow_rules.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
