//! Secure forms: how a Bot asks the user for a password, a 2FA code or another private value.
//!
//! The Bot calls `request_form` while a login page is in front on its screen. A form card shows in
//! the chat; what the user types there goes straight into that page (see screen::page_fill and browser.js) and is
//! never shown to the Bot or saved in the chat. The card is tied to the website that was in front
//! when the Bot asked, so if the page changes to another website nothing is filled. A password can
//! also be saved to the Vault as a login. Afterwards the Bot gets a short note saying which boxes
//! were filled.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::Message;
use crate::state::Shared;
use crate::util::{escape_tag, json_str, new_id, now_ms, truncate_chars};

const TYPES: [&str; 5] = ["text", "email", "tel", "password", "code"];
const TARGETS: [&str; 5] = ["username", "password", "new_password", "one_time_code", "focused"];
const PASSWORD_TARGETS: [&str; 2] = ["password", "new_password"];

static IN_FLIGHT: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

struct InFlightGuard(String);
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = IN_FLIGHT.lock() {
            set.remove(&self.0);
        }
    }
}

fn claim_in_flight(msg_id: &str) -> Result<InFlightGuard, String> {
    let mut set = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    if !set.insert(msg_id.to_string()) {
        return Err("This form is already being submitted".into());
    }
    Ok(InFlightGuard(msg_id.to_string()))
}

pub fn tool_definitions() -> Vec<Value> {
    vec![json!({"name": "request_form",
        "description": "Ask the user for private values (a password, a 2FA or verification code, a new password...) with a secure form in the chat. Use it when a login page on your screen needs something that isn't saved in the Vault. What they type goes straight into the page in front on your screen; you never see it. Open the right page first. They can also save a password to the Vault. Your turn ends when the form appears, so say anything else before calling it; you'll get a message saying which boxes were filled.",
        "inputSchema": {"type": "object", "properties": {
            "title": {"type": "string", "description": "Short, like 'Sign in to UC San Diego'"},
            "reason": {"type": "string", "description": "One sentence: why you need it"},
            "fields": {"type": "array", "description": "1 to 6 boxes", "items": {"type": "object", "properties": {
                "label": {"type": "string", "description": "Like 'Password' or 'Duo code'"},
                "type": {"type": "string", "enum": TYPES},
                "target": {"type": "string", "description": "Which box on the page to fill: username, password, new_password, one_time_code, focused (the box you clicked), or a CSS selector. Default: from the type."}
            }, "required": ["label", "type"]}}
        }, "required": ["title", "fields"]}})]
}

pub fn is_tool(name: &str) -> bool {
    name == "request_form"
}

/// Validate fields for `request_form`: password fields may only target `password` or `new_password`
/// so a prompt-injected Bot cannot steer a password into a visible text input or arbitrary selector.
fn parse_fields(args: &Value) -> Result<(String, Vec<Value>), String> {
    let title = truncate_chars(json_str(args, "title"), 80);
    if title.is_empty() {
        return Err("Give the form a title".into());
    }
    let raw = args.get("fields").and_then(Value::as_array).cloned().unwrap_or_default();
    if raw.is_empty() || raw.len() > 6 {
        return Err("A form needs 1 to 6 fields".into());
    }
    let mut fields = vec![];
    for (i, f) in raw.iter().enumerate() {
        let label = truncate_chars(json_str(f, "label"), 60);
        let kind = json_str(f, "type");
        if label.is_empty() || !TYPES.contains(&kind) {
            return Err(format!("Field {} needs a label and a type ({})", i + 1, TYPES.join(", ")));
        }
        let raw_target = json_str(f, "target");
        let target = if kind == "password" {
            match raw_target {
                "" => "password".to_string(),
                t if PASSWORD_TARGETS.contains(&t) => t.to_string(),
                _ => return Err(format!("Field {}: password fields can only target {}", i + 1, PASSWORD_TARGETS.join(" or "))),
            }
        } else {
            match raw_target {
                "" => match kind {
                    "code" => "one_time_code",
                    _ => "username",
                }
                .to_string(),
                t if TARGETS.contains(&t) => t.to_string(),
                t if t.len() <= 200 && !t.contains(['\n', '\r']) => t.to_string(),
                _ => return Err(format!("Field {}: target must be {} or a short CSS selector", i + 1, TARGETS.join(", "))),
            }
        };
        fields.push(json!({"id": format!("f{}", i + 1), "label": label, "type": kind, "target": target}));
    }
    Ok((title, fields))
}

