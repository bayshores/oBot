//! oBot's MCP tool registry and core chat tools (served through mcp.rs).
//! One static table (`TOOL_SPECS`) owns tool routing, wait-timeout hints, after-ask hooks,
//! and status activity labels so adding a tool only needs one entry.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::db::Message;
use crate::state::Shared;
use crate::util::{json_str, new_id, now_ms, truncate_chars};

pub(crate) use crate::bots::find_bot;
pub use crate::memory_tidy::{recall_text, MAX_FACT, RECENT_LOG};

#[derive(Clone, Copy)]
enum Match {
    Exact(&'static str),
    Prefix(&'static str),
}

#[derive(Clone, Copy)]
enum Handler {
    Local,
    Memory,
    Routine,
    Bot,
    Permission,
    Screen,
    Logins,
    SecureForm,
    Accounts,
    Calendar,
    Drive,
    Github,
    Jobs,
    UserComputers,
    Relay,
    Reactions,
}

struct ToolSpec {
    pat: Match,
    handler: Handler,
    waits_for_user: bool,
    after_ask: bool,
    activity_kind: &'static str,
    activity_label: &'static str,
}

impl ToolSpec {
    const fn exact(
        name: &'static str,
        handler: Handler,
        waits_for_user: bool,
        after_ask: bool,
        activity_kind: &'static str,
        activity_label: &'static str,
    ) -> Self {
        Self { pat: Match::Exact(name), handler, waits_for_user, after_ask, activity_kind, activity_label }
    }

    const fn prefix(
        prefix: &'static str,
        handler: Handler,
        waits_for_user: bool,
        activity_kind: &'static str,
        activity_label: &'static str,
    ) -> Self {
        Self { pat: Match::Prefix(prefix), handler, waits_for_user, after_ask: false, activity_kind, activity_label }
    }

    fn matches(&self, name: &str) -> bool {
        match self.pat {
            Match::Exact(s) => name == s,
            Match::Prefix(p) => name.starts_with(p),
        }
    }
}

/// Single source of truth for oBot tool dispatch, wait timeouts, after-ask hooks, and UI status.
/// Exact names must come before prefix fallbacks for the same family.
const TOOL_SPECS: &[ToolSpec] = &[
    // Core chat & UI tools
    ToolSpec::exact("ask_user", Handler::Local, false, true, "waiting_for_you", "Waiting for you"),
    ToolSpec::exact("request_control", Handler::Local, false, true, "waiting_for_you", "Waiting for you"),
    ToolSpec::exact("request_form", Handler::SecureForm, false, true, "waiting_for_you", "Waiting for you"),
    ToolSpec::exact("send_file", Handler::Local, false, false, "working", "Sending a file"),
    ToolSpec::exact("send_message", Handler::Local, false, false, "working", "Writing to you"),
    ToolSpec::exact("show_page", Handler::Local, false, false, "working", "Making a page"),
    ToolSpec::exact("search_chats", Handler::Local, false, false, "thinking", "Searching past chats"),
    ToolSpec::exact("close_card", Handler::Local, false, false, "working", "Closing a question"),
    ToolSpec::exact("save_skill", Handler::Local, false, false, "working", "Saving a skill"),
    ToolSpec::exact("set_status", Handler::Local, false, false, "working", "Working"),
    // Memory
    ToolSpec::exact("remember", Handler::Memory, false, false, "thinking", "Remembering"),
    ToolSpec::exact("recall", Handler::Memory, false, false, "thinking", "Remembering"),
    ToolSpec::exact("update_memory", Handler::Memory, false, false, "thinking", "Remembering"),
    ToolSpec::exact("forget", Handler::Memory, false, false, "thinking", "Remembering"),
    // Routines & check-ins
    ToolSpec::exact("check_back_later", Handler::Routine, false, false, "working", "Working"),
    ToolSpec::exact("create_routine", Handler::Routine, false, false, "working", "Working"),
    ToolSpec::exact("list_routines", Handler::Routine, false, false, "working", "Working"),
    ToolSpec::exact("update_routine", Handler::Routine, false, false, "working", "Working"),
    ToolSpec::exact("delete_routine", Handler::Routine, false, false, "working", "Working"),
    ToolSpec::exact("move_routine", Handler::Routine, false, false, "working", "Updating your Bots"),
    // Bot management & permissions
    ToolSpec::exact("list_bots", Handler::Bot, false, false, "reading_file", "Looking at your Bots"),
    ToolSpec::exact("get_bot", Handler::Bot, false, false, "reading_file", "Looking at your Bots"),
    ToolSpec::exact("create_bot", Handler::Bot, false, false, "working", "Setting up a Bot"),
    ToolSpec::exact("update_bot", Handler::Bot, false, false, "working", "Updating your Bots"),
    ToolSpec::exact("delete_bot", Handler::Bot, true, false, "waiting_for_you", "Waiting for your OK"),
    ToolSpec::exact("permission_rules", Handler::Permission, true, false, "working", "Updating your permission rules"),
    // Bot-to-bot relay & reactions
    ToolSpec::exact("message_bot", Handler::Relay, false, false, "working", "Messaging another Bot"),
    ToolSpec::exact("react", Handler::Reactions, false, false, "working", "Reacting"),
    // Virtual screen & vault logins
    ToolSpec::prefix("computer_", Handler::Screen, false, "on_its_computer", "On its computer"),
    ToolSpec::exact("fill_login", Handler::Logins, false, false, "on_its_computer", "Signing in"),
    ToolSpec::exact("list_logins", Handler::Logins, false, false, "reading_file", "Checking accounts"),
    ToolSpec::exact("list_contact_info", Handler::Logins, false, false, "reading_file", "Checking accounts"),
    // Background jobs
    ToolSpec::exact("run_in_background", Handler::Jobs, true, false, "running_commands", "Starting a background job"),
    ToolSpec::exact("background_jobs", Handler::Jobs, false, false, "running_commands", "Checking background jobs"),
    ToolSpec::exact("stop_background_job", Handler::Jobs, false, false, "running_commands", "Checking background jobs"),
    // User computers
    ToolSpec::exact("my_computers", Handler::UserComputers, false, false, "reading_file", "Looking at your computers"),
    ToolSpec::prefix("my_computer_", Handler::UserComputers, true, "running_commands", "Working on your computer"),
    // Connected accounts & email
    ToolSpec::exact("list_accounts", Handler::Accounts, false, false, "thinking", "Checking accounts"),
    ToolSpec::exact("email_search", Handler::Accounts, false, false, "reading_file", "Reading email"),
    ToolSpec::exact("email_read", Handler::Accounts, false, false, "reading_file", "Reading email"),
    ToolSpec::exact("email_attachment", Handler::Accounts, false, false, "reading_file", "Reading email"),
    ToolSpec::exact("email_send", Handler::Accounts, true, false, "working", "Writing an email"),
    ToolSpec::exact("email_update", Handler::Accounts, true, false, "working", "Organizing email"),
    ToolSpec::prefix("email_", Handler::Accounts, false, "working", "Organizing email"),
    // Calendar
    ToolSpec::exact("calendar_events", Handler::Calendar, false, false, "reading_file", "Checking the calendar"),
    ToolSpec::exact("calendar_get", Handler::Calendar, false, false, "reading_file", "Checking the calendar"),
    ToolSpec::exact("calendar_list", Handler::Calendar, false, false, "reading_file", "Checking the calendar"),
    ToolSpec::exact("calendar_free_time", Handler::Calendar, false, false, "reading_file", "Looking for free time"),
    ToolSpec::exact("calendar_create", Handler::Calendar, true, false, "working", "Updating the calendar"),
    ToolSpec::exact("calendar_update", Handler::Calendar, true, false, "working", "Updating the calendar"),
    ToolSpec::exact("calendar_delete", Handler::Calendar, true, false, "working", "Updating the calendar"),
    ToolSpec::exact("calendar_respond", Handler::Calendar, true, false, "working", "Updating the calendar"),
    ToolSpec::prefix("calendar_", Handler::Calendar, false, "working", "Updating the calendar"),
    // Google Drive
    ToolSpec::exact("drive_search", Handler::Drive, false, false, "reading_file", "Looking in Google Drive"),
    ToolSpec::exact("drive_list", Handler::Drive, false, false, "reading_file", "Looking in Google Drive"),
    ToolSpec::exact("drive_download", Handler::Drive, false, false, "reading_file", "Looking in Google Drive"),
    ToolSpec::exact("drive_trash", Handler::Drive, true, false, "waiting_for_you", "Waiting for your OK"),
    ToolSpec::exact("drive_share", Handler::Drive, true, false, "waiting_for_you", "Waiting for your OK"),
    ToolSpec::prefix("drive_", Handler::Drive, false, "working", "Organizing Google Drive"),
    // GitHub
    ToolSpec::exact("github_comment", Handler::Github, true, false, "waiting_for_you", "Waiting for your OK"),
    ToolSpec::exact("github_create_issue", Handler::Github, true, false, "waiting_for_you", "Waiting for your OK"),
    ToolSpec::exact("github_push", Handler::Github, true, false, "waiting_for_you", "Waiting for your OK"),
    ToolSpec::exact("github_api", Handler::Github, true, false, "reading_file", "Looking at GitHub"),
    ToolSpec::exact("github_clone", Handler::Github, false, false, "working", "Getting the code from GitHub"),
    ToolSpec::prefix("github_", Handler::Github, false, "reading_file", "Looking at GitHub"),
];

fn spec_for(name: &str) -> Option<&'static ToolSpec> {
    TOOL_SPECS.iter().find(|spec| spec.matches(name))
}

/// Whether this oBot MCP tool may block waiting for user approval or a long remote command.
pub fn waits_for_user(name: &str) -> bool {
    spec_for(name).is_some_and(|s| s.waits_for_user)
}

/// UI activity (kind, label) for an `mcp__obot__<obot_name>` tool.
pub fn activity(obot_name: &str) -> (&'static str, &'static str) {
    spec_for(obot_name).map_or(("working", "Working"), |s| (s.activity_kind, s.activity_label))
}

/// Claude Code PostToolUse matcher for tools that end the turn after showing an interactive card.
pub fn after_ask_matcher() -> String {
    TOOL_SPECS
        .iter()
        .filter(|s| s.after_ask)
        .filter_map(|s| match s.pat {
            Match::Exact(n) => Some(format!("mcp__obot__{n}")),
            Match::Prefix(_) => None,
        })
        .collect::<Vec<_>>()
        .join("|")
}

/// Tool definitions advertised over MCP (besides `approve`, which lives in mcp.rs).
pub fn definitions() -> Value {
    let mut list = json!([
        {
            "name": "ask_user",
            "description": "Ask the user a quick question with tap-to-answer buttons in the chat (like 'Which one?' with 2-5 options). Your turn ends when the card appears (the user's choice arrives as their next message), so say anything else in the question or before calling this.",
            "inputSchema": {"type": "object", "properties": {
                "question": {"type": "string"},
                "options": {"type": "array", "items": {"type": "string"}, "description": "2 to 5 short answers"},
                "allow_custom": {"type": "boolean", "description": "Also let them type their own answer (default true)"}
            }, "required": ["question", "options"]}
        },
        {
            "name": "send_file",
            "description": "Send a file to the user in the chat (images show inline; other files appear as a download). Use this for anything you made for them: documents, images, spreadsheets, screenshots.",
            "inputSchema": {"type": "object", "properties": {
                "path": {"type": "string", "description": "File path, absolute or relative to your working folder"},
                "caption": {"type": "string"}
            }, "required": ["path"]}
        },
        {
            "name": "send_message",
            "description": "Send the user a chat message right now, while you keep working. Call it in the same step as your next tool calls. For what they'd want to hear before you finish: that you understood a new request or a correction, a finding or decision that matters, or what's blocking you or taking long. Not for routine steps, and not for your final answer: that is your reply at the end of the turn.",
            "inputSchema": {"type": "object", "properties": {
                "text": {"type": "string", "description": "A sentence or three, written to the user. Markdown works."}
            }, "required": ["text"]},
            "_meta": {"anthropic/alwaysLoad": true}
        },
        {
            "name": "search_chats",
            "description": "Search your whole chat with the user, including older conversations that were summarized or started fresh, and what your routines posted. Give a few words: messages with all of them are listed, newest first. Search before saying you don't remember something the user told you or something you did.",
            "inputSchema": {"type": "object", "properties": {
                "query": {"type": "string", "description": "A few words, like 'dentist appointment'"}
            }, "required": ["query"]}
        },
        {
            "name": "close_card",
            "description": "Close a question card (ask_user) or secure form (request_form) you posted that is still open, when it no longer applies: the user answered another way, you found the answer yourself, or the task changed. The user sees it closed, with your note.",
            "inputSchema": {"type": "object", "properties": {
                "id": {"type": "string", "description": "The card id you got when you posted it"},
                "note": {"type": "string", "description": "Optional: a few words on why, shown on the card"}
            }, "required": ["id"]}
        },
        {
            "name": "set_status",
            "description": "Show a short status under your name while you work on something long (e.g. 'Comparing 12 flights').",
            "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}
        }
    ]);
    if let Some(a) = list.as_array_mut() {
        a.push(crate::pages::tool_definition());
        a.extend(crate::memory_tidy::tool_definitions());
        a.push(crate::skills::tool_definition());
        a.extend(crate::routines::tool_definitions());
        a.extend(crate::bots::tool_definitions());
        a.extend(crate::review::tool_definitions());
        a.extend(crate::accounts::tool_definitions());
        a.extend(crate::calendar::tool_definitions());
        a.extend(crate::drive::tool_definitions());
        a.extend(crate::github::tool_definitions());
        a.extend(crate::jobs::tool_definitions());
        a.extend(crate::user_computers::tool_definitions());
        a.push(crate::relay::tool_definition());
        a.push(crate::reactions::tool_definition());
    }
    if crate::screen::platform_ok().is_ok() {
        if let Some(a) = list.as_array_mut() {
            a.extend(crate::screen::tool_definitions());
            a.extend(crate::logins::tool_definitions());
            a.extend(crate::secure_form::tool_definitions());
        }
    }
    list
}

/// Post what the Bot sends (a file, a page, a question...) in the chat it's working in.
fn post(state: &Shared, bot_id: &str, role: &str, text: &str, meta: Value) -> Message {
    let mut m = Message {
        id: new_id(),
        bot_id: bot_id.into(),
        role: role.into(),
        text: text.into(),
        html: if role == "widget" { crate::markdown::render(text) } else { String::new() },
        status: "done".into(),
        meta,
        created_at: now_ms(),
    };
    state.route(&mut m);
    let _ = state.db.upsert_message(&m);
    state.emit_message(true, &m);
    m
}

/// What a tool hands back to the model: text, and for screen tools a screenshot.
pub struct ToolResult {
    pub text: String,
    pub is_error: bool,
    pub image: Option<(String, String)>,
}

impl ToolResult {
    fn from_result(res: Result<String, String>) -> Self {
        match res {
            Ok(text) => Self { text, is_error: false, image: None },
            Err(text) => Self { text, is_error: true, image: None },
        }
    }
}

/// A question card or secure form that can still be answered.
pub fn card_open(m: &Message) -> bool {
    match m.role.as_str() {
        "widget" => m.meta["answer"].is_null() && m.status == "done",
        "form" => m.status == "pending",
        _ => false,
    }
}

/// One search hit: when, who, and up to 300 characters around the first word found.
fn chat_hit(m: &Message, word: &str) -> String {
    let when = crate::util::local_time(m.created_at).format("%Y-%m-%d %H:%M");
    let who = if m.role == "user" { "User" } else { "You" };
    let text = m.text.replace('\n', " ");
    let chars: Vec<char> = text.chars().collect();
    let low: Vec<char> = chars.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    let w: Vec<char> = word.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect();
    let at = (!w.is_empty()).then(|| low.windows(w.len()).position(|x| x == w.as_slice())).flatten().unwrap_or(0);
    let start = at.saturating_sub(100);
    let end = (start + 300).min(chars.len());
    let mut snip: String = chars[start..end].iter().collect();
    if start > 0 {
        snip = format!("…{snip}");
    }
    if end < chars.len() {
        snip.push('…');
    }
    format!("[{when}] {who}: {snip}")
}

/// Run one oBot tool via a single lookup in `TOOL_SPECS`.
pub async fn call(state: &Shared, bot_id: &str, name: &str, args: &Value) -> ToolResult {
    let Some(spec) = spec_for(name) else {
        return ToolResult { text: format!("Unknown oBot tool {name}"), is_error: true, image: None };
    };
    let bot = match state.db.get_bot(bot_id) {
        Ok(Some(b)) => b,
        Ok(None) => return ToolResult { text: "this bot no longer exists".into(), is_error: true, image: None },
        Err(e) => return ToolResult { text: e.to_string(), is_error: true, image: None },
    };
    match spec.handler {
        Handler::Screen => match crate::screen::computer_tool(state, bot_id, name, args).await {
            Ok(o) => ToolResult { text: o.text, is_error: false, image: o.image },
            Err(e) => ToolResult { text: e, is_error: true, image: None },
        },
        Handler::Logins => ToolResult::from_result(crate::logins::tool(state, bot_id, name, args).await),
        Handler::SecureForm => ToolResult::from_result(crate::secure_form::tool(state, bot_id, args).await),
        Handler::Accounts => ToolResult::from_result(crate::accounts::tool(state, &bot, name, args).await),
        Handler::Calendar => ToolResult::from_result(crate::calendar::tool(state, &bot, name, args).await),
        Handler::Drive => ToolResult::from_result(crate::drive::tool(state, &bot, name, args).await),
        Handler::Github => ToolResult::from_result(crate::github::tool(state, &bot, name, args).await),
        Handler::Jobs => ToolResult::from_result(crate::jobs::tool(state, &bot, name, args).await),
        Handler::UserComputers => ToolResult::from_result(crate::user_computers::tool(state, &bot, name, args).await),
        Handler::Relay => ToolResult::from_result(crate::relay::tool(state, &bot, args).await),
        Handler::Reactions => ToolResult::from_result(crate::reactions::tool(state, &bot, args).await),
        Handler::Memory => ToolResult::from_result(crate::memory_tidy::handle_tool(state, &bot, name, args).await),
        Handler::Routine => ToolResult::from_result(crate::routines::handle_tool(state, &bot, name, args).await),
        Handler::Bot => ToolResult::from_result(crate::bots::handle_tool(state, &bot, name, args).await),
        Handler::Permission => ToolResult::from_result(crate::review::permission_rules(state, bot_id, args).await),
        Handler::Local => ToolResult::from_result(run_local(state, &bot, name, args).await),
    }
}

async fn run_local(state: &Shared, bot: &crate::db::Bot, name: &str, args: &Value) -> Result<String, String> {
    let bot_id = bot.id.as_str();
    let workdir = PathBuf::from(&bot.workdir);
    match name {
        "ask_user" => {
            let q = json_str(args, "question");
            let options: Vec<String> = args
                .get("options")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|o| o.as_str().map(|x| truncate_chars(x.trim(), 80))).collect())
                .unwrap_or_default();
            if q.is_empty() || options.is_empty() {
                return Err("ask_user needs a question and at least one option".into());
            }
            let allow_custom = args.get("allow_custom").and_then(Value::as_bool).unwrap_or(true);
            let m = post(
                state,
                bot_id,
                "widget",
                q,
                json!({"question": q, "options": options.iter().take(6).collect::<Vec<_>>(), "allow_custom": allow_custom, "answer": null}),
            );
            Ok(format!(
                "The question is showing in the chat (card id {}). End your turn now; the user's answer will arrive as their \
                 next message. If it stops mattering before they answer, close it with close_card.",
                m.id
            ))
        }

