//! Routines: typed schedules, scheduler loop, and routine MCP tool handlers.
//!
//! Schedule JSON (times are the bot computer's local time, "HH:MM", 24-hour):
//!   {"kind":"once","at":<unix ms>}
//!   {"kind":"interval","minutes":30}
//!   {"kind":"daily","time":"08:00"}
//!   {"kind":"weekdays","time":"08:00"}                (Monday–Friday)
//!   {"kind":"weekly","day":"monday","time":"09:30"}
//!   {"kind":"monthly","day":1,"time":"09:00"}

use std::collections::HashMap;
use std::time::Duration;

use chrono::{Datelike, NaiveTime, Weekday};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::bots::{find_bot, target_bot};
use crate::db::{Bot, Routine};
use crate::runner;
use crate::state::Shared;
use crate::util::{from_local, json_str, new_id, now_ms, to_local, truncate_chars};

pub use crate::routine_run::{
    check_command, check_note, host_of, keep_reached, known_routes, opened_hosts, playbook_stale,
    route_check, routine_prompt, stays_quiet, stuck_reason, take_block, tool_key, Checkpoints,
    Plan, MAX_PLAYBOOK,
};

/// After this many runs in a row that nobody looked at, the routine pauses itself.
pub const MAX_UNREAD_RUNS: i64 = 5;

/// Typed schedule stored as backwards-compatible tagged JSON (`{"kind": "..."}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Schedule {
    Once { at: i64 },
    Interval { minutes: i64 },
    Daily { time: String },
    Weekdays { time: String },
    Weekly { day: String, time: String },
    Monthly { day: u8, time: String },
}

fn parse_time_str(s: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(s.trim(), "%H:%M")
        .ok()
        .or_else(|| NaiveTime::parse_from_str(s.trim(), "%H:%M:%S").ok())
}

fn parse_time(v: &Value) -> Option<NaiveTime> {
    let s = v.get("time").and_then(Value::as_str).unwrap_or("09:00");
    parse_time_str(s)
}

fn parse_weekday_value(v: &Value) -> Option<Weekday> {
    match v.get("day") {
        Some(Value::Number(n)) => match n.as_u64()? % 7 {
            0 => Some(Weekday::Sun),
            1 => Some(Weekday::Mon),
            2 => Some(Weekday::Tue),
            3 => Some(Weekday::Wed),
            4 => Some(Weekday::Thu),
            5 => Some(Weekday::Fri),
            _ => Some(Weekday::Sat),
        },
        Some(Value::String(s)) => s.trim().parse::<Weekday>().ok(),
        _ => None,
    }
}

fn local_ms(date: chrono::NaiveDate, t: NaiveTime) -> Option<i64> {
    from_local(date.and_time(t))
}

impl Schedule {
    /// Parse and validate a schedule JSON object into a canonical `Schedule`.
    pub fn parse(s: &Value) -> Result<Self, String> {
        let kind = s.get("kind").and_then(Value::as_str).unwrap_or("");
        match kind {
            "once" => {
                let at = s.get("at").and_then(Value::as_i64).ok_or("once needs \"at\" (unix ms)")?;
                Ok(Self::Once { at })
            }
            "interval" => {
                let minutes = s.get("minutes").and_then(Value::as_i64).ok_or("interval needs \"minutes\"")?;
                if minutes < 5 {
                    return Err("The shortest interval is 5 minutes".into());
                }
                Ok(Self::Interval { minutes })
            }
            "daily" => {
                let t = parse_time(s).ok_or("time must look like \"08:30\"")?;
                Ok(Self::Daily { time: t.format("%H:%M").to_string() })
            }
            "weekdays" => {
                let t = parse_time(s).ok_or("time must look like \"08:30\"")?;
                Ok(Self::Weekdays { time: t.format("%H:%M").to_string() })
            }
            "weekly" => {
                let t = parse_time(s).ok_or("time must look like \"08:30\"")?;
                let d = parse_weekday_value(s).ok_or("weekly needs \"day\" like \"monday\"")?;
                Ok(Self::Weekly { day: d.to_string().to_lowercase(), time: t.format("%H:%M").to_string() })
            }
            "monthly" => {
                let t = parse_time(s).ok_or("time must look like \"08:30\"")?;
                let d = s
                    .get("day")
                    .and_then(Value::as_u64)
                    .filter(|d| (1..=31).contains(d))
                    .ok_or("monthly needs \"day\" 1-31")? as u8;
                Ok(Self::Monthly { day: d, time: t.format("%H:%M").to_string() })
            }
            _ => Err("kind must be once, interval, daily, weekdays, weekly or monthly".into()),
        }
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }

