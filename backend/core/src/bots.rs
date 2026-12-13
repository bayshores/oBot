//! Creating, changing, inspecting, and deleting Bots. Shared by the API (the app's buttons) and
//! by bots' own MCP tools (`list_bots`, `get_bot`, `create_bot`, `update_bot`, `delete_bot`), so
//! both follow the same rules.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::config::Config;
use crate::db::{Bot, Db, Memory};
use crate::routines::routine_json;
use crate::state::Shared;
use crate::util::{json_str, new_id, now_ms, truncate_chars};

/// Every look a Bot can have (the ids in frontend/ui/avatar.js). Solids first.
pub const SKINS: [&str; 24] = [
    "violet", "coral", "amber", "lime", "mint", "sky", "cobalt", "rose", "slate", "ink", "sand", "snow", // solids
    "zebra", "tiger", "cow", "dots", "checker", "sunset", "ocean", "aurora", "holo", "galaxy", "marble", "camo", // patterns
];

/// Longest instructions a Bot can have (about 4,000 words).
pub const MAX_INSTRUCTIONS: usize = 20_000;

/// What a new Bot starts with.
#[derive(Default)]
pub struct NewBot {
    pub name: String,
    pub color: String,
    pub shape: String,
    pub instructions: String,
    pub model: String,
    pub label: String,
}

fn folder_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' || c == '_' { c } else { '-' })
        .collect();
    let s = s.trim().trim_matches('-').to_string();
    if s.is_empty() { "Bot".into() } else { s }
}

/// A free solid color (the first one no other Bot uses), so new Bots are easy to tell apart.
pub fn free_color(db: &Db) -> String {
    let used: Vec<String> = db.list_bots().map(|v| v.into_iter().map(|b| b.color).collect()).unwrap_or_default();
    SKINS[..8].iter().find(|c| !used.iter().any(|u| u == *c)).unwrap_or(&SKINS[0]).to_string()
}

/// `root/base`, or `root/base 2`, `root/base 3`… when another Bot already works in it (`used`).
pub fn free_dir(root: &Path, base: &str, used: &[String]) -> PathBuf {
    let mut dir = root.join(base);
    let mut n = 2;
    while used.contains(&dir.to_string_lossy().into_owned()) {
        dir = root.join(format!("{base} {n}"));
        n += 1;
    }
    dir
}

/// Build a Bot and its working folder (not saved yet).
pub fn build(db: &Db, cfg: &Config, b: &NewBot) -> anyhow::Result<Bot> {
    let used: Vec<String> = db.list_bots()?.into_iter().map(|b| b.workdir).collect();
    let dir = free_dir(Path::new(&cfg.workspace_root), &folder_name(&b.name), &used);
    std::fs::create_dir_all(&dir)?;
    let now = now_ms();
    Ok(Bot {
        id: new_id(),
        name: b.name.trim().to_string(),
        color: b.color.clone(),
        shape: b.shape.clone(),
        instructions: b.instructions.clone(),
        model: b.model.clone(),
        hidden: false,
        created_at: now,
        updated_at: now,
        last_preview: String::new(),
        unread: 0,
        running: false,
        activity: Value::Null,
        workdir: dir.to_string_lossy().into_owned(),
        session_id: String::new(),
        label: truncate_chars(b.label.trim(), 60),
        pinned: false,
        notifications: true,
        main: false,
        conversation_id: String::new(),
        kind: String::new(),
        members: vec![],
    })
}

/// Save a new Bot and show it in the app. Call `say_hello` after giving it anything it should
/// know on its first turn (memories, routines).
pub async fn create(st: &Shared, b: &NewBot) -> anyhow::Result<Bot> {
    let cfg = st.config.read().await.clone();
    let bot = build(&st.db, &cfg, b)?;
    st.db.upsert_bot(&bot)?;
    let view = st.bot_view(bot.clone()).await;
    st.emit("bot.created", json!({ "bot": view }));
    Ok(bot)
}