        "send_file" => {
            let p = json_str(args, "path");
            if p.is_empty() {
                return Err("send_file needs a path".into());
            }
            let mut src = crate::util::from_wsl_path(p);
            if src.is_relative() {
                src = workdir.join(src);
            }
            if !src.is_file() {
                return Err(format!("No file at {}", src.display()));
            }
            let root = std::fs::canonicalize(&workdir).map_err(|e| e.to_string())?;
            let real = std::fs::canonicalize(&src).map_err(|e| e.to_string())?;
            let rel = if real.starts_with(&root) {
                real.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/")
            } else {
                let dir = root.join("sent");
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let fname = real.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
                std::fs::copy(&real, dir.join(&fname)).map_err(|e| e.to_string())?;
                format!("sent/{fname}")
            };
            let fname = Path::new(&rel).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            let mime = mime_guess::from_path(&rel).first_or_octet_stream().to_string();
            let size = std::fs::metadata(&real).map(|m| m.len()).unwrap_or(0);
            post(
                state,
                bot_id,
                "attachment",
                json_str(args, "caption"),
                json!({"name": fname, "path": rel, "mime": mime, "size": size,
                       "url": format!("/api/bots/{bot_id}/files/{}", crate::util::url_path(&rel))}),
            );
            Ok(format!("Sent {fname} to the user."))
        }

