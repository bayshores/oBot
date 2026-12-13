//! Google Calendar API client: typed response models, cursor pagination, event conversion,
//! create/update/delete/RSVP, and freeBusy lookups.

use chrono::{NaiveDate, TimeZone};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::accounts::{api, enc, Account};
use crate::calendar::{
    day_start_ms, parse_date, utc, Cal, Change, Event, Guest, Times, COLORS, FREEBUSY_SCOPE,
};
use crate::state::Shared;
use crate::util::new_id;

const BASE: &str = "https://www.googleapis.com/calendar/v3";
const MAX_PAGES: usize = 10;

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct GCalendarList {
    items: Vec<GCalendar>,
    next_page_token: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct GCalendar {
    id: String,
    summary: String,
    summary_override: String,
    primary: bool,
    access_role: String,
    selected: bool,
    time_zone: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct GEventsPage {
    items: Vec<GEvent>,
    next_page_token: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct GEvent {
    id: String,
    recurring_event_id: String,
    summary: String,
    start: GTime,
    end: GTime,
    location: String,
    description: String,
    organizer: Option<GPerson>,
    attendees: Vec<GAttendee>,
    recurrence: Vec<String>,
    html_link: String,
    conference_data: Option<GConference>,
    hangout_link: String,
    status: String,
    color_id: String,
    transparency: String,
    visibility: String,
    reminders: Option<GReminders>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct GTime {
    date_time: Option<String>,
    date: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct GPerson {
    email: String,
    display_name: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct GAttendee {
    email: String,
    display_name: String,
    response_status: String,
    optional: bool,
    #[serde(rename = "self")]
    is_self: bool,
    organizer: bool,
    resource: bool,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct GConference {
    entry_points: Vec<GEntryPoint>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct GEntryPoint {
    entry_point_type: String,
    uri: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct GReminders {
    use_default: bool,
    overrides: Vec<GReminder>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct GReminder {
    method: String,
    minutes: i64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct GFreeBusyResponse {
    calendars: std::collections::HashMap<String, GFreeBusyCal>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct GFreeBusyCal {
    errors: Vec<GFreeBusyErr>,
    busy: Vec<GFreeBusyInterval>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct GFreeBusyErr {
    reason: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct GFreeBusyInterval {
    start: String,
    end: String,
}

fn cal_id(cal: &str) -> String {
    if cal.is_empty() { "primary".into() } else { enc(cal) }
}

fn parse_when(t: &GTime) -> Option<(i64, Option<NaiveDate>)> {
    if let Some(dt) = t.date_time.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let ms = chrono::DateTime::parse_from_rfc3339(dt).ok()?.timestamp_millis();
        Some((ms, None))
    } else if let Some(d) = t.date.as_deref().and_then(parse_date) {
        Some((day_start_ms(d)?, Some(d)))
    } else {
        None
    }
}

pub(crate) fn parse_event(e: GEvent, me: &str) -> Result<Event, String> {
    let (start, sd) = parse_when(&e.start).ok_or_else(|| format!("Google Calendar event {} has an unreadable start time", e.id))?;
    let (end, ed) = parse_when(&e.end).ok_or_else(|| format!("Google Calendar event {} has an unreadable end time", e.id))?;
    let guests: Vec<Guest> = e
        .attendees
        .into_iter()
        .filter(|x| !x.resource)
        .map(|x| {
            let email = x.email.trim().to_string();
            let is_self = x.is_self || email.eq_ignore_ascii_case(me);
            Guest {
                name: x.display_name.trim().to_string(),
                response: match x.response_status.trim() {
                    "accepted" => "yes",
                    "declined" => "no",
                    "tentative" => "maybe",
                    _ => "waiting",
                }
                .into(),
                optional: x.optional,
                is_self,
                organizer: x.organizer,
                email,
            }
        })
        .collect();
    let my_response = guests.iter().find(|g| g.is_self).map(|g| g.response.clone()).unwrap_or_default();
    let video = e
        .conference_data
        .and_then(|c| c.entry_points.into_iter().find(|p| p.entry_point_type == "video").map(|p| p.uri.trim().to_string()))
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| e.hangout_link.trim().to_string());
    let organizer = match e.organizer {
        Some(o) if o.email.trim().eq_ignore_ascii_case(me) => me.to_string(),
        Some(o) if !o.display_name.trim().is_empty() && !o.email.trim().is_empty() => format!("{} <{}>", o.display_name.trim(), o.email.trim()),
        Some(o) => o.email.trim().to_string(),
        None => String::new(),
    };
    let color = e
        .color_id
        .trim()
        .parse::<usize>()
        .ok()
        .and_then(|i| i.checked_sub(1).and_then(|idx| COLORS.get(idx)))
        .map(|c| (*c).to_string())
        .unwrap_or_default();
    let (default_reminders, reminders) = match e.reminders {
        Some(r) => (r.use_default, r.overrides.into_iter().map(|x| (x.method.trim().to_string(), x.minutes)).collect()),
        None => (false, vec![]),
    };
    Ok(Event {
        id: e.id.trim().to_string(),
        series_id: e.recurring_event_id.trim().to_string(),
        calendar: String::new(),
        title: e.summary.trim().to_string(),
        start,
        end,
        days: match (sd, ed) { (Some(a), Some(b)) => Some((a, b)), _ => None },
        location: e.location.trim().to_string(),
        description: e.description.trim().to_string(),
        organizer,
        guests,
        repeat: e.recurrence,
        link: e.html_link.trim().to_string(),
        video,
        my_response,
        cancelled: e.status.trim() == "cancelled",
        color,
        show_as: if e.transparency.trim() == "transparent" { "free".into() } else { "busy".into() },
        visibility: e.visibility.trim().to_string(),
        reminders,
        default_reminders,
    })
}

pub(crate) async fn calendars(st: &Shared, a: &Account) -> Result<Vec<Cal>, String> {
    let mut out = vec![];
    let mut page_token = String::new();
    for _ in 0..MAX_PAGES {
        let mut url = format!("{BASE}/users/me/calendarList?maxResults=250");
        if !page_token.is_empty() {
            url.push_str(&format!("&pageToken={}", enc(&page_token)));
        }
        let v = api(st, a, "GET", &url, &[], None).await?;
        let page: GCalendarList = serde_json::from_value(v).map_err(|e| format!("Unreadable Google calendar list: {e}"))?;
        for c in page.items {
            let name = if c.summary_override.trim().is_empty() { c.summary.trim().to_string() } else { c.summary_override.trim().to_string() };
            out.push(Cal {
                id: c.id.trim().to_string(),
                name,
                main: c.primary,
                can_edit: matches!(c.access_role.trim(), "owner" | "writer"),
                shown: c.selected,
                time_zone: c.time_zone.trim().to_string(),
            });
        }
        match page.next_page_token.filter(|t| !t.trim().is_empty()) {
            Some(tok) => page_token = tok,
            None => break,
        }
    }
    Ok(out)
}

pub(crate) async fn list(st: &Shared, a: &Account, cal: &str, from: i64, to: i64, q: &str, max: usize) -> Result<Vec<Event>, String> {
    let mut out = vec![];
    let mut page_token = String::new();
    for _ in 0..MAX_PAGES {
        let need = max.saturating_sub(out.len()).clamp(1, 250);
        let mut url = format!(
            "{BASE}/calendars/{}/events?singleEvents=true&orderBy=startTime&maxResults={need}&timeMin={}&timeMax={}",
            cal_id(cal),
            enc(&utc(from)),
            enc(&utc(to))
        );
        if !q.is_empty() {
            url.push_str(&format!("&q={}", enc(q)));
        }
        if !page_token.is_empty() {
            url.push_str(&format!("&pageToken={}", enc(&page_token)));
        }
        let v = api(st, a, "GET", &url, &[], None).await?;
        let page: GEventsPage = serde_json::from_value(v).map_err(|e| format!("Unreadable Google events list: {e}"))?;
        for raw in page.items {
            match parse_event(raw, &a.email) {
                Ok(ev) => out.push(ev),
                Err(err) => tracing::warn!("calendar_google: skipping event: {err}"),
            }
            if out.len() >= max {
                return Ok(out);
            }
        }
        match page.next_page_token.filter(|t| !t.trim().is_empty()) {
            Some(tok) => page_token = tok,
            None => break,
        }
    }
    Ok(out)
}

pub(crate) async fn get(st: &Shared, a: &Account, cal: &str, id: &str) -> Result<Event, String> {
    let v = api(st, a, "GET", &format!("{BASE}/calendars/{}/events/{}", cal_id(cal), enc(id)), &[], None).await?;
    let raw: GEvent = serde_json::from_value(v).map_err(|e| format!("Unreadable Google event: {e}"))?;
    parse_event(raw, &a.email)
}

pub(crate) async fn write(st: &Shared, a: &Account, cal: &str, existing: Option<&Event>, ch: &Change) -> Result<Event, String> {
    let mut body = json!({});
    if let Some(t) = &ch.title { body["summary"] = json!(t); }
    if let Some(l) = &ch.location { body["location"] = json!(l); }
    if let Some(d) = &ch.description { body["description"] = json!(d); }
    match ch.times {
        Some(Times::Timed(s1, e1)) => {
            // With a timezone name, so repeating events keep their clock time across daylight saving.
            let zone = ch.time_zone.clone().or_else(crate::util::timezone_name);
            let at = |ms: i64| match zone.as_deref().and_then(|z| z.parse::<chrono_tz::Tz>().ok()) {
                Some(z) => json!({"dateTime": z.timestamp_millis_opt(ms).single().map(|d| d.format("%Y-%m-%dT%H:%M:%S").to_string()).unwrap_or_default(), "timeZone": z.name(), "date": Value::Null}),
                None => json!({"dateTime": utc(ms), "timeZone": "UTC", "date": Value::Null}),
            };
            body["start"] = at(s1);
            body["end"] = at(e1);
        }
        Some(Times::AllDay(d1, d2)) => {
            body["start"] = json!({"date": d1.to_string(), "dateTime": Value::Null});
            body["end"] = json!({"date": d2.to_string(), "dateTime": Value::Null});
        }
        None => {}
    }
    if let Some(g) = &ch.guests {
        let mut list: Vec<Value> = existing
            .map(|e| e.guests.iter().filter(|x| x.is_self || x.organizer).map(|x| json!({"email": x.email})).collect())
            .unwrap_or_default();
        for (email, optional) in g {
            let mut v = json!({"email": email});
            if *optional { v["optional"] = json!(true); }
            if let Some(old) = existing.and_then(|e| e.guests.iter().find(|x| x.email.eq_ignore_ascii_case(email))) {
                v["responseStatus"] = json!(match old.response.as_str() { "yes" => "accepted", "no" => "declined", "maybe" => "tentative", _ => "needsAction" });
            }
            list.push(v);
        }
        if g.is_empty() { list.clear(); }
        body["attendees"] = json!(list);
    }
    if let Some(r) = &ch.repeat { body["recurrence"] = json!(r); }
    if let Some(r) = &ch.reminders {
        body["reminders"] = json!({"useDefault": false, "overrides": r.iter().map(|(m, n)| json!({"method": m, "minutes": n})).collect::<Vec<_>>()});
    }
    if ch.video_call && existing.map(|e| e.video.is_empty()).unwrap_or(true) {
        body["conferenceData"] = json!({"createRequest": {"requestId": new_id(), "conferenceSolutionKey": {"type": "hangoutsMeet"}}});
    }
    if let Some(c) = &ch.color { body["colorId"] = json!(c); }
    if let Some(sh) = &ch.show_as { body["transparency"] = json!(if sh == "free" { "transparent" } else { "opaque" }); }
    if let Some(vis) = &ch.visibility { body["visibility"] = json!(vis); }
    let q = format!("sendUpdates={}&conferenceDataVersion=1", ch.notify);
    let v = match existing {
        None => api(st, a, "POST", &format!("{BASE}/calendars/{}/events?{q}", cal_id(cal)), &[], Some(body)).await?,
        Some(e) => api(st, a, "PATCH", &format!("{BASE}/calendars/{}/events/{}?{q}", cal_id(cal), enc(&e.id)), &[], Some(body)).await?,
    };
    let raw: GEvent = serde_json::from_value(v).map_err(|e| format!("Unreadable Google event: {e}"))?;
    parse_event(raw, &a.email)
}

pub(crate) async fn delete(st: &Shared, a: &Account, cal: &str, id: &str, notify: &str) -> Result<(), String> {
    api(st, a, "DELETE", &format!("{BASE}/calendars/{}/events/{}?sendUpdates={notify}", cal_id(cal), enc(id)), &[], None).await.map(|_| ())
}

pub(crate) async fn respond(st: &Shared, a: &Account, cal: &str, e: &Event, resp: &str, comment: &str) -> Result<(), String> {
    // Change only the user's own entry; the others are sent back as they are.
    let v = api(st, a, "GET", &format!("{BASE}/calendars/{}/events/{}", cal_id(cal), enc(&e.id)), &[], None).await?;
    let mut list = v.get("attendees").and_then(Value::as_array).cloned().unwrap_or_default();
    for x in list.iter_mut() {
        if x.get("self") == Some(&json!(true)) || crate::util::json_str(x, "email").eq_ignore_ascii_case(&a.email) {
            x["responseStatus"] = json!(match resp { "yes" => "accepted", "maybe" => "tentative", _ => "declined" });
            if !comment.is_empty() { x["comment"] = json!(comment); }
        }
    }
    api(st, a, "PATCH", &format!("{BASE}/calendars/{}/events/{}?sendUpdates=all", cal_id(cal), enc(&e.id)), &[], Some(json!({"attendees": list}))).await.map(|_| ())
}

/// Busy blocks per person.
pub(crate) async fn busy(st: &Shared, a: &Account, who: &[String], from: i64, to: i64) -> Result<Vec<(String, Result<Vec<(i64, i64)>, String>)>, String> {
    let has_fb = a.scopes.split_whitespace().any(|x| x == FREEBUSY_SCOPE);
    if !has_fb && who.len() > 1 {
        return Err(format!("{} hasn't allowed oBot to see free time yet. The user can click Update permissions for it in Settings › Connections.", a.email));
    }
    if !has_fb {
        let events = list(st, a, "", from, to, "", 250).await?;
        let b = events.iter().filter(|e| !e.cancelled && e.show_as != "free" && e.my_response != "no").map(|e| (e.start, e.end)).collect();
        return Ok(vec![(a.email.clone(), Ok(b))]);
    }
    let body = json!({
        "timeMin": utc(from),
        "timeMax": utc(to),
        "items": who.iter().map(|w| json!({"id": if w.eq_ignore_ascii_case(&a.email) { "primary".to_string() } else { w.clone() }})).collect::<Vec<_>>(),
    });
    let v = api(st, a, "POST", &format!("{BASE}/freeBusy"), &[], Some(body)).await?;
    let parsed: GFreeBusyResponse = serde_json::from_value(v).map_err(|e| format!("Unreadable Google freeBusy answer: {e}"))?;
    Ok(who
        .iter()
        .map(|w| {
            let key = if w.eq_ignore_ascii_case(&a.email) { "primary" } else { w.as_str() };
            let c = parsed.calendars.get(key).or_else(|| parsed.calendars.get(w));
            let Some(c) = c else { return (w.clone(), Ok(vec![])) };
            if let Some(err) = c.errors.first() {
                let why = match err.reason.trim() {
                    "notFound" => "not shared with the user".to_string(),
                    r => r.to_string(),
                };
                return (w.clone(), Err(why));
            }
            let b = c
                .busy
                .iter()
                .filter_map(|x| {
                    let s1 = chrono::DateTime::parse_from_rfc3339(x.start.trim()).ok()?.timestamp_millis();
                    let e1 = chrono::DateTime::parse_from_rfc3339(x.end.trim()).ok()?.timestamp_millis();
                    (e1 > s1).then_some((s1, e1))
                })
                .collect();
            (w.clone(), Ok(b))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unparseable_google_timestamps_are_rejected_not_zeroed() {
        let bad: GEvent = serde_json::from_value(json!({
            "id": "g1", "summary": "Bad",
            "start": {"dateTime": "nope"},
            "end": {"dateTime": "2026-11-05T15:00:00Z"}
        })).unwrap();
        assert!(parse_event(bad, "me@x.com").is_err());

        let good: GEvent = serde_json::from_value(json!({
            "id": "g2", "summary": "Standup",
            "start": {"dateTime": "2026-11-05T14:00:00Z"},
            "end": {"dateTime": "2026-11-05T14:30:00Z"}
        })).unwrap();
        let ev = parse_event(good, "me@x.com").unwrap();
        assert_eq!(ev.title, "Standup");
        assert!(ev.end > ev.start);
    }
}