/// A new Bot says hello first. `briefing` is extra context for that first
/// message, e.g. why another Bot set it up.
pub async fn say_hello(st: &Shared, bot: &Bot, briefing: &str) {
    let mut intro = if bot.instructions.trim().is_empty() {
        "[oBot] You were just created and this is the start of your chat with the user. Say hi in one or two short, \
         friendly messages: introduce yourself by name, say what you can do on this computer, and ask what they'd \
         like help with or what you should focus on. Don't use any tools."
            .to_string()
    } else {
        "[oBot] You were just created and this is the start of your chat with the user. Say hi in one or two short, \
         friendly messages: introduce yourself by name and your role (from your standing instructions) and ask how \
         you can help. Don't use any tools."
            .to_string()
    };
    if !briefing.trim().is_empty() {
        intro.push_str(&format!(
            "\nAnother of the user's Bots set you up and left this note for you (use it, don't repeat it word for word): {}",
            truncate_chars(briefing.trim(), 2000)
        ));
    }
    crate::runner::enqueue(st, &bot.id, intro).await;
}

/// Delete a Bot with its chat, its own memories and its routines. The Main Bot can't be deleted.
pub async fn delete(st: &Shared, id: &str) -> Result<(), String> {
    if st.db.kv_get("main_bot").as_deref() == Some(id) {
        return Err("Your Main Bot can't be deleted. Make another Bot your Main Bot first.".into());
    }
    crate::runner::stop_and_wait(st, id).await;
    crate::jobs::stop_for_bot(st, id);
    st.screens.stop(st, id).await;
    st.queues.lock().await.remove(id);
    st.db.delete_bot(id).map_err(|e| e.to_string())?;
    st.db.delete_routines_of_bot(id).map_err(|e| e.to_string())?;
    crate::group::forget_bot(st, id).await;
    // Take the Bot off any Vault secret or connected account that was limited to certain Bots.
    let updated_settings = st
        .update_config(|cfg| {
            let mut changed = false;
            for s in cfg.vault.iter_mut() {
                if let Some(ids) = s.bots.as_mut() {
                    let before = ids.len();
                    ids.retain(|b| b != id);
                    changed |= ids.len() != before;
                }
            }
            for a in cfg.accounts.iter_mut() {
                if let Some(ids) = a.bots.as_mut() {
                    let before = ids.len();
                    ids.retain(|b| b != id);
                    changed |= ids.len() != before;
                }
            }
            Ok(changed.then(|| cfg.settings_json()))
        })
        .await
        .ok()
        .flatten();
    if let Some(settings) = updated_settings {
        st.emit("settings.updated", json!({ "settings": settings }));
    }
    st.emit("bot.deleted", json!({ "bot_id": id }));
    st.emit("routines.updated", json!({ "bot_id": id }));
    st.emit("memories.updated", json!({ "bot_id": id }));
    Ok(())
}

// ---------------------------------------------------------------- MCP bot tools

/// Find one of the user's Bots by id or name (names match without caring about case).
pub(crate) fn find_bot(state: &Shared, key: &str) -> Result<Bot, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("Say which Bot (its name or id)".into());
    }
    let bots = state.db.list_bots().map_err(|e| e.to_string())?;
    if let Some(b) = bots.iter().find(|b| b.id == key) {
        return Ok(b.clone());
    }
    let named: Vec<&Bot> = bots.iter().filter(|b| b.name.eq_ignore_ascii_case(key)).collect();
    match named.len() {
        1 => Ok(named[0].clone()),
        0 => Err(format!("No Bot called \"{key}\". Use list_bots to see their names.")),
        _ => Err(format!("Several Bots are called \"{key}\"; use the id from list_bots instead.")),
    }
}

/// The Bot a memory/routine/skill tool acts on: another Bot when "bot" is given, otherwise the caller.
pub(crate) fn target_bot(state: &Shared, me: &Bot, args: &Value) -> Result<Bot, String> {
    let key = json_str(args, "bot");
    if key.is_empty() { Ok(me.clone()) } else { find_bot(state, key) }
}