        "send_message" => {
            if json_str(args, "text").is_empty() {
                return Err("send_message needs text".into());
            }
            Ok("Sent. Keep working. Your reply at the end still has to hold everything the user needs.".into())
        }

        "show_page" => {
            let (id, title) = crate::pages::handle_show_page(state, &workdir, args).await?;
            post(state, bot_id, "visualization", &title, json!({"title": title, "url": format!("/pages/{id}")}));
            Ok("The page is showing in the chat.".into())
        }

        "search_chats" => {
            let words: Vec<&str> = json_str(args, "query").split_whitespace().take(8).collect();
            if words.is_empty() {
                return Err("search_chats needs a few words".into());
            }
            let found = state.db.search_messages(&words, Some(bot_id), 20).map_err(|e| e.to_string())?;
            if found.is_empty() {
                return Ok(format!("No message in your chat has all of: {}. Try fewer or other words.", words.join(" ")));
            }
            Ok(found.iter().map(|m| chat_hit(m, words[0])).collect::<Vec<_>>().join("\n"))
        }

        "close_card" => {
            let id = json_str(args, "id");
            let mut m = state.db.get_message(id).map_err(|e| e.to_string())?.ok_or("No card with that id")?;
            let mine = match m.meta.get("speaker").and_then(Value::as_str) {
                Some(speaker) => speaker == bot_id,
                None => m.bot_id == bot_id,
            };
            if !mine || !(m.role == "widget" || m.role == "form") {
                return Err("No question card or form of yours has that id".into());
            }
            if !card_open(&m) {
                return Ok("That card was already answered or closed.".into());
            }
            m.status = "closed".into();
            let note = truncate_chars(json_str(args, "note"), 200);
            if !note.is_empty() {
                m.meta["close_note"] = json!(note);
            }
            state.db.upsert_message(&m).map_err(|e| e.to_string())?;
            state.emit_message(false, &m);
            Ok("Closed. The user sees it can't be answered any more.".into())
        }