    pub fn is_once(&self) -> bool {
        matches!(self, Self::Once { .. })
    }

    /// Next time (unix ms) strictly after `after_ms`, or None if it won't run again.
    pub fn next_run(&self, after_ms: i64) -> Option<i64> {
        let after = to_local(after_ms)?;
        match self {
            Self::Once { at } => (*at > after_ms).then_some(*at),
            Self::Interval { minutes } => Some(after_ms + (*minutes).max(5) * 60_000),
            Self::Daily { time } | Self::Weekdays { time } | Self::Weekly { time, .. } | Self::Monthly { time, .. } => {
                let t = parse_time_str(time)?;
                let wd = match self {
                    Self::Weekly { day, .. } => day.trim().parse::<Weekday>().ok(),
                    _ => None,
                };
                let mday = match self {
                    Self::Monthly { day, .. } => *day as u32,
                    _ => 1,
                };
                let mut date = after.date();
                for _ in 0..400 {
                    let ok = match self {
                        Self::Daily { .. } => true,
                        Self::Weekdays { .. } => !matches!(date.weekday(), Weekday::Sat | Weekday::Sun),
                        Self::Weekly { .. } => Some(date.weekday()) == wd,
                        Self::Monthly { .. } => date.day() == mday,
                        _ => false,
                    };
                    if ok {
                        if let Some(ms) = local_ms(date, t) {
                            if ms > after_ms {
                                return Some(ms);
                            }
                        }
                    }
                    date = date.succ_opt()?;
                }
                None
            }
        }
    }

    /// Human description, e.g. "Every weekday at 08:00".
    pub fn describe(&self) -> String {
        match self {
            Self::Once { at } => match to_local(*at) {
                Some(d) => format!("Once, {}", d.format("%b %-d at %H:%M")),
                None => "Once".into(),
            },
            Self::Interval { minutes } => {
                let m = *minutes;
                if m > 0 && m % 1440 == 0 {
                    format!("Every {} day(s)", m / 1440)
                } else if m > 0 && m % 60 == 0 {
                    format!("Every {} hour(s)", m / 60)
                } else {
                    format!("Every {m} minutes")
                }
            }
            Self::Daily { time } => format!("Every day at {time}"),
            Self::Weekdays { time } => format!("Every weekday at {time}"),
            Self::Weekly { day, time } => {
                let full = match day.trim().parse::<Weekday>().ok() {
                    Some(Weekday::Mon) => "Monday",
                    Some(Weekday::Tue) => "Tuesday",
                    Some(Weekday::Wed) => "Wednesday",
                    Some(Weekday::Thu) => "Thursday",
                    Some(Weekday::Fri) => "Friday",
                    Some(Weekday::Sat) => "Saturday",
                    Some(Weekday::Sun) => "Sunday",
                    None => day.as_str(),
                };
                format!("Every {full} at {time}")
            }
            Self::Monthly { day, time } => format!("Monthly on day {day} at {time}"),
        }
    }
}

/// Check a schedule and return a clean JSON copy, or an error message for the bot.
pub fn validate(s: &Value) -> Result<Value, String> {
    Schedule::parse(s).map(|sc| sc.to_value())
}

/// Next time (unix ms) strictly after `after_ms`, or None if it won't run again.
pub fn next_run(s: &Value, after_ms: i64) -> Option<i64> {
    Schedule::parse(s)
        .or_else(|_| serde_json::from_value::<Schedule>(s.clone()).map_err(|e| e.to_string()))
        .ok()
        .and_then(|sc| sc.next_run(after_ms))
}

/// Human description, e.g. "Every weekday at 08:00".
pub fn describe(s: &Value) -> String {
    if let Ok(sc) = Schedule::parse(s).or_else(|_| serde_json::from_value::<Schedule>(s.clone()).map_err(|e| e.to_string())) {
        return sc.describe();
    }
    "Custom".into()
}

pub fn routine_json(r: &Routine) -> Value {
    json!({
        "id": r.id, "bot_id": r.bot_id, "name": r.name, "prompt": r.prompt, "schedule": r.schedule,
        "schedule_text": describe(&r.schedule), "enabled": r.enabled, "next_run_at": r.next_run_at,
        "last_run_at": r.last_run_at, "paused_for_unread": r.unread_runs >= MAX_UNREAD_RUNS, "model": r.model,
    })
}

