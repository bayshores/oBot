//! Runner usage accounting, bot activity/status helpers, model selection, and failure classification.

use serde_json::{json, Value};

use crate::config::Config;
use crate::db::{Bot, Message, Routine};
use crate::markdown;
use crate::state::{AppState, Shared};
use crate::util::{new_id, now_ms};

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

pub fn record_usage(state: &AppState, bot_id: &str, v: &Value, kind: &str, model: &str, resumable: bool) -> f64 {
    let Some(sid) = v.get("session_id").and_then(Value::as_str) else { return 0.0 };
    let (key, old_key) = (format!("usage:{sid}"), format!("cost:{sid}"));
    let prev: Value = if resumable {
        state.db.kv_get(&key).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let old_cost = if prev.is_null() && resumable {
        state.db.kv_get(&old_key).and_then(|s| s.parse::<f64>().ok())
    } else {
        None
    };
    let rows = new_usage(v, &prev, old_cost, kind, model);
    if resumable {
        let keep = json!({
            "modelUsage": v.get("modelUsage").cloned().unwrap_or(Value::Null),
            "total_cost_usd": v.get("total_cost_usd").cloned().unwrap_or(Value::Null),
        });
        state.db.kv_set(&key, &keep.to_string());
    }
    let at = now_ms();
    for r in &rows {
        let _ = state.db.add_usage(bot_id, r, at);
    }
    let usage = usage_json(state);
    state.emit("usage.updated", json!({ "usage": usage }));
    rows.iter().map(|r| r.cost_usd).sum()
}

pub fn new_usage(v: &Value, prev: &Value, old_cost: Option<f64>, kind: &str, model: &str) -> Vec<crate::db::Usage> {
    let num = |x: &Value, k: &str| x.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let by_model = v.get("modelUsage").and_then(Value::as_object).filter(|m| !m.is_empty());
    let Some(by_model) = by_model.filter(|_| old_cost.is_none()) else {
        let total = num(v, "total_cost_usd");
        let before = old_cost.unwrap_or_else(|| num(prev, "total_cost_usd"));
        let u = v.get("usage").cloned().unwrap_or(Value::Null);
        let tokens = |k: &str| num(&u, k) as i64;
        let row = crate::db::Usage {
            kind: kind.into(),
            model: by_model.and_then(|m| m.keys().next()).map_or(model, |k| k.as_str()).into(),
            cost_usd: if total >= before { total - before } else { total },
            input: tokens("input_tokens"),
            output: tokens("output_tokens"),
            cache_read: tokens("cache_read_input_tokens"),
            cache_write: tokens("cache_creation_input_tokens"),
            runs: 1,
        };
        return if row.cost_usd > 0.0 || row.input + row.output > 0 { vec![row] } else { vec![] };
    };
    let mut rows = vec![];
    for (name, now) in by_model {
        let was = prev.get("modelUsage").and_then(|m| m.get(name)).cloned().unwrap_or(Value::Null);
        const FIELDS: [&str; 5] = [
            "costUSD",
            "inputTokens",
            "outputTokens",
            "cacheReadInputTokens",
            "cacheCreationInputTokens",
        ];
        let restarted = FIELDS.iter().any(|f| num(now, f) < num(&was, f));
        let d = |f: &str| if restarted { num(now, f) } else { num(now, f) - num(&was, f) };
        let row = crate::db::Usage {
            kind: kind.into(),
            model: now
                .get("canonicalModel")
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
                .unwrap_or(name)
                .into(),
            cost_usd: d("costUSD"),
            input: d("inputTokens") as i64,
            output: d("outputTokens") as i64,
            cache_read: d("cacheReadInputTokens") as i64,
            cache_write: d("cacheCreationInputTokens") as i64,
            runs: 1,
        };
        if row.cost_usd > 0.0 || row.input + row.output + row.cache_read + row.cache_write > 0 {
            rows.push(row);
        }
    }
    rows
}

pub fn add_event(state: &Shared, bot_id: &str, text: &str, meta: Value) -> Message {
    let m = Message {
        id: new_id(),
        bot_id: bot_id.into(),
        role: "event".into(),
        text: text.into(),
        html: String::new(),
        status: "done".into(),
        meta,
        created_at: now_ms(),
    };
    let _ = state.db.upsert_message(&m);
    state.emit_message(true, &m);
    m
}

pub async fn set_activity(state: &Shared, bot_id: &str, a: Option<(&str, &str)>) {
    let changed = {
        let mut map = state.activity.lock().unwrap_or_else(|e| e.into_inner());
        match a {
            Some((kind, label)) => {
                let v = json!({ "kind": kind, "label": crate::vault::redact(label) });
                if map.get(bot_id) == Some(&v) {
                    false
                } else {
                    map.insert(bot_id.to_string(), v);
                    true
                }
            }
            None => map.remove(bot_id).is_some(),
        }
    };
    if changed {
        state.emit_bot(bot_id).await;
    }
}

pub async fn restore_activity(state: &Shared, bot_id: &str, before: Option<Value>, shown: &str) {
    let Some(before) = before else { return };
    let changed = {
        let mut map = state.activity.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(bot_id) {
            Some(now) if now["label"] == shown && *now != before => {
                map.insert(bot_id.to_string(), before);
                true
            }
            _ => false,
        }
    };
    if changed {
        state.emit_bot(bot_id).await;
    }
}

/// Map a Claude Code tool name to the activity text shown under the bot's name.
pub fn activity_for(name: &str) -> (&'static str, String) {
    if let Some(tool) = name.strip_prefix("mcp__obot__") {
        let (k, l) = crate::tools::activity(tool);
        return (k, l.into());
    }
    match name {
        "WebSearch" => ("searching_web", "Searching the web".into()),
        "WebFetch" => ("reading_web", "Reading the web".into()),
        "Read" | "Glob" | "Grep" | "NotebookRead" | "LS" | "Skill" => ("reading_file", "Reading files".into()),
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => ("writing_file", "Drafting the file".into()),
        "Bash" | "PowerShell" | "BashOutput" | "KillShell" => ("running_commands", "Running commands".into()),
        "Task" | "Agent" => ("working", "Working with a helper".into()),
        "TodoWrite" => ("thinking", "Planning".into()),
        n if n.starts_with("mcp__playwright") || n.contains("browser") => ("browsing", "Browsing the web".into()),
        n if n.starts_with("mcp__computer") => ("on_its_computer", "On its computer".into()),
        n if n.starts_with("mcp__") => {
            let server = n.split("__").nth(1).unwrap_or("a service").replace(['_', '-'], " ");
            ("connecting", format!("Connecting to {server}"))
        }
        _ => ("working", "Working".into()),
    }
}

pub fn add_simple(state: &Shared, bot_id: &str, role: &str, text: &str) -> Message {
    let m = Message {
        id: new_id(),
        bot_id: bot_id.into(),
        role: role.into(),
        text: text.into(),
        html: String::new(),
        status: "done".into(),
        meta: json!({}),
        created_at: now_ms(),
    };
    let _ = state.db.upsert_message(&m);
    state.emit_message(true, &m);
    m
}

pub(crate) async fn show_reply(state: &Shared, bot_id: &str, mut m: Message) -> Message {
    m.text = crate::media::save_pictures(state, bot_id, m.text.trim()).await;
    m.html = markdown::render(&m.text);
    let _ = state.db.upsert_message(&m);
    state.emit_message(true, &m);
    m
}

pub fn model_label(model: &str) -> String {
    let m = model.trim().strip_prefix("claude-").unwrap_or(model.trim());
    let mut parts = m.split('-');
    let name = parts.next().unwrap_or("");
    let mut c = name.chars();
    let name = c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default();
    let version: Vec<&str> = parts.take_while(|p| p.chars().all(|c| c.is_ascii_digit()) && p.len() <= 2).collect();
    if version.is_empty() { name } else { format!("{name} {}", version.join(".")) }
}

pub fn chat_model(bot: &Bot, cfg: &Config) -> String {
    [&bot.model, &cfg.default_model]
        .into_iter()
        .find(|m| !m.trim().is_empty())
        .map(|m| m.trim().to_string())
        .unwrap_or_else(|| crate::config::DEFAULT_MODEL.to_string())
}

pub fn routine_model(r: &Routine, bot: &Bot, cfg: &Config) -> Option<String> {
    let chat = chat_model(bot, cfg);
    [&r.model, &cfg.routine_model]
        .into_iter()
        .map(|m| m.trim())
        .find(|m| !m.is_empty())
        .filter(|m| *m != chat)
        .map(str::to_string)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Code {
    UsageLimit,
    RateLimit,
    Overloaded,
    TooLong,
    Auth,
    Setup,
    Crashed,
    Other,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::UsageLimit => "usage_limit",
            Code::RateLimit => "rate_limit",
            Code::Overloaded => "overloaded",
            Code::TooLong => "too_long",
            Code::Auth => "auth",
            Code::Setup => "setup",
            Code::Crashed => "crashed",
            Code::Other => "other",
        }
    }

    pub(crate) fn retryable(self) -> bool {
        matches!(self, Code::RateLimit | Code::Overloaded | Code::Crashed)
    }

    pub(crate) fn redo_helps(self) -> bool {
        matches!(self, Code::Overloaded | Code::Crashed | Code::TooLong | Code::Other)
    }

    pub(crate) fn short(self) -> &'static str {
        match self {
            Code::RateLimit => "Too many requests.",
            Code::Overloaded => "Claude is busy.",
            Code::Crashed => "Claude Code stopped.",
            _ => "Something went wrong.",
        }
    }

    pub(crate) fn actions(self) -> &'static [&'static str] {
        match self {
            Code::UsageLimit | Code::Auth | Code::Setup => &["retry"],
            Code::TooLong => &["new_conversation", "edit"],
            _ => &["retry", "edit", "new_conversation"],
        }
    }
}

