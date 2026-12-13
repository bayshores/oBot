//! Memory management and weekly memory tidy-up.
//!
//! Handles the memory MCP tools (`remember`, `recall`, `update_memory`, `forget`) and runs a
//! weekly housekeeping turn so each Bot merges duplicates, fixes outdated facts, keeps its
//! always-loaded "profile" small, and moves lasting facts from the "log" into it.

use std::time::Duration;

use serde_json::{json, Value};

use crate::db::{Bot, Memory};
use crate::state::Shared;
use crate::util::{json_str, new_id, now_ms};

const DAY_MS: i64 = 24 * 3600 * 1000;
const WEEK_MS: i64 = 7 * DAY_MS;
/// A computer that's never on at night still gets a tidy-up after this long.
const OVERDUE_MS: i64 = 9 * DAY_MS;
/// Bots with fewer facts than this don't need tidying.
const MIN_FACTS: usize = 12;
/// kv key: when the shared facts were last imported (a tidy-up is then due soon).
pub const IMPORTED_KEY: &str = "memory_imported_at";

/// How many log entries go into the Bot's prompt (newest first) and into a plain `recall`.
pub const RECENT_LOG: usize = 15;
/// Most characters in one memory.
pub const MAX_FACT: usize = 500;

/// A fact that's too long is refused, not cut: a cut fact loses its end without the Bot knowing.
pub(crate) fn fact_fits(fact: &str) -> Result<(), String> {
    let n = fact.chars().count();
    if n > MAX_FACT {
        return Err(format!(
            "Not saved: this fact is {n} characters and the most is {MAX_FACT}. Keep only the fact, in one or two \
             sentences. Steps for doing a task go in a skill (save_skill)."
        ));
    }
    Ok(())
}

/// A Bot changes or deletes only its own facts and the shared ones, never another Bot's private
/// facts (it could be talked into it by a page it read).
fn mine_or_shared(state: &Shared, bot_id: &str, id: &str) -> Result<(), String> {
    let mems = state.db.memories_for(bot_id).map_err(|e| e.to_string())?;
    if mems.iter().any(|m| m.id == id) {
        Ok(())
    } else {
        Err("No memory of yours with that id. Another Bot's private facts can only be changed by that Bot.".into())
    }
}

/// `recall`: with a query, the best word matches across profile and log; without one, the
/// profile plus the newest log entries. Each line says whose fact it is: "me" (the caller `me`),
/// "user" (shared by every Bot) or the other Bot's name.
pub fn recall_text(mems: &[Memory], query: &str, bots: &[Bot], me: &str) -> String {
    let whose = |m: &Memory| match m.bot_id.as_deref() {
        None => "user",
        Some(id) if id == me => "me",
        Some(id) => bots.iter().find(|b| b.id == id).map_or("another Bot", |b| b.name.as_str()),
    };
    let line = |m: &Memory| format!("[{}] ({}, {}) {}", m.id, m.tier, whose(m), m.text);
    let words: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 2)
        .map(str::to_string)
        .collect();
    if words.is_empty() {
        let profile: Vec<_> = mems.iter().filter(|m| m.tier != crate::db::LOG).collect();
        let logs: Vec<_> = mems.iter().filter(|m| m.tier == crate::db::LOG).collect();
        let mut out = String::from("Profile:\n");
        if profile.is_empty() {
            out.push_str("(empty)\n");
        }
        for m in &profile {
            out.push_str(&line(m));
            out.push('\n');
        }
        out.push_str(&format!("\nNewest log entries ({} of {}; search with query for older ones):\n", logs.len().min(30), logs.len()));
        for m in logs.iter().rev().take(30) {
            out.push_str(&line(m));
            out.push('\n');
        }
        return out;
    }
    let mut scored: Vec<(usize, &Memory)> = mems
        .iter()
        .filter_map(|m| {
            let text: Vec<String> = m.text.to_lowercase().split(|c: char| !c.is_alphanumeric()).map(str::to_string).collect();
            let n = words.iter().filter(|w| text.iter().any(|t| t.starts_with(w.as_str()))).count();
            (n > 0).then_some((n, m))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.created_at.cmp(&a.1.created_at)));
    if scored.is_empty() {
        return format!("Nothing in memory matches \"{query}\". Try other words, or recall with no query to list the newest entries.");
    }
    scored.iter().take(20).map(|(_, m)| line(m)).collect::<Vec<_>>().join("\n")
}