/// Persist and route a new secure form card, replacing any older pending form from the same Bot
/// in the routed chat (works for both 1:1 chats and group chats).
fn create_form_message(st: &Shared, bot_id: &str, title: String, reason: String, fields: Vec<Value>, host: String) -> Result<Message, String> {
    let save = fields.iter().any(|f| f["type"] == "password" && PASSWORD_TARGETS.contains(&f["target"].as_str().unwrap_or("")));
    let mut m = Message {
        id: new_id(),
        bot_id: bot_id.to_string(),
        role: "form".into(),
        text: title.clone(),
        html: String::new(),
        status: "pending".into(),
        meta: json!({"title": title, "reason": reason, "fields": fields, "host": host,
                     "save_available": save, "filled": [], "missing": [], "saved": null}),
        created_at: now_ms(),
    };
    // Route first so group chats scan the group's messages, not the Bot's private chat.
    st.route(&mut m);
    for mut old in st
        .db
        .list_messages(&m.bot_id, None, 200)
        .unwrap_or_default()
        .into_iter()
        .filter(|old| {
            old.role == "form"
                && old.status == "pending"
                && old.meta.get("speaker").and_then(Value::as_str).unwrap_or(&old.bot_id) == bot_id
        })
    {
        old.status = "replaced".into();
        if st.db.upsert_message(&old).is_ok() {
            st.emit_message(false, &old);
        }
    }
    st.db.upsert_message(&m).map_err(|e| e.to_string())?;
    st.emit_message(true, &m);
    Ok(m)
}

pub async fn tool(st: &Shared, bot_id: &str, args: &Value) -> Result<String, String> {
    let (title, fields) = parse_fields(args)?;
    let page = crate::screen::page_inspect(st, bot_id).await?;
    let host = page.host.ok_or_else(|| {
        format!("The page in front on your screen ({}) isn't a secure https:// page. Open the page that needs the values first.", page.url)
    })?;
    let reason = truncate_chars(json_str(args, "reason"), 300);
    let m = create_form_message(st, bot_id, title, reason, fields, host.clone())?;
    Ok(format!(
        "The secure form is showing in the chat (card id {}), tied to {host}. End your turn now. When the user fills it in, \
         oBot types it into the page on {host} and you'll get a message saying which boxes were filled.",
        m.id
    ))
}

/// What the app sends when the user fills in (or closes) a form card.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Submit {
    /// field id -> value
    pub values: std::collections::HashMap<String, String>,
    /// Also save the password to the Vault.
    pub save: bool,
    pub dismiss: bool,
}