/// Parse "2026-11-03T09:00" (local) or RFC 3339 into unix ms.
pub(crate) fn parse_local(at: &str) -> Option<i64> {
    use chrono::NaiveDateTime;
    let at = at.trim();
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(at) {
        return Some(d.timestamp_millis());
    }
    for f in ["%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(n) = NaiveDateTime::parse_from_str(at, f) {
            return from_local(n);
        }
    }
    None
}

pub(crate) fn normalize_schedule(v: &Value) -> Result<Value, String> {
    let mut v = v.clone();
    if v.get("kind").and_then(Value::as_str) == Some("once") {
        if let Some(at) = v.get("at").and_then(Value::as_str) {
            let ms = parse_local(at).ok_or("couldn't read \"at\"; use a local time like 2026-11-03T09:00")?;
            v["at"] = json!(ms);
        }
    }
    validate(&v)
}

/// A routine ready to save (its schedule checked and its first run worked out).
pub(crate) fn new_routine(bot_id: &str, name: &str, prompt: &str, schedule: &Value) -> Result<Routine, String> {
    let sched = normalize_schedule(schedule)?;
    let next = next_run(&sched, now_ms()).ok_or("That schedule never runs")?;
    let r = Routine {
        id: new_id()[..10].to_string(),
        bot_id: bot_id.into(),
        name: truncate_chars(name.trim(), 80),
        prompt: prompt.trim().into(),
        schedule: sched,
        enabled: true,
        next_run_at: Some(next),
        last_run_at: None,
        unread_runs: 0,
        created_at: now_ms(),
        ..Default::default()
    };
    if r.name.is_empty() || r.prompt.is_empty() {
        return Err("A routine needs a name and a prompt".into());
    }
    Ok(r)
}

/// Handle routine & check-in MCP tools (`check_back_later`, `create_routine`, `list_routines`,
/// `update_routine`, `delete_routine`, `move_routine`).
/// Schedule object schema shared by routine creation/update and bot creation tools.
pub fn schedule_schema() -> Value {
    json!({
        "type": "object",
        "description": "When it runs, in this computer's local time. One of: {kind:'once', at:'2026-11-03T09:00'} · {kind:'interval', minutes:60} · {kind:'daily', time:'08:00'} · {kind:'weekdays', time:'08:00'} · {kind:'weekly', day:'monday', time:'09:30'} · {kind:'monthly', day:1, time:'09:00'}",
        "properties": {
            "kind": {"type": "string", "enum": ["once", "interval", "daily", "weekdays", "weekly", "monthly"]},
            "at": {"type": "string"}, "minutes": {"type": "integer"}, "time": {"type": "string"},
            "day": {"type": ["string", "integer"]}
        },
        "required": ["kind"]
    })
}

/// MCP tool schemas owned by the routines module.
pub fn tool_definitions() -> Vec<Value> {
    let sched = schedule_schema();
    vec![
        json!({
            "name": "check_back_later",
            "description": "Schedule yourself to continue later and message the user then (e.g. 'I'll check the tracking tomorrow at 9'). The note is what you'll be reminded of.",
            "inputSchema": {"type": "object", "properties": {
                "note": {"type": "string"},
                "in_minutes": {"type": "integer"},
                "at": {"type": "string", "description": "Local time like '2026-11-03T09:00' (use instead of in_minutes)"}
            }, "required": ["note"]}
        }),
        json!({
            "name": "create_routine",
            "description": "Create a recurring task you'll run on a schedule (e.g. a morning briefing every weekday at 8:00). Only create one when the user asks for it or agrees. If one of your routines already does part of it, ask the user whether to change that one instead. Give \"bot\" to create it for another of the user's Bots (it then runs in that Bot's chat).",
            "inputSchema": {"type": "object", "properties": {
                "name": {"type": "string"},
                "prompt": {"type": "string", "description": "What to do each time"},
                "schedule": sched.clone(),
                "bot": {"type": "string", "description": "Optional: another Bot's name or id"}
            }, "required": ["name", "prompt", "schedule"]}
        }),
        json!({
            "name": "list_routines",
            "description": "List your routines and scheduled check-ins. Give \"bot\" for another Bot's, or all:true for every Bot's.",
            "inputSchema": {"type": "object", "properties": {
                "bot": {"type": "string", "description": "Optional: another Bot's name or id"},
                "all": {"type": "boolean"}
            }}
        }),
        json!({
            "name": "update_routine",
            "description": "Change, pause or resume a routine (yours or another Bot's, by id).",
            "inputSchema": {"type": "object", "properties": {
                "id": {"type": "string"}, "name": {"type": "string"}, "prompt": {"type": "string"},
                "schedule": sched, "enabled": {"type": "boolean"}
            }, "required": ["id"]}
        }),
        json!({
            "name": "delete_routine",
            "description": "Delete a routine (yours or another Bot's, by id).",
            "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}
        }),
        json!({
            "name": "move_routine",
            "description": "Hand a routine over to another of the user's Bots (it keeps its schedule and then runs in that Bot's chat).",
            "inputSchema": {"type": "object", "properties": {
                "id": {"type": "string"},
                "to_bot": {"type": "string", "description": "The Bot's name or id"}
            }, "required": ["id", "to_bot"]}
        }),
    ]
}