/// Dispatch memory MCP tools: `remember`, `recall`, `update_memory`, `forget`.
/// MCP tool schemas owned by the memory module.
pub fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "remember",
            "description": "Save a lasting fact for future chats: one or two sentences (at most 500 characters). Steps for doing a task go in a skill (save_skill), not here. Tier \"profile\": standing rules (always / never / don't ask me to / how to sign in to a site) and core identity (name, location, role, family). It's in your prompt every message, so keep it small. Tier \"log\": everything else (events, plans, choices, what you did); search it with recall. Facts are yours alone unless about:'user', which shares them with every one of the user's Bots: only for what every Bot needs (who they are, contact details, how they want to be talked to). To hand a fact to another Bot, give its name in \"bot\".",
            "inputSchema": {"type": "object", "properties": {
                "fact": {"type": "string"},
                "tier": {"type": "string", "enum": ["profile", "log"], "description": "profile: a standing rule or core identity. log: anything else"},
                "about": {"type": "string", "enum": ["me", "user"], "description": "'me' (default) = only for you; 'user' = shared with all the user's Bots"},
                "bot": {"type": "string", "description": "Optional: another Bot's name or id to save this for (only that Bot sees it)"}
            }, "required": ["fact", "tier"]}
        }),
        json!({
            "name": "recall",
            "description": "Search your memory. Give \"query\" (a few words) to find matching facts in your profile and log; leave it out to list the profile and the newest log entries. Results have ids, so you can update_memory or forget them. Search before saying you don't know something about the user. Give \"bot\" to look in another Bot's memory. Give all:true with a query to search every Bot's memory at once (what another Bot did or knows); each result names its Bot.",
            "inputSchema": {"type": "object", "properties": {
                "query": {"type": "string"},
                "bot": {"type": "string", "description": "Optional: another Bot's name or id"},
                "all": {"type": "boolean", "description": "With a query: search every Bot's memory"}
            }}
        }),
        json!({
            "name": "update_memory",
            "description": "Fix a remembered fact's text, move it between \"profile\" and \"log\", or hand it to one Bot with \"bot\" (it becomes that Bot's own fact; for a shared fact only that Bot needs).",
            "inputSchema": {"type": "object", "properties": {
                "id": {"type": "string"},
                "fact": {"type": "string", "description": "New text, at most 500 characters (leave out to keep it)"},
                "tier": {"type": "string", "enum": ["profile", "log"]},
                "bot": {"type": "string", "description": "Optional: a Bot's name or id to move the fact to"}
            }, "required": ["id"]}
        }),
        json!({
            "name": "forget",
            "description": "Delete a remembered fact by id.",
            "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}
        }),
    ]
}