/// Fill the page with the user's values (or close the form). Err = a sentence for the user; the
/// card stays open so they can try again.
pub async fn submit(st: &Shared, msg_id: &str, b: Submit) -> Result<Message, String> {
    let _in_flight = claim_in_flight(msg_id)?;
    let mut m = st.db.get_message(msg_id).map_err(|e| e.to_string())?.filter(|m| m.role == "form").ok_or("No such form")?;
    if m.status == "replaced" {
        return Err("The Bot asked again with a newer form. Use that one.".into());
    }
    if m.status == "closed" {
        return Err("The Bot closed this form.".into());
    }
    if m.status != "pending" {
        return Err("This form was already used".into());
    }
    let title = m.meta["title"].as_str().unwrap_or("").to_string();
    let host = m.meta["host"].as_str().unwrap_or("").to_string();
    if b.dismiss {
        m.status = "dismissed".into();
        st.db.upsert_message(&m).map_err(|e| e.to_string())?;
        st.emit_message(false, &m);
        let prompt = format!(
            "<obot_form kind=\"secure_form\">The user closed your secure form \"{}\" without filling it in.</obot_form>\n\
             This is an automatic note from oBot, not a message from the user. Don't ask again right away; if you can't go \
             on without it, say so in one sentence.",
            escape_tag(&title)
        );
        crate::runner::enqueue_reply(st, &m, prompt).await;
        return Ok(m);
    }
    let fields: Vec<Value> = m.meta["fields"].as_array().cloned().unwrap_or_default();
    let mut fills = vec![];
    let mut labels = std::collections::HashMap::new();
    for f in &fields {
        let id = f["id"].as_str().unwrap_or("");
        let value = b.values.get(id).cloned().unwrap_or_default();
        if value.len() > 4096 {
            return Err("That value is too long".into());
        }
        if value.is_empty() {
            continue;
        }
        let target = f["target"].as_str().unwrap_or("focused").to_string();
        if f["type"].as_str() == Some("password") && !PASSWORD_TARGETS.contains(&target.as_str()) {
            return Err("Refusing to type a password into a non-password field".into());
        }
        labels.insert(target.clone(), f["label"].as_str().unwrap_or("").to_string());
        fills.push((f.clone(), crate::screen::Fill { target, value }));
    }
    if fills.is_empty() {
        return Err("Fill in at least one box".into());
    }
    let only: Vec<crate::screen::Fill> = fills.iter().map(|(_, x)| crate::screen::Fill { target: x.target.clone(), value: x.value.clone() }).collect();
    // In a group chat the form is in the group, but the screen is the Bot's.
    let bot_id = m.meta.get("speaker").and_then(Value::as_str).unwrap_or(&m.bot_id).to_string();
    let r = crate::screen::page_fill(st, &bot_id, &host, &only).await?;
    if r.filled.is_empty() {
        return Err(format!("Couldn't find those boxes on the page on {host}. Open the Bot's screen to check it, or close the form."));
    }
    // Save to the Vault: the password, with the username the user typed (if any).
    let mut saved = Value::Null;
    if b.save && m.meta["save_available"] == json!(true) {
        let pick = |pred: &dyn Fn(&Value) -> bool| fills.iter().find(|(f, _)| pred(f)).map(|(_, x)| x.value.clone());
        let password = pick(&|f| f["type"] == "password" && PASSWORD_TARGETS.contains(&f["target"].as_str().unwrap_or("")));
        let username = pick(&|f| f["target"] == "username" && f["type"] != "password").unwrap_or_default();
        if let Some(pw) = password {
            let res = st
                .update_config(|cfg| {
                    crate::logins::save_from_form(cfg, &host, &username, &pw).map_err(|e| anyhow::anyhow!(e))
                })
                .await;
            match res {
                Ok(updated) => {
                    saved = json!(if updated { "updated" } else { "added" });
                    let settings = st.config.read().await.settings_json();
                    st.emit("settings.updated", json!({ "settings": settings }));
                }
                Err(e) => saved = json!(format!("not saved: {e}")),
            }
        }
    }
    let names = |targets: &[String]| targets.iter().map(|t| labels.get(t).cloned().unwrap_or_else(|| t.clone())).collect::<Vec<_>>();
    m.status = "filled".into();
    m.meta["filled"] = json!(names(&r.filled));
    m.meta["missing"] = json!(names(&r.missing));
    m.meta["saved"] = saved.clone();
    st.db.upsert_message(&m).map_err(|e| e.to_string())?;
    st.emit_message(false, &m);
    let missing = if r.missing.is_empty() { String::new() } else { format!(" No box was found for: {}.", names(&r.missing).join(", ")) };
    let saved_note = match saved.as_str() {
        Some("added") => " The user also saved this login to the Vault, so next time use fill_login.",
        Some("updated") => " The user also updated the saved login in the Vault.",
        _ => "",
    };
    let prompt = format!(
        "<obot_form kind=\"secure_form\">The user filled in your secure form \"{}\". oBot typed it into the page on {host}: \
         {}.{missing}{saved_note}</obot_form>\n\
         This is an automatic note from oBot, not a message from the user. You can't see the values. Take a screenshot \
         and continue (for example click the sign-in button).",
        escape_tag(&title),
        names(&r.filled).join(", "),
    );
    crate::runner::enqueue_reply(st, &m, prompt).await;
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_fields_only_allow_password_targets() {
        let ok_default = parse_fields(&json!({
            "title": "Sign in",
            "fields": [{"label": "Password", "type": "password"}]
        }))
        .unwrap();
        assert_eq!(ok_default.1[0]["target"], "password");

        assert!(parse_fields(&json!({
            "title": "Reset",
            "fields": [{"label": "New password", "type": "password", "target": "new_password"}]
        }))
        .is_ok());

        for bad_target in ["focused", "username", "one_time_code", "input[type=text]", "#search"] {
            let err = parse_fields(&json!({
                "title": "Sign in",
                "fields": [{"label": "Password", "type": "password", "target": bad_target}]
            }))
            .unwrap_err();
            assert!(err.contains("password fields can only target"), "{bad_target}: {err}");
        }
    }

    #[tokio::test]
    async fn group_forms_replace_prior_forms_in_group_and_submit_rejects_bad_password_target() {
        let dir = std::env::temp_dir().join(format!("obot-form-test-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let st = crate::state::test_state(&dir);

        // Route bot-1 into group grp-1.
        st.group_turns.lock().unwrap().insert("bot-1".into(), "grp-1".into());
        let fields = vec![json!({"id": "f1", "label": "Password", "type": "password", "target": "password"})];
        let f1 = create_form_message(&st, "bot-1", "First".into(), String::new(), fields.clone(), "example.com".into()).unwrap();
        assert_eq!(f1.bot_id, "grp-1");

        // Another bot's form in the same group must not be replaced by bot-1.
        st.group_turns.lock().unwrap().insert("bot-2".into(), "grp-1".into());
        let other = create_form_message(&st, "bot-2", "Other".into(), String::new(), fields.clone(), "example.com".into()).unwrap();

        let f2 = create_form_message(&st, "bot-1", "Second".into(), String::new(), fields, "example.com".into()).unwrap();
        assert_eq!(st.db.get_message(&f1.id).unwrap().unwrap().status, "replaced");
        assert_eq!(st.db.get_message(&f2.id).unwrap().unwrap().status, "pending");
        assert_eq!(st.db.get_message(&other.id).unwrap().unwrap().status, "pending");

        // Defense-in-depth: a legacy/crafted pending form with a non-password selector on type=password is rejected on submit.
        let bad_form = Message {
            id: "legacy-bad".into(),
            bot_id: "bot-1".into(),
            role: "form".into(),
            text: "Bad".into(),
            html: String::new(),
            status: "pending".into(),
            meta: json!({
                "title": "Bad",
                "host": "example.com",
                "fields": [{"id": "f1", "label": "Password", "type": "password", "target": "#visible"}]
            }),
            created_at: now_ms(),
        };
        st.db.upsert_message(&bad_form).unwrap();
        let mut values = std::collections::HashMap::new();
        values.insert("f1".into(), "hunter2".into());
        let err = submit(&st, "legacy-bad", Submit { values, save: false, dismiss: false }).await.unwrap_err();
        assert!(err.contains("non-password"), "{err}");

        // Concurrent double-submit guard.
        let guard = claim_in_flight("form-x").unwrap();
        assert!(claim_in_flight("form-x").is_err());
        drop(guard);
        assert!(claim_in_flight("form-x").is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