fn check_look(look: &str) -> Result<(), String> {
    if look.is_empty() || SKINS.contains(&look) {
        Ok(())
    } else {
        Err(format!("Unknown look \"{look}\". Use one of: {}", SKINS.join(", ")))
    }
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Dispatch bot management MCP tools: `list_bots`, `get_bot`, `create_bot`, `update_bot`, `delete_bot`.
/// MCP tool schemas owned by the bots module.
pub fn tool_definitions() -> Vec<Value> {
    let skins = json!(SKINS);
    let sched = crate::routines::schedule_schema();
    vec![
        json!({
            "name": "list_bots",
            "description": "List all of the user's Bots: name, id, tagline, a preview of their instructions, and how many routines and private memories each has.",
            "inputSchema": {"type": "object", "properties": {}}
        }),
        json!({
            "name": "get_bot",
            "description": "Everything about one Bot: its full instructions, look, private memories and routines.",
            "inputSchema": {"type": "object", "properties": {
                "bot": {"type": "string", "description": "The Bot's name or id"}
            }, "required": ["bot"]}
        }),
        json!({
            "name": "create_bot",
            "description": "Create a new Bot for the user (it appears in their sidebar and says hello in its own chat). Only do this when the user asks for it or agrees to your plan. Give it clear standing instructions, and hand it the private facts and routines that belong to it so it is ready from its first message. Facts about the user that every Bot should know don't need copying: those are shared already.",
            "inputSchema": {"type": "object", "properties": {
                "name": {"type": "string", "description": "Short name, e.g. 'School Bot' (max 40 characters)"},
                "instructions": {"type": "string", "description": "Its standing instructions: its job, what to focus on, how to behave"},
                "label": {"type": "string", "description": "Optional tagline shown under its name (max 60 characters)"},
                "look": {"type": "string", "enum": skins.clone(), "description": "Optional color or pattern; a free color is picked if left out"},
                "memories": {"type": "array", "items": {"type": "string"}, "description": "Optional facts only this Bot should know (max 50)"},
                "routines": {"type": "array", "description": "Optional routines for it (max 10)", "items": {"type": "object", "properties": {
                    "name": {"type": "string"}, "prompt": {"type": "string"}, "schedule": sched
                }, "required": ["name", "prompt", "schedule"]}},
                "briefing": {"type": "string", "description": "Optional note for its first message: why it was set up and what the user wants from it"}
            }, "required": ["name", "instructions"]}
        }),
        json!({
            "name": "update_bot",
            "description": "Change one of the user's Bots (or yourself): its name, tagline, look or standing instructions. Use add_instructions to append to its instructions instead of replacing them. Only when the user asks for it or agrees.",
            "inputSchema": {"type": "object", "properties": {
                "bot": {"type": "string", "description": "The Bot's name or id"},
                "name": {"type": "string"},
                "label": {"type": "string"},
                "look": {"type": "string", "enum": skins},
                "instructions": {"type": "string", "description": "Replaces its instructions"},
                "add_instructions": {"type": "string", "description": "Appended to its instructions"}
            }, "required": ["bot"]}
        }),
        json!({
            "name": "delete_bot",
            "description": "Retire one of the user's Bots: its chat, its private memories and its routines are deleted. The user always gets an Allow / Deny card first, and this waits for their answer. Move anything worth keeping (routines, facts) to another Bot before deleting. The Main Bot and you yourself can't be deleted.",
            "inputSchema": {"type": "object", "properties": {
                "bot": {"type": "string", "description": "The Bot's name or id"},
                "reason": {"type": "string", "description": "One short sentence the user sees on the card"}
            }, "required": ["bot"]}
        }),
    ]
}

pub(crate) async fn handle_tool(state: &Shared, bot: &Bot, name: &str, args: &Value) -> Result<String, String> {
    let bot_id = bot.id.as_str();
    match name {
        "list_bots" => {
            let main = state.db.kv_get("main_bot").unwrap_or_default();
            let bots = state.db.list_bots().map_err(|e| e.to_string())?;
            let mut out = vec![];
            for b in bots {
                let routines = state.db.routines_for(Some(&b.id)).map(|v| v.len()).unwrap_or(0);
                let private = state.db.memories_for(&b.id).map(|v| v.iter().filter(|m| m.bot_id.is_some()).count()).unwrap_or(0);
                let mut tags = vec![];
                if b.id == main { tags.push("Main Bot"); }
                if b.id == bot_id { tags.push("you"); }
                if b.hidden { tags.push("hidden"); }
                let instr = b.instructions.trim().replace('\n', " ");
                out.push(format!(
                    "- {name} (id {id}){tags}{label} · {routines} · {private}\n  Instructions: {instr}",
                    name = b.name,
                    id = b.id,
                    tags = if tags.is_empty() { String::new() } else { format!(" [{}]", tags.join(", ")) },
                    label = if b.label.is_empty() { String::new() } else { format!(" — {}", b.label) },
                    instr = if instr.is_empty() { "(none)".to_string() } else { truncate_chars(&instr, 240) },
                    routines = count(routines, "routine", "routines"),
                    private = count(private, "private memory", "private memories"),
                ));
            }
            Ok(format!("{} Bots:\n{}", out.len(), out.join("\n")))
        }
        "get_bot" => {
            let b = find_bot(state, json_str(args, "bot"))?;
            let main = state.db.kv_get("main_bot").unwrap_or_default();
            let mems: Vec<Value> = state
                .db
                .memories_for(&b.id)
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter(|m| m.bot_id.is_some())
                .map(|m| json!({"id": m.id, "text": m.text}))
                .collect();
            let rs: Vec<Value> = state.db.routines_for(Some(&b.id)).map_err(|e| e.to_string())?.iter().map(routine_json).collect();
            Ok(json!({
                "id": b.id, "name": b.name, "label": b.label, "look": b.color,
                "main_bot": b.id == main, "is_you": b.id == bot_id,
                "instructions": b.instructions,
                "private_memories": mems,
                "routines": rs,
                "note": "Facts about the user are shared by every Bot and aren't listed here; use recall to see them."
            })
            .to_string())
        }
        "create_bot" => {
            let name = json_str(args, "name");
            if name.is_empty() || name.chars().count() > 40 {
                return Err("Give the Bot a name of 1 to 40 characters".into());
            }
            let instructions = json_str(args, "instructions");
            if instructions.is_empty() {
                return Err("Give the Bot standing instructions (its job and how to behave)".into());
            }
            if instructions.chars().count() > MAX_INSTRUCTIONS {
                return Err(format!("Instructions are too long (max {MAX_INSTRUCTIONS} characters)"));
            }
            let look = json_str(args, "look");
            check_look(look)?;
            let bots = state.db.list_bots().map_err(|e| e.to_string())?;
            if let Some(same) = bots.iter().find(|b| b.name.eq_ignore_ascii_case(name)) {
                return Err(format!("There's already a Bot called {} (id {}). Use update_bot to change it, or pick another name.", same.name, same.id));
            }
            if bots.len() >= 50 {
                return Err("The user already has 50 Bots; retire some first.".into());
            }
            let facts: Vec<String> = args
                .get("memories")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(|f| f.trim().to_string()).filter(|f| !f.is_empty()).collect())
                .unwrap_or_default();
            if facts.len() > 50 {
                return Err("At most 50 memories at once".into());
            }
            for (i, f) in facts.iter().enumerate() {
                crate::memory_tidy::fact_fits(f).map_err(|e| format!("Memory {}: {e}", i + 1))?;
            }
            let routine_specs = args.get("routines").and_then(Value::as_array).cloned().unwrap_or_default();
            if routine_specs.len() > 10 {
                return Err("At most 10 routines at once".into());
            }
            let mut planned = vec![];
            for (i, r) in routine_specs.iter().enumerate() {
                let p = crate::routines::new_routine("", json_str(r, "name"), json_str(r, "prompt"), r.get("schedule").unwrap_or(&Value::Null))
                    .map_err(|e| format!("Routine {} (“{}”): {e}", i + 1, json_str(r, "name")))?;
                planned.push(p);
            }

            let nb = NewBot {
                name: name.into(),
                color: if look.is_empty() { free_color(&state.db) } else { look.into() },
                shape: "ball".into(),
                instructions: instructions.into(),
                model: String::new(),
                label: json_str(args, "label").into(),
            };
            let new = create(state, &nb).await.map_err(|e| e.to_string())?;
            for f in &facts {
                state
                    .db
                    .add_memory(&Memory { id: new_id()[..8].to_string(), bot_id: Some(new.id.clone()), text: f.clone(), created_at: now_ms(), tier: crate::db::PROFILE.into() })
                    .map_err(|e| e.to_string())?;
            }
            for mut r in planned {
                r.bot_id = new.id.clone();
                state.db.upsert_routine(&r).map_err(|e| e.to_string())?;
            }
            crate::runner::add_event(state, &new.id, &format!("Set up by {}", bot.name), json!({"kind": "bot-created-by", "bot_id": bot_id}));
            crate::runner::add_event(state, bot_id, &format!("Set up the Bot “{}”", new.name), json!({"kind": "bot-created", "bot_id": new.id}));
            state.emit("memories.updated", json!({"bot_id": new.id}));
            state.emit("routines.updated", json!({"bot_id": new.id}));
            say_hello(state, &new, json_str(args, "briefing")).await;
            Ok(format!(
                "Created {} (id {}) with {} and {}. It's in the user's sidebar and is saying hello in its own chat.",
                new.name,
                new.id,
                count(facts.len(), "private memory", "private memories"),
                count(routine_specs.len(), "routine", "routines")
            ))
        }
        "update_bot" => {
            let mut b = find_bot(state, json_str(args, "bot"))?;
            let mut changed = vec![];
            if let Some(n) = args.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()) {
                if n.chars().count() > 40 {
                    return Err("Names are at most 40 characters".into());
                }
                if let Ok(other) = find_bot(state, n) {
                    if other.id != b.id {
                        return Err(format!("There's already a Bot called {}", other.name));
                    }
                }
                b.name = n.into();
                changed.push("name");
            }
            if let Some(l) = args.get("label").and_then(Value::as_str) {
                b.label = truncate_chars(l.trim(), 60);
                changed.push("tagline");
            }
            if let Some(l) = args.get("look").and_then(Value::as_str).map(str::trim).filter(|l| !l.is_empty()) {
                check_look(l)?;
                b.color = l.into();
                b.shape = "ball".into();
                changed.push("look");
            }
            if let Some(i) = args.get("instructions").and_then(Value::as_str) {
                b.instructions = i.trim().into();
                changed.push("instructions");
            }
            if let Some(a) = args.get("add_instructions").and_then(Value::as_str).map(str::trim).filter(|a| !a.is_empty()) {
                b.instructions = if b.instructions.trim().is_empty() { a.into() } else { format!("{}\n\n{a}", b.instructions.trim_end()) };
                if !changed.contains(&"instructions") {
                    changed.push("instructions");
                }
            }
            if changed.is_empty() {
                return Err("Nothing to change: give name, label, look, instructions or add_instructions".into());
            }
            if b.instructions.chars().count() > MAX_INSTRUCTIONS {
                return Err(format!("Instructions would be too long (max {MAX_INSTRUCTIONS} characters)"));
            }
            b.updated_at = now_ms();
            state.db.upsert_bot(&b).map_err(|e| e.to_string())?;
            state.emit_bot(&b.id).await;
            let list = changed.join(", ");
            if b.id == bot_id {
                crate::runner::add_event(state, bot_id, &format!("Updated its own {list}"), json!({"kind": "bot-updated", "bot_id": b.id}));
            } else {
                crate::runner::add_event(state, bot_id, &format!("Updated {}: {list}", b.name), json!({"kind": "bot-updated", "bot_id": b.id}));
                crate::runner::add_event(state, &b.id, &format!("{} updated your {list}", bot.name), json!({"kind": "bot-updated-by", "bot_id": bot_id}));
            }
            Ok(format!("Updated {} ({list}). It applies from {} next message.", b.name, if b.id == bot_id { "your" } else { "its" }))
        }
        "delete_bot" => {
            let b = find_bot(state, json_str(args, "bot"))?;
            if b.id == bot_id {
                return Err("You can't delete yourself. The user can do it from the app.".into());
            }
            if state.db.kv_get("main_bot").as_deref() == Some(b.id.as_str()) {
                return Err(format!("{} is the user's Main Bot and can't be deleted.", b.name));
            }
            let rcount = state.db.routines_for(Some(&b.id)).map(|v| v.len()).unwrap_or(0);
            let reason = truncate_chars(json_str(args, "reason").trim_end_matches(['.', '!', ' ']), 200);
            let summary = format!(
                "Delete the Bot “{}”{}. {} deleted too.",
                b.name,
                if reason.is_empty() { String::new() } else { format!(" ({reason})") },
                if rcount > 0 { format!("Its chat, its own memories and its {} are", count(rcount, "routine", "routines")) } else { "Its chat and its own memories are".to_string() }
            );
            let ok = crate::review::ask_approval(state, bot_id, "mcp__obot__delete_bot", &summary, &json!({"bot": b.name, "bot_id": b.id, "reason": reason}), "", "", None)
                .await
                .map_err(|e| e.to_string())?;
            if !ok {
                return Err(format!("The user chose to keep {}. Don't ask again unless they bring it up.", b.name));
            }
            delete(state, &b.id).await?;
            crate::runner::add_event(state, bot_id, &format!("Deleted the Bot “{}”", b.name), json!({"kind": "bot-deleted"}));
            Ok(format!("Deleted {}.", b.name))
        }
        other => Err(format!("Unknown bot tool {other}")),
    }
}