pub struct Failure {
    pub code: Code,
    pub text: String,
}

impl Failure {
    pub fn from_text(text: &str, setup: bool) -> Failure {
        let l = text.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| l.contains(w));
        let status: Option<u16> = l
            .split("api error:")
            .nth(1)
            .and_then(|r| r.trim_start().get(..3))
            .and_then(|n| n.parse().ok());
        let code = if setup && !has(&["api error", "overloaded"]) {
            Code::Setup
        } else if has(&["hit your", "usage limit", "out of extra usage", "limit reached", "usage_limit"]) {
            Code::UsageLimit
        } else if has(&["prompt is too long", "context length", "context window", "too many tokens", "request too large"]) {
            Code::TooLong
        } else if has(&["/login", "not logged in", "invalid api key", "authentication", "oauth token", "please run /login"])
            || matches!(status, Some(401 | 403))
        {
            Code::Auth
        } else if status == Some(429) || has(&["rate limit", "rate_limit", "too many requests"]) {
            Code::RateLimit
        } else if status.is_some_and(|s| s >= 500) {
            Code::Overloaded
        } else if status.is_some_and(|s| (400..500).contains(&s)) {
            Code::Other
        } else if has(&["429"]) {
            Code::RateLimit
        } else if has(&[
            "overloaded",
            "internal server error",
            "api error",
            "connection error",
            "econnreset",
            "etimedout",
            "fetch failed",
            "socket hang up",
            "network",
            "timed out",
            "timeout",
        ]) {
            Code::Overloaded
        } else if has(&["stopped unexpectedly"]) {
            Code::Crashed
        } else {
            Code::Other
        };
        Failure { code, text: text.trim().to_string() }
    }
}

pub(crate) fn add_error(state: &Shared, bot_id: &str, speaker: Option<&str>, f: &Failure, retries: usize, from_user: bool) {
    let actions: Vec<&str> = f.code.actions().iter().copied().filter(|a| from_user || *a != "edit").collect();
    let mut text = if f.text.is_empty() { "The run ended early.".to_string() } else { f.text.clone() };
    match f.code {
        Code::Auth => text.push_str(
            "\n\nTip: on the bot's computer open a terminal, run `claude` and log in, \
             or add an API key in Settings › Claude Account.",
        ),
        Code::TooLong => text.push_str("\n\nThis conversation got too long. Start a new one: the Bot keeps its memory, files and routines."),
        _ => {}
    }
    if retries > 0 {
        text.push_str(&format!("\n\n(Tried {} times.)", retries + 1));
    }
    let m = Message {
        id: new_id(),
        bot_id: bot_id.into(),
        role: "error".into(),
        text,
        html: String::new(),
        status: "done".into(),
        meta: json!({ "code": f.code.as_str(), "actions": actions, "speaker": speaker }),
        created_at: now_ms(),
    };
    let _ = state.db.upsert_message(&m);
    state.emit_message(true, &m);
}