pub(crate) async fn handle_tool(state: &Shared, bot: &Bot, name: &str, args: &Value) -> Result<String, String> {
    let bot_id = bot.id.as_str();
    match name {
        "remember" => {
            let fact = json_str(args, "fact");
            if fact.is_empty() {
                return Err("remember needs a fact".into());
            }
            fact_fits(fact)?;
            let target = crate::bots::target_bot(state, bot, args)?;
            let for_other = target.id != bot_id;
            let about_user = !for_other && json_str(args, "about") == "user";
            let tier = if json_str(args, "tier") == crate::db::PROFILE { crate::db::PROFILE } else { crate::db::LOG };
            let m = Memory {
                id: new_id()[..8].to_string(),
                bot_id: if about_user { None } else { Some(target.id.clone()) },
                text: fact.to_string(),
                created_at: now_ms(),
                tier: tier.into(),
            };
            state.db.add_memory(&m).map_err(|e| e.to_string())?;
            state.emit("memories.updated", json!({"bot_id": target.id}));
            if for_other {
                Ok(format!("Saved for {} (id {}, {tier}). They'll know it from their next message.", target.name, m.id))
            } else {
                Ok(format!("Remembered in your {tier} (id {}).", m.id))
            }
        }
        "recall" => {
            let query = json_str(args, "query");
            let bots = state.db.list_bots().map_err(|e| e.to_string())?;
            if args.get("all").and_then(Value::as_bool).unwrap_or(false) {
                if query.is_empty() {
                    return Err("recall with all:true needs a query".into());
                }
                let mut mems = vec![];
                for (i, b) in bots.iter().enumerate() {
                    let of_bot = state.db.memories_for(&b.id).map_err(|e| e.to_string())?;
                    mems.extend(of_bot.into_iter().filter(|m| i == 0 || m.bot_id.is_some()));
                }
                return Ok(recall_text(&mems, query, &bots, bot_id));
            }
            let target = crate::bots::target_bot(state, bot, args)?;
            let mems = state.db.memories_for(&target.id).map_err(|e| e.to_string())?;
            if mems.is_empty() {
                return Ok(if target.id == bot_id {
                    "You don't have any saved memories yet.".into()
                } else {
                    format!("{} has no saved memories yet.", target.name)
                });
            }
            Ok(recall_text(&mems, query, &bots, bot_id))
        }
        "update_memory" => {
            let id = json_str(args, "id");
            let fact = json_str(args, "fact");
            let tier = match json_str(args, "tier") {
                "" => None,
                t if t == crate::db::PROFILE || t == crate::db::LOG => Some(t),
                _ => return Err("tier must be profile or log".into()),
            };
            if !fact.is_empty() {
                fact_fits(fact)?;
            }
            mine_or_shared(state, bot_id, id)?;
            let fact = (!fact.is_empty()).then(|| fact.to_string());
            let to = if json_str(args, "bot").is_empty() { None } else { Some(crate::bots::find_bot(state, json_str(args, "bot"))?) };
            if !state.db.update_memory(id, fact.as_deref(), tier).map_err(|e| e.to_string())? {
                return Err("No memory with that id".into());
            }
            if let Some(to) = &to {
                state.db.move_memory(id, &to.id).map_err(|e| e.to_string())?;
                state.emit("memories.updated", json!({"bot_id": to.id}));
            }
            state.emit("memories.updated", json!({"bot_id": bot_id}));
            Ok(match to {
                Some(to) => format!("Moved to {}: it's that Bot's own fact now.", to.name),
                None => "Updated.".into(),
            })
        }
        "forget" => {
            let id = json_str(args, "id");
            mine_or_shared(state, bot_id, id)?;
            if state.db.delete_memory(id).map_err(|e| e.to_string())? {
                state.emit("memories.updated", json!({"bot_id": bot_id}));
                Ok("Forgotten.".into())
            } else {
                Err("No memory with that id".into())
            }
        }
        other => Err(format!("Unknown memory tool {other}")),
    }
}

fn last_key(bot_id: &str) -> String {
    format!("memory_tidied:{bot_id}")
}

/// Starts the background check (once an hour).
pub fn spawn(state: Shared) {
    schedule_once(&state);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            check(&state).await;
        }
    });
}

async fn check(state: &Shared) {
    let now = now_ms();
    let hour = chrono::Timelike::hour(&crate::util::now_local());
    let imported: i64 = state.db.kv_get(IMPORTED_KEY).and_then(|v| v.parse().ok()).unwrap_or(0);
    let Ok(bots) = state.db.list_bots() else { return };
    let main_id = state.db.kv_get("main_bot").unwrap_or_default();
    let busy: Vec<String> = state.runs.lock().await.keys().cloned().collect();
    for b in bots {
        if busy.contains(&b.id) {
            continue;
        }
        let last: i64 = state.db.kv_get(&last_key(&b.id)).and_then(|v| v.parse().ok()).unwrap_or(0);
        let main = b.id == main_id;
        let import_due = main && imported > last;
        let weekly_due = (now - last >= WEEK_MS && (2..6).contains(&hour)) || now - last >= OVERDUE_MS;
        if !import_due && !weekly_due {
            continue;
        }
        let Ok(mems) = state.db.memories_for(&b.id) else { continue };
        let own = mems.iter().filter(|m| m.bot_id.is_some()).count();
        let count = if main { mems.len() } else { own };
        if count < MIN_FACTS && !import_due {
            state.db.kv_set(&last_key(&b.id), &now.to_string());
            continue;
        }
        if let Err(e) = backup(state, &b.id, &mems) {
            tracing::warn!("memory backup for {} failed, skipping the tidy-up: {e}", b.name);
            continue;
        }
        crate::runner::add_event(state, &b.id, "Tidying up memories", json!({"kind": "memory-tidy"}));
        crate::runner::enqueue(state, &b.id, prompt(main)).await;
        state.db.kv_set(&last_key(&b.id), &now.to_string());
        return;
    }
}