pub(crate) async fn handle_tool(state: &Shared, bot: &Bot, name: &str, args: &Value) -> Result<String, String> {
    let bot_id = bot.id.as_str();
    match name {
        "check_back_later" => {
            let note = json_str(args, "note");
            let at = if let Some(m) = args.get("in_minutes").and_then(Value::as_i64) {
                now_ms() + m.max(1) * 60_000
            } else {
                parse_local(json_str(args, "at"))
                    .ok_or("Give in_minutes or a local time in \"at\" like 2026-11-03T09:00")?
            };
            let sched = Schedule::Once { at };
            let r = Routine {
                id: new_id()[..10].to_string(),
                bot_id: bot_id.into(),
                name: truncate_chars(if note.is_empty() { "Check-in" } else { note }, 60),
                prompt: note.into(),
                schedule: sched.to_value(),
                enabled: true,
                next_run_at: Some(at),
                last_run_at: None,
                unread_runs: 0,
                created_at: now_ms(),
                ..Default::default()
            };
            state.db.upsert_routine(&r).map_err(|e| e.to_string())?;
            state.emit("routines.updated", json!({"bot_id": bot_id}));
            Ok(format!("OK, you'll be woken up {}.", sched.describe().to_lowercase()))
        }

        "create_routine" => {
            let target = target_bot(state, bot, args)?;
            let r = new_routine(
                &target.id,
                json_str(args, "name"),
                json_str(args, "prompt"),
                args.get("schedule").unwrap_or(&Value::Null),
            )?;
            state.db.upsert_routine(&r).map_err(|e| e.to_string())?;
            let what = format!("“{}” · {}", r.name, describe(&r.schedule));
            if target.id == bot_id {
                runner::add_event(
                    state,
                    bot_id,
                    &format!("Created routine {what}"),
                    json!({"kind": "routine-created", "routine_id": r.id}),
                );
            } else {
                runner::add_event(
                    state,
                    bot_id,
                    &format!("Created routine {what} for {}", target.name),
                    json!({"kind": "routine-created", "routine_id": r.id, "bot_id": target.id}),
                );
                runner::add_event(
                    state,
                    &target.id,
                    &format!("{} gave you the routine {what}", bot.name),
                    json!({"kind": "routine-created", "routine_id": r.id, "bot_id": bot_id}),
                );
            }
            state.emit("routines.updated", json!({"bot_id": target.id}));
            Ok(format!(
                "Routine saved (id {}) for {}. {}.",
                r.id,
                if target.id == bot_id { "you".to_string() } else { target.name.clone() },
                describe(&r.schedule)
            ))
        }

        "list_routines" => {
            let all = args.get("all").and_then(Value::as_bool).unwrap_or(false);
            let rs = if all {
                state.db.routines_for(None).map_err(|e| e.to_string())?
            } else {
                let target = target_bot(state, bot, args)?;
                state.db.routines_for(Some(&target.id)).map_err(|e| e.to_string())?
            };
            if rs.is_empty() {
                return Ok("No routines yet.".into());
            }
            let names: HashMap<String, String> = state
                .db
                .list_bots()
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|b| (b.id, b.name))
                .collect();
            Ok(rs
                .iter()
                .map(|r| {
                    let mut v = routine_json(r);
                    v["bot_name"] = json!(names.get(&r.bot_id).cloned().unwrap_or_default());
                    v.to_string()
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }

        "update_routine" => {
            let mut r = state
                .db
                .get_routine(json_str(args, "id"))
                .map_err(|e| e.to_string())?
                .ok_or("No routine with that id")?;
            if let Some(n) = args.get("name").and_then(Value::as_str) {
                r.name = truncate_chars(n.trim(), 80);
            }
            if let Some(p) = args.get("prompt").and_then(Value::as_str) {
                r.prompt = p.trim().into();
            }
            if let Some(sc) = args.get("schedule") {
                r.schedule = normalize_schedule(sc)?;
            }
            if let Some(e) = args.get("enabled").and_then(Value::as_bool) {
                r.enabled = e;
                r.unread_runs = 0;
            }
            r.next_run_at = if r.enabled { next_run(&r.schedule, now_ms()) } else { None };
            state.db.upsert_routine(&r).map_err(|e| e.to_string())?;
            state.emit("routines.updated", json!({"bot_id": r.bot_id}));
            Ok("Routine updated.".into())
        }

        "delete_routine" => {
            let r = state
                .db
                .get_routine(json_str(args, "id"))
                .map_err(|e| e.to_string())?
                .ok_or("No routine with that id")?;
            state.db.delete_routine(&r.id).map_err(|e| e.to_string())?;
            if r.bot_id != bot_id {
                runner::add_event(
                    state,
                    &r.bot_id,
                    &format!("{} deleted the routine “{}”", bot.name, r.name),
                    json!({"kind": "routine-deleted", "bot_id": bot_id}),
                );
            }
            state.emit("routines.updated", json!({"bot_id": r.bot_id}));
            Ok("Routine deleted.".into())
        }

        "move_routine" => {
            let mut r = state
                .db
                .get_routine(json_str(args, "id"))
                .map_err(|e| e.to_string())?
                .ok_or("No routine with that id")?;
            let to = find_bot(state, json_str(args, "to_bot"))?;
            if r.bot_id == to.id {
                return Ok(format!("That routine already belongs to {}.", to.name));
            }
            let from = state
                .db
                .get_bot(&r.bot_id)
                .ok()
                .flatten()
                .map(|b| b.name)
                .unwrap_or_else(|| "another Bot".into());
            let from_id = std::mem::replace(&mut r.bot_id, to.id.clone());
            r.unread_runs = 0;
            state.db.upsert_routine(&r).map_err(|e| e.to_string())?;
            let what = format!("“{}” · {}", r.name, describe(&r.schedule));
            runner::add_event(
                state,
                &from_id,
                &format!("Moved the routine {what} to {}", to.name),
                json!({"kind": "routine-moved", "routine_id": r.id, "bot_id": to.id}),
            );
            runner::add_event(
                state,
                &to.id,
                &format!("Took over the routine {what} from {from}"),
                json!({"kind": "routine-moved", "routine_id": r.id, "bot_id": from_id}),
            );
            state.emit("routines.updated", json!({"bot_id": from_id}));
            state.emit("routines.updated", json!({"bot_id": to.id}));
            Ok(format!("Moved. {} now runs it ({}).", to.name, describe(&r.schedule)))
        }

        other => Err(format!("Unknown routine tool {other}")),
    }
}

/// What the Bot is told when a check-in it scheduled with check_back_later comes due.
fn wakeup_prompt(r: &Routine) -> String {
    format!(
        "<obot_wakeup kind=\"check_in\">\n\
         It's time for the check-in you scheduled earlier: \"{name}\". Now: {now}.\n\
         Your note to yourself: {note}\n\
         </obot_wakeup>\n\
         <instructions>\n\
         1. This is an automatic wake-up from oBot, not a message from the user.\n\
         2. Do what you planned, then tell the user what they need to know.\n\
         3. If you need to check again later, schedule another check_back_later.\n\
         </instructions>",
        name = r.name,
        now = crate::util::now_local().format("%A %Y-%m-%d %H:%M"),
        note = r.prompt.trim(),
    )
}

/// Background loop that starts due routines.
pub fn spawn_scheduler(state: Shared) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(20));
        loop {
            tick.tick().await;
            let now = now_ms();
            let Ok(due) = state.db.due_routines(now) else { continue };
            for mut r in due {
                let is_wakeup = Schedule::parse(&r.schedule).map(|s| s.is_once()).unwrap_or(false);
                r.last_run_at = Some(now);
                r.next_run_at = next_run(&r.schedule, now);
                if r.next_run_at.is_none() {
                    r.enabled = false;
                }
                r.unread_runs += 1;
                if r.unread_runs > MAX_UNREAD_RUNS && !is_wakeup {
                    // Nobody has looked at the results for a while: pause instead of wasting usage.
                    r.enabled = false;
                    let _ = state.db.upsert_routine(&r);
                    runner::add_event(
                        &state,
                        &r.bot_id,
                        &format!("Paused the routine “{}” because nobody has read its results. Turn it back on in the bot's settings.", r.name),
                        json!({"kind": "routine-paused", "routine_id": r.id}),
                    );
                    state.emit("routines.updated", json!({ "bot_id": r.bot_id }));
                    continue;
                }
                let _ = state.db.upsert_routine(&r);
                state.emit("routines.updated", json!({ "bot_id": r.bot_id }));

                let label = if is_wakeup { "Checking back in" } else { "Running routine" };
                runner::add_event(
                    &state,
                    &r.bot_id,
                    &format!("{label}: {}", r.name),
                    json!({"kind": "routine-run", "routine_id": r.id}),
                );
                // A check-in the Bot set for itself continues what it was doing, so it runs in the
                // main conversation. A routine is a task of its own and gets its own conversation.
                if is_wakeup {
                    runner::enqueue(&state, &r.bot_id, wakeup_prompt(&r)).await;
                } else {
                    runner::enqueue_routine(&state, &r.bot_id, &r.id, false).await;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Local, TimeZone, Timelike};

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        Local.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap().timestamp_millis()
    }

    #[test]
    fn typed_schedule_serde_roundtrip_matches_existing_json() {
        let cases = vec![
            (Schedule::Once { at: 1_700_000_000_000 }, json!({"kind": "once", "at": 1_700_000_000_000i64})),
            (Schedule::Interval { minutes: 30 }, json!({"kind": "interval", "minutes": 30})),
            (Schedule::Daily { time: "08:00".into() }, json!({"kind": "daily", "time": "08:00"})),
            (Schedule::Weekdays { time: "08:30".into() }, json!({"kind": "weekdays", "time": "08:30"})),
            (Schedule::Weekly { day: "mon".into(), time: "09:30".into() }, json!({"kind": "weekly", "day": "mon", "time": "09:30"})),
            (Schedule::Monthly { day: 15, time: "09:00".into() }, json!({"kind": "monthly", "day": 15, "time": "09:00"})),
        ];
        for (sched, expected) in cases {
            let val = serde_json::to_value(&sched).unwrap();
            assert_eq!(val, expected);
            let back: Schedule = serde_json::from_value(val.clone()).unwrap();
            assert_eq!(back, sched);
            assert_eq!(Schedule::parse(&val).unwrap(), sched);
        }
    }

    #[test]
    fn daily_and_weekdays() {
        // Friday 2026-11-06 10:00
        let now = at(2026, 11, 6, 10, 0);
        let daily = next_run(&json!({"kind":"daily","time":"08:00"}), now).unwrap();
        assert_eq!(daily, at(2026, 11, 7, 8, 0));
        let wk = next_run(&json!({"kind":"weekdays","time":"08:00"}), now).unwrap();
        assert_eq!(wk, at(2026, 11, 9, 8, 0)); // skips the weekend
        let later_today = next_run(&json!({"kind":"daily","time":"18:30"}), now).unwrap();
        assert_eq!(Local.timestamp_millis_opt(later_today).unwrap().hour(), 18);
    }

    #[test]
    fn weekly_monthly_once_interval() {
        let now = at(2026, 11, 6, 10, 0);
        assert_eq!(next_run(&json!({"kind":"weekly","day":"monday","time":"09:30"}), now).unwrap(), at(2026, 11, 9, 9, 30));
        assert_eq!(next_run(&json!({"kind":"monthly","day":1,"time":"09:00"}), now).unwrap(), at(2026, 12, 1, 9, 0));
        assert_eq!(next_run(&json!({"kind":"once","at": now - 1}), now), None);
        assert_eq!(next_run(&json!({"kind":"interval","minutes":30}), now).unwrap(), now + 30 * 60_000);
        assert!(validate(&json!({"kind":"interval","minutes":1})).is_err());
        assert_eq!(describe(&json!({"kind":"weekly","day":"monday","time":"09:30"})), "Every Monday at 09:30");
    }
}