        "save_skill" => crate::skills::handle_save_skill(state, bot, args),

        "request_control" => {
            crate::screen::platform_ok()?;
            let reason = truncate_chars(json_str(args, "reason"), 200);
            let reason = if reason.is_empty() { "I need you to do something on my screen.".to_string() } else { reason };
            state.screens.ensure(state, bot_id).await?;
            post(
                state,
                bot_id,
                "widget",
                &reason,
                json!({"question": reason, "options": ["I'm done"], "allow_custom": true, "answer": null, "screen": true}),
            );
            Ok("A card asking the user to take over your screen is in the chat. End your turn now; when they reply (usually \"I'm done\"), take a screenshot and continue.".into())
        }

        "set_status" => {
            crate::runner::set_activity(state, bot_id, Some(("status", &truncate_chars(json_str(args, "text"), 60)))).await;
            Ok("Status shown.".into())
        }

        other => Err(format!("Unknown oBot tool {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn run_tool(st: &Shared, bot_id: &str, name: &str, args: &Value) -> Result<String, String> {
        let r = call(st, bot_id, name, args).await;
        if r.is_error { Err(r.text) } else { Ok(r.text) }
    }

    #[test]
    fn tool_registry_exposes_wait_activity_and_after_ask() {
        assert!(waits_for_user("delete_bot"));
        assert!(waits_for_user("email_send"));
        assert!(waits_for_user("my_computer_run"));
        assert!(!waits_for_user("email_search"));
        assert!(!waits_for_user("my_computers"));
        assert_eq!(activity("ask_user"), ("waiting_for_you", "Waiting for you"));
        assert_eq!(activity("computer_click"), ("on_its_computer", "On its computer"));
        assert_eq!(activity("github_push"), ("waiting_for_you", "Waiting for your OK"));
        assert_eq!(activity("github_issues"), ("reading_file", "Looking at GitHub"));
        assert_eq!(after_ask_matcher(), "mcp__obot__ask_user|mcp__obot__request_control|mcp__obot__request_form");
    }

    #[tokio::test]
    async fn search_chats_finds_only_this_bots_messages_with_every_word() {
        let d = std::env::temp_dir().join(format!("ob-search-{}", new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        st.config.write().await.workspace_root = d.join("bots").to_string_lossy().into();
        let a = crate::bots::create(&st, &crate::bots::NewBot { name: "A".into(), ..Default::default() }).await.unwrap();
        let b = crate::bots::create(&st, &crate::bots::NewBot { name: "B".into(), ..Default::default() }).await.unwrap();
        let say = |bot: &str, role: &str, text: &str, at: i64| {
            st.db.upsert_message(&Message { id: new_id(), bot_id: bot.into(), role: role.into(), text: text.into(), html: String::new(), status: "done".into(), meta: json!({}), created_at: at }).unwrap();
        };
        say(&a.id, "user", "Book the Dentist for Friday please", 1_000);
        say(&a.id, "bot", "Booked the dentist cleaning on Friday at 9.", 2_000);
        say(&a.id, "user", "dentist was fine", 3_000);
        say(&b.id, "user", "Dentist on Friday?", 4_000);
        let out = run_tool(&st, &a.id, "search_chats", &json!({"query": "friday DENTIST"})).await.unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2, "{out}");
        assert!(lines[0].contains("You: Booked the dentist") && lines[1].contains("User: Book the Dentist"), "{out}");
        assert!(run_tool(&st, &a.id, "search_chats", &json!({"query": "zebra"})).await.unwrap().starts_with("No message"));
        let long = format!("{} the ÉCOLE address is 5 Main St {}", "ä".repeat(400), "x".repeat(400));
        let hit = chat_hit(&Message { id: "m".into(), bot_id: a.id.clone(), role: "user".into(), text: long, html: String::new(), status: "done".into(), meta: json!({}), created_at: 0 }, "école");
        assert!(hit.contains("ÉCOLE address") && hit.contains('…'), "{hit}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn a_bot_closes_only_its_own_open_cards() {
        let d = std::env::temp_dir().join(format!("ob-card-{}", new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        st.config.write().await.workspace_root = d.join("bots").to_string_lossy().into();
        let a = crate::bots::create(&st, &crate::bots::NewBot { name: "A".into(), ..Default::default() }).await.unwrap();
        let b = crate::bots::create(&st, &crate::bots::NewBot { name: "B".into(), ..Default::default() }).await.unwrap();
        let out = run_tool(&st, &a.id, "ask_user", &json!({"question": "Which day?", "options": ["Mon", "Tue"]})).await.unwrap();
        let id = out.split("card id ").nth(1).unwrap().split(')').next().unwrap().to_string();
        assert!(run_tool(&st, &b.id, "close_card", &json!({"id": id})).await.is_err(), "not B's card");
        run_tool(&st, &a.id, "close_card", &json!({"id": id, "note": "Found it in your calendar"})).await.unwrap();
        let m = st.db.get_message(&id).unwrap().unwrap();
        assert_eq!((m.status.as_str(), m.meta["close_note"].as_str()), ("closed", Some("Found it in your calendar")));
        assert!(!card_open(&m));
        assert!(run_tool(&st, &a.id, "close_card", &json!({"id": id})).await.unwrap().contains("already"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