/// Save the memories as `memory-backup.json` in the Bot's folder (the last one before each tidy-up).
fn backup(state: &Shared, bot_id: &str, mems: &[Memory]) -> anyhow::Result<()> {
    let dir = state.data_dir.join("bots").join(bot_id);
    std::fs::create_dir_all(&dir)?;
    let rows: Vec<_> = mems
        .iter()
        .map(|m| json!({"id": m.id, "about": if m.bot_id.is_some() { "me" } else { "user" }, "tier": m.tier, "text": m.text, "created_at": m.created_at}))
        .collect();
    let bytes = serde_json::to_vec_pretty(&json!({"saved_at": now_ms(), "memories": rows}))?;
    crate::util::write_private_atomic(&dir.join("memory-backup.json"), &bytes)?;
    Ok(())
}

/// What the Bot is told (the chat only shows "Tidying up memories").
fn prompt(main: bool) -> String {
    let scope = if main {
        "your own facts (about:'me') and the shared facts about the user (about:'user'), which every Bot sees"
    } else {
        "only your own facts (about:'me'). Leave the shared facts about the user alone; the main Bot tidies those"
    };
    format!(
        "<obot_task kind=\"memory_tidy\">\n\
         This is oBot's weekly memory housekeeping, not a message from the user.\n\
         Scope: {scope}.\n\
         </obot_task>\n\
         <instructions>\n\
         1. Call recall with no query to see your profile and newest log entries; search with recall for more.\n\
         2. Merge duplicates into one fact (update_memory the best one, forget the rest). When you merge rules, \
            keep every condition and exception.\n\
         3. Fix or forget facts that are outdated or contradicted by newer ones. A rule the user gave (always, \
            never, may, may not, ask first) stays until a newer rule replaces it, even if it seems unused.\n\
         4. Steps for doing a task (how to order, which pages to open, a workflow) belong in a skill, not memory: \
            save them with save_skill (add to the skill if one exists). Only after save_skill says it saved, \
            forget those facts. Rules and preferences stay facts.{handoff}\n\
         5. The profile is only for standing instructions and core identity (name, location, role, family, strong \
            preferences, how the user wants you to work, and rules like \"always\", \"never\" or \"sign in to this site this \
            way\"). Move such facts from the log into the profile with \
            update_memory tier:'profile'. Move anything else in the profile to the log.\n\
         6. Rewrite long facts shorter with update_memory. Keep every detail that matters (names, numbers, dates, \
            addresses, ids).\n\
         7. Keep the profile under about 40 short facts. Never lose something the user told you: finish each \
            change (save the new place first, then forget the old one) before starting the next.\n\
         8. Don't message the user about this unless something needs their decision. End with one short line saying \
            what changed, like \"Memory tidied: merged 3 duplicates, moved 2 facts to your profile.\"\n\
         </instructions>",
        handoff = if main {
            " A shared fact that only one Bot needs (its job, its site, its shopping or ordering rules) moves to that \
             Bot with update_memory bot:<its name> (one step, nothing is lost); steps go into that Bot's skill with \
             save_skill bot:<its name>. Shared facts stay only for what every Bot needs."
        } else {
            ""
        },
    )
}

/// kv key: this version's one-time tidy-up was scheduled (see `schedule_once`).
const ONCE_KEY: &str = "memory_tidy_skills_v1";

/// After the update that moved how-to steps into skills, every Bot gets one tidy-up on the next
/// night instead of waiting up to a week.
pub fn schedule_once(state: &Shared) {
    if state.db.kv_get(ONCE_KEY).is_some() {
        return;
    }
    let due = (now_ms() - WEEK_MS).to_string();
    for b in state.db.list_bots().unwrap_or_default() {
        state.db.kv_set(&last_key(&b.id), &due);
    }
    state.db.kv_set(ONCE_KEY, "1");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem(id: &str, text: &str, tier: &str, at: i64) -> Memory {
        Memory { id: id.into(), bot_id: None, text: text.into(), created_at: at, tier: tier.into() }
    }

    #[test]
    fn recall_searches_and_lists() {
        let m = vec![
            mem("a", "Lives in San Diego", "profile", 1),
            mem("b", "Dentist appointment on Friday", "log", 2),
            mem("c", "Allergic to peanuts", "profile", 3),
            mem("d", "Booked a dentist cleaning for December", "log", 4),
        ];
        let found = recall_text(&m, "dentist", &[], "me1");
        assert!(found.starts_with("[d]") && found.contains("[b]") && !found.contains("[a]"), "{found}");
        assert!(recall_text(&m, "zebra", &[], "me1").starts_with("Nothing in memory matches"));
        let all = recall_text(&m, "", &[], "me1");
        assert!(all.starts_with("Profile:") && all.contains("Newest log entries (2 of 2"), "{all}");
    }

    #[tokio::test]
    async fn recall_all_finds_what_another_bot_did() {
        let d = std::env::temp_dir().join(format!("ob-recall-all-{}", new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        st.config.write().await.workspace_root = d.join("bots").to_string_lossy().into();
        let a = crate::bots::create(&st, &crate::bots::NewBot { name: "A".into(), ..Default::default() }).await.unwrap();
        let b = crate::bots::create(&st, &crate::bots::NewBot { name: "B".into(), ..Default::default() }).await.unwrap();
        handle_tool(&st, &a, "remember", &json!({"fact": "Submitted the Ecotime timecard", "tier": "log"})).await.unwrap();
        handle_tool(&st, &a, "remember", &json!({"fact": "Timecard is due every other Friday", "tier": "profile", "about": "user"})).await.unwrap();

        let own = handle_tool(&st, &b, "recall", &json!({"query": "timecard"})).await.unwrap();
        assert!(!own.contains("Submitted the Ecotime"), "{own}");

        handle_tool(&st, &b, "remember", &json!({"fact": "Asked about the timecard", "tier": "log"})).await.unwrap();
        let all = handle_tool(&st, &b, "recall", &json!({"query": "timecard", "all": true})).await.unwrap();
        assert!(all.contains("(log, A) Submitted the Ecotime timecard"), "{all}");
        assert!(all.contains("(log, me) Asked about") && all.contains("(profile, user) Timecard is due"), "{all}");
        let one = handle_tool(&st, &b, "recall", &json!({"query": "ecotime", "bot": "A"})).await.unwrap();
        assert!(one.contains("(log, A) Submitted"), "{one}");
        assert_eq!(all.matches("due every other Friday").count(), 1, "{all}");

        let err = handle_tool(&st, &b, "recall", &json!({"all": true})).await.unwrap_err();
        assert!(err.contains("needs a query"), "{err}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn memories_are_private_by_default_and_never_cut() {
        let d = std::env::temp_dir().join(format!("ob-mem-{}", new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        st.config.write().await.workspace_root = d.join("bots").to_string_lossy().into();
        let a = crate::bots::create(&st, &crate::bots::NewBot { name: "A".into(), ..Default::default() }).await.unwrap();
        let b = crate::bots::create(&st, &crate::bots::NewBot { name: "B".into(), ..Default::default() }).await.unwrap();

        handle_tool(&st, &a, "remember", &json!({"fact": "Orders on Sundays", "tier": "profile"})).await.unwrap();
        handle_tool(&st, &a, "remember", &json!({"fact": "Lives in San Diego", "tier": "profile", "about": "user"})).await.unwrap();
        let seen_by_b: Vec<String> = st.db.memories_for(&b.id).unwrap().into_iter().map(|m| m.text).collect();
        assert_eq!(seen_by_b, vec!["Lives in San Diego".to_string()]);

        let long = "x".repeat(MAX_FACT + 1);
        let err = handle_tool(&st, &a, "remember", &json!({"fact": long, "tier": "log"})).await.unwrap_err();
        assert!(err.contains("Not saved") && err.contains("save_skill"), "{err}");
        assert_eq!(st.db.memories_for(&a.id).unwrap().len(), 2);
        let id = st.db.memories_for(&a.id).unwrap()[0].id.clone();
        assert!(handle_tool(&st, &a, "update_memory", &json!({"id": id, "fact": "y".repeat(MAX_FACT + 1)})).await.is_err());

        let private = st.db.memories_for(&a.id).unwrap().into_iter().find(|m| m.bot_id.is_some()).unwrap();
        assert!(handle_tool(&st, &b, "update_memory", &json!({"id": private.id, "fact": "Changed"})).await.is_err());
        assert!(handle_tool(&st, &b, "forget", &json!({"id": private.id})).await.is_err());
        assert!(st.db.memories_for(&a.id).unwrap().iter().any(|m| m.id == private.id && m.text == private.text));

        let shared = st.db.memories_for(&a.id).unwrap().into_iter().find(|m| m.bot_id.is_none()).unwrap();
        let out = handle_tool(&st, &a, "update_memory", &json!({"id": shared.id, "bot": "B"})).await.unwrap();
        assert!(out.starts_with("Moved to B"), "{out}");
        assert!(st.db.memories_for(&a.id).unwrap().iter().all(|m| m.text != "Lives in San Diego"));
        assert!(st.db.memories_for(&b.id).unwrap().iter().any(|m| m.text == "Lives in San Diego" && m.bot_id.as_deref() == Some(b.id.as_str())));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn prompt_scopes() {
        assert!(super::prompt(true).contains("shared facts about the user (about:'user'), which every Bot sees"));
        assert!(super::prompt(false).contains("Leave the shared facts about the user alone"));
        assert!(super::prompt(false).contains("save them with save_skill") && !super::prompt(false).contains("bot:<its name>"));
        assert!(super::prompt(true).contains("save_skill bot:<its name>") && super::prompt(true).contains("update_memory bot:<its name>"));
        assert!(super::prompt(false).contains("stays until a newer rule replaces it"));
    }

    #[tokio::test]
    async fn every_bot_gets_one_tidy_up_after_the_update() {
        let d = std::env::temp_dir().join(format!("ob-tidy-{}", crate::util::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        st.config.write().await.workspace_root = d.join("bots").to_string_lossy().into();
        let b = crate::bots::create(&st, &crate::bots::NewBot { name: "A".into(), ..Default::default() }).await.unwrap();
        st.db.kv_set(&super::last_key(&b.id), &super::now_ms().to_string());
        super::schedule_once(&st);
        let last: i64 = st.db.kv_get(&super::last_key(&b.id)).unwrap().parse().unwrap();
        assert!(super::now_ms() - last >= super::WEEK_MS, "due on the next night");
        st.db.kv_set(&super::last_key(&b.id), "123");
        super::schedule_once(&st);
        assert_eq!(st.db.kv_get(&super::last_key(&b.id)).unwrap(), "123");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn backup_writes_private_file_and_failure_does_not_advance_last_key() {
        let d = std::env::temp_dir().join(format!("ob-tidy-priv-{}", crate::util::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let st = crate::state::test_state(&d);
        st.config.write().await.workspace_root = d.join("work").to_string_lossy().into();
        let b = crate::bots::create(&st, &crate::bots::NewBot { name: "B".into(), ..Default::default() }).await.unwrap();
        for i in 0..super::MIN_FACTS {
            st.db
                .add_memory(&Memory {
                    id: format!("m{i}"),
                    bot_id: Some(b.id.clone()),
                    text: format!("fact {i}"),
                    created_at: i as i64,
                    tier: crate::db::PROFILE.into(),
                })
                .unwrap();
        }
        std::fs::write(d.join("bots"), b"not-a-dir").unwrap();
        super::check(&st).await;
        assert_eq!(st.db.kv_get(&super::last_key(&b.id)), None, "last_key must not advance when backup fails");

        std::fs::remove_file(d.join("bots")).unwrap();
        let mems = st.db.memories_for(&b.id).unwrap();
        super::backup(&st, &b.id, &mems).unwrap();
        let p = d.join("bots").join(&b.id).join("memory-backup.json");
        assert!(p.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
