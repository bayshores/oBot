//! Outlook (Microsoft Graph) calendar API client: typed response models, `@odata.nextLink`
//! pagination, event conversion, recurrence mapping, create/update/delete/RSVP, and schedule lookup.

use chrono::{Datelike, NaiveDate, NaiveDateTime, TimeZone, Weekday};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::accounts::{api, enc, Account};
use crate::calendar::{local_date, utc, Cal, Change, Event, Freq, Guest, RRule, Times};
use crate::state::Shared;
use crate::util::now_ms;

const BASE: &str = "https://graph.microsoft.com/v1.0/me";
const UTC: (&str, &str) = ("Prefer", "outlook.timezone=\"UTC\"");
const TEXT_BODY: (&str, &str) = ("Prefer", "outlook.body-content-type=\"text\"");
const SELECT: &str = "id,subject,start,end,isAllDay,location,attendees,organizer,webLink,onlineMeeting,isOnlineMeeting,responseStatus,showAs,sensitivity,type,seriesMasterId,isCancelled,isReminderOn,reminderMinutesBeforeStart,recurrence,body";
const MAX_PAGES: usize = 10;

#[derive(Deserialize, Default)]
#[serde(default)]
struct MsPage<T> {
    value: Vec<T>,
    #[serde(rename = "@odata.nextLink")]
    next_link: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct MsCalendar {
    id: String,
    name: String,
    is_default_calendar: bool,
    can_edit: bool,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct MsEvent {
    id: String,
    series_master_id: String,
    subject: String,
    start: Option<MsDateTime>,
    end: Option<MsDateTime>,
    is_all_day: bool,
    location: Option<MsLocation>,
    body: Option<MsBody>,
    organizer: Option<MsOrganizer>,
    attendees: Vec<MsAttendee>,
    recurrence: Option<MsRecurrence>,
    web_link: String,
    online_meeting: Option<MsOnlineMeeting>,
    response_status: Option<MsResponseStatus>,
    is_cancelled: bool,
    show_as: String,
    sensitivity: String,
    is_reminder_on: bool,
    reminder_minutes_before_start: Option<i64>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct MsDateTime {
    date_time: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct MsLocation {
    display_name: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MsBody {
    content: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct MsOrganizer {
    email_address: MsEmailAddr,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MsEmailAddr {
    address: String,
    name: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct MsAttendee {
    #[serde(rename = "type")]
    kind: String,
    email_address: MsEmailAddr,
    status: Option<MsResponseStatus>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MsResponseStatus {
    response: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct MsOnlineMeeting {
    join_url: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MsRecurrence {
    pattern: MsPattern,
    range: MsRange,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct MsPattern {
    #[serde(rename = "type")]
    kind: String,
    interval: Option<i64>,
    days_of_week: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct MsRange {
    #[serde(rename = "type")]
    kind: String,
    end_date: String,
    number_of_occurrences: Option<i64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MsScheduleResponse {
    value: Vec<MsSchedule>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct MsSchedule {
    schedule_id: String,
    error: Option<MsScheduleError>,
    schedule_items: Vec<MsScheduleItem>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MsScheduleError {
    message: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MsScheduleItem {
    status: String,
    start: Option<MsDateTime>,
    end: Option<MsDateTime>,
}

/// Parse a Graph UTC timestamp (`2026-11-05T14:00:00.0000000` or RFC3339). Returns `None` if unreadable.
pub(crate) fn parse_graph_time(raw: &str) -> Option<i64> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(t) {
        return Some(dt.timestamp_millis());
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S"] {
        if let Ok(n) = NaiveDateTime::parse_from_str(t, fmt) {
            return Some(n.and_utc().timestamp_millis());
        }
    }
    None
}

fn events_path(cal: &str) -> String {
    if cal.is_empty() { format!("{BASE}/calendar") } else { format!("{BASE}/calendars/{}", enc(cal)) }
}

/// "every week on Mon, Wed until 2027-06-01" from Outlook's repeat pattern.
fn describe_recurrence(r: &MsRecurrence) -> String {
    let n = r.pattern.interval.unwrap_or(1).max(1);
    let unit = match r.pattern.kind.trim() {
        "daily" => "day",
        "weekly" => "week",
        "absoluteMonthly" | "relativeMonthly" => "month",
        _ => "year",
    };
    let mut t = if n == 1 { format!("every {unit}") } else { format!("every {n} {unit}s") };
    if !r.pattern.days_of_week.is_empty() {
        let days: Vec<&str> = r.pattern.days_of_week.iter().map(|d| d.get(..3).unwrap_or(d.as_str())).collect();
        t.push_str(&format!(" on {}", days.join(", ")));
    }
    match r.range.kind.trim() {
        "endDate" if !r.range.end_date.trim().is_empty() => t.push_str(&format!(" until {}", r.range.end_date.trim())),
        "numbered" => t.push_str(&format!(" ({} times)", r.range.number_of_occurrences.unwrap_or(0))),
        _ => {}
    }
    t
}

pub(crate) fn parse_event(e: MsEvent, me: &str) -> Result<Event, String> {
    let start = e.start.as_ref().and_then(|s| parse_graph_time(&s.date_time)).ok_or_else(|| format!("Outlook event {} has an unreadable start time", e.id))?;
    let end = e.end.as_ref().and_then(|s| parse_graph_time(&s.date_time)).ok_or_else(|| format!("Outlook event {} has an unreadable end time", e.id))?;
    let utc_date = |ms: i64| chrono::DateTime::from_timestamp_millis(ms).map(|x| x.date_naive());
    let org_addr = e.organizer.as_ref().map(|o| o.email_address.address.trim().to_string()).unwrap_or_default();
    let org_name = e.organizer.as_ref().map(|o| o.email_address.name.trim().to_string()).unwrap_or_default();
    let mut guests: Vec<Guest> = e
        .attendees
        .into_iter()
        .filter(|x| x.kind.trim() != "resource")
        .map(|x| {
            let email = x.email_address.address.trim().to_string();
            let resp = x.status.as_ref().map(|s| s.response.trim()).unwrap_or("");
            Guest {
                name: x.email_address.name.trim().to_string(),
                response: match resp {
                    "accepted" | "organizer" => "yes",
                    "declined" => "no",
                    "tentativelyAccepted" => "maybe",
                    _ => "waiting",
                }
                .into(),
                optional: x.kind.trim() == "optional",
                is_self: email.eq_ignore_ascii_case(me),
                organizer: email.eq_ignore_ascii_case(&org_addr),
                email,
            }
        })
        .collect();
    // Outlook doesn't list the user among the guests of an invitation they received; add them so replies work.
    let mine = e.response_status.as_ref().map(|r| r.response.trim()).unwrap_or("");
    if !guests.is_empty() && !guests.iter().any(|g| g.is_self) && !org_addr.eq_ignore_ascii_case(me) {
        guests.push(Guest { email: me.to_string(), name: String::new(), response: "waiting".into(), optional: false, is_self: true, organizer: false });
    }
    let my_response = match mine {
        "accepted" => "yes",
        "declined" => "no",
        "tentativelyAccepted" => "maybe",
        "notResponded" | "none" if !org_addr.eq_ignore_ascii_case(me) && !guests.is_empty() => "waiting",
        _ => "",
    }
    .to_string();
    for g in guests.iter_mut().filter(|g| g.is_self) {
        if !my_response.is_empty() {
            g.response = my_response.clone();
        }
    }
    let repeat = e.recurrence.as_ref().map(|r| vec![describe_recurrence(r)]).unwrap_or_default();
    let days = if e.is_all_day {
        match (utc_date(start), utc_date(end)) { (Some(a), Some(b)) => Some((a, b)), _ => None }
    } else {
        None
    };
    let organizer = if org_addr.eq_ignore_ascii_case(me) {
        me.to_string()
    } else if !org_name.is_empty() && !org_addr.is_empty() {
        format!("{org_name} <{org_addr}>")
    } else {
        org_addr
    };
    Ok(Event {
        id: e.id.trim().to_string(),
        series_id: e.series_master_id.trim().to_string(),
        calendar: String::new(),
        title: e.subject.trim().to_string(),
        start,
        end,
        days,
        location: e.location.map(|l| l.display_name.trim().to_string()).unwrap_or_default(),
        description: e.body.map(|b| b.content.trim().to_string()).unwrap_or_default(),
        organizer,
        guests,
        repeat,
        link: e.web_link.trim().to_string(),
        video: e.online_meeting.map(|m| m.join_url.trim().to_string()).unwrap_or_default(),
        my_response,
        cancelled: e.is_cancelled,
        color: String::new(),
        show_as: match e.show_as.trim() { "free" => "free", "" => "", _ => "busy" }.into(),
        visibility: match e.sensitivity.trim() { "private" | "confidential" => "private", _ => "default" }.into(),
        reminders: if e.is_reminder_on { vec![("popup".into(), e.reminder_minutes_before_start.unwrap_or(15))] } else { vec![] },
        default_reminders: false,
    })
}

pub(crate) async fn calendars(st: &Shared, a: &Account) -> Result<Vec<Cal>, String> {
    let mut out = vec![];
    let mut url = format!("{BASE}/calendars?$select=id,name,isDefaultCalendar,canEdit&$top=100");
    for _ in 0..MAX_PAGES {
        let v = api(st, a, "GET", &url, &[], None).await?;
        let page: MsPage<MsCalendar> = serde_json::from_value(v).map_err(|e| format!("Unreadable Outlook calendar list: {e}"))?;
        for c in page.value {
            out.push(Cal {
                id: c.id.trim().to_string(),
                name: c.name.trim().to_string(),
                main: c.is_default_calendar,
                can_edit: c.can_edit,
                shown: true,
                time_zone: String::new(),
            });
        }
        match page.next_link.filter(|u| u.starts_with("https://graph.microsoft.com/")) {
            Some(next) => url = next,
            None => break,
        }
    }
    Ok(out)
}

pub(crate) async fn list(st: &Shared, a: &Account, cal: &str, from: i64, to: i64, q: &str, max: usize) -> Result<Vec<Event>, String> {
    let words: Vec<String> = q.to_lowercase().split_whitespace().map(str::to_string).collect();
    let top = if words.is_empty() { max.min(100) } else { 250 };
    let mut url = format!(
        "{}/calendarView?startDateTime={}&endDateTime={}&$top={top}&$orderby=start/dateTime&$select={SELECT}",
        events_path(cal),
        enc(&utc(from)),
        enc(&utc(to)),
    );
    let mut out = vec![];
    for _ in 0..MAX_PAGES {
        let v = api(st, a, "GET", &url, &[UTC, TEXT_BODY], None).await?;
        let page: MsPage<MsEvent> = serde_json::from_value(v).map_err(|e| format!("Unreadable Outlook events list: {e}"))?;
        for raw in page.value {
            let ev = match parse_event(raw, &a.email) {
                Ok(ev) => ev,
                Err(err) => {
                    tracing::warn!("calendar_outlook: skipping event: {err}");
                    continue;
                }
            };
            if !words.is_empty() {
                let hay = format!("{} {} {} {}", ev.title, ev.location, ev.description, ev.guests.iter().map(|g| g.email.as_str()).collect::<Vec<_>>().join(" ")).to_lowercase();
                if !words.iter().all(|w| hay.contains(w)) {
                    continue;
                }
            }
            out.push(ev);
            if out.len() >= max {
                return Ok(out);
            }
        }
        match page.next_link.filter(|u| u.starts_with("https://graph.microsoft.com/")) {
            Some(next) => url = next,
            None => break,
        }
    }
    Ok(out)
}

pub(crate) async fn get(st: &Shared, a: &Account, id: &str) -> Result<Event, String> {
    let v = api(st, a, "GET", &format!("{BASE}/events/{}?$select={SELECT}", enc(id)), &[UTC, TEXT_BODY], None).await?;
    let raw: MsEvent = serde_json::from_value(v).map_err(|e| format!("Unreadable Outlook event: {e}"))?;
    parse_event(raw, &a.email)
}

pub(crate) async fn write(st: &Shared, a: &Account, cal: &str, existing: Option<&Event>, ch: &Change) -> Result<Event, String> {
    let mut body = json!({});
    if let Some(t) = &ch.title { body["subject"] = json!(t); }
    if let Some(l) = &ch.location { body["location"] = json!({"displayName": l}); }
    if let Some(d) = &ch.description { body["body"] = json!({"contentType": "Text", "content": d}); }
    if let Some(g) = &ch.guests {
        body["attendees"] = json!(g.iter().map(|(x, o)| json!({"emailAddress": {"address": x}, "type": if *o { "optional" } else { "required" }})).collect::<Vec<_>>());
    }
    let naive = |ms: i64| chrono::DateTime::from_timestamp_millis(ms).map(|d| d.format("%Y-%m-%dT%H:%M:%S").to_string()).unwrap_or_default();
    let mut first = existing.map(|e| e.days.map(|d| d.0).unwrap_or_else(|| local_date(e.start)));
    match ch.times {
        Some(Times::Timed(s1, e1)) => {
            body["isAllDay"] = json!(false);
            let zone = ch.time_zone.clone().or_else(crate::util::timezone_name).and_then(|z| z.parse::<chrono_tz::Tz>().ok());
            let at = |ms: i64| match zone {
                Some(z) => json!({"dateTime": z.timestamp_millis_opt(ms).single().map(|d| d.format("%Y-%m-%dT%H:%M:%S").to_string()).unwrap_or_default(), "timeZone": z.name()}),
                None => json!({"dateTime": naive(ms), "timeZone": "UTC"}),
            };
            body["start"] = at(s1);
            body["end"] = at(e1);
            first = Some(local_date(s1));
        }
        Some(Times::AllDay(d1, d2)) => {
            body["isAllDay"] = json!(true);
            body["start"] = json!({"dateTime": format!("{d1}T00:00:00"), "timeZone": "UTC"});
            body["end"] = json!({"dateTime": format!("{d2}T00:00:00"), "timeZone": "UTC"});
            first = Some(d1);
        }
        None => {}
    }
    if let Some(r) = &ch.repeat {
        body["recurrence"] = if r.is_empty() {
            Value::Null
        } else {
            let parsed = RRule::parse(r).ok_or("Outlook repeats daily, weekly, monthly or yearly (RRULE:FREQ=DAILY|WEEKLY|MONTHLY|YEARLY)")?;
            rrule_to_outlook(&parsed, first.unwrap_or_else(|| local_date(now_ms())))
        };
    }
    if let Some(r) = &ch.reminders {
        match r.first() {
            Some((_, n)) => {
                body["isReminderOn"] = json!(true);
                body["reminderMinutesBeforeStart"] = json!(n);
            }
            None => body["isReminderOn"] = json!(false),
        }
    }
    if ch.video_call {
        body["isOnlineMeeting"] = json!(true);
        body["onlineMeetingProvider"] = json!("teamsForBusiness");
    }
    if let Some(sh) = &ch.show_as { body["showAs"] = json!(sh); }
    if let Some(vis) = &ch.visibility { body["sensitivity"] = json!(if vis == "private" { "private" } else { "normal" }); }
    let v = match existing {
        None => api(st, a, "POST", &format!("{}/events", events_path(cal)), &[UTC], Some(body)).await?,
        Some(e) => api(st, a, "PATCH", &format!("{BASE}/events/{}", enc(&e.id)), &[UTC], Some(body)).await?,
    };
    let raw: MsEvent = serde_json::from_value(v).map_err(|e| format!("Unreadable Outlook event: {e}"))?;
    parse_event(raw, &a.email)
}

pub(crate) async fn delete(st: &Shared, a: &Account, id: &str) -> Result<(), String> {
    api(st, a, "DELETE", &format!("{BASE}/events/{}", enc(id)), &[], None).await.map(|_| ())
}

pub(crate) async fn respond(st: &Shared, a: &Account, id: &str, resp: &str, comment: &str) -> Result<(), String> {
    let action = match resp { "yes" => "accept", "maybe" => "tentativelyAccept", _ => "decline" };
    api(st, a, "POST", &format!("{BASE}/events/{}/{action}", enc(id)), &[], Some(json!({"comment": comment, "sendResponse": true}))).await.map(|_| ())
}

/// Convert a parsed `RRule` to Microsoft Graph's `recurrence` JSON object.
pub(crate) fn rrule_to_outlook(rule: &RRule, first: NaiveDate) -> Value {
    let day_long = |c: &str| -> Option<&'static str> {
        Some(match c {
            "MO" => "monday", "TU" => "tuesday", "WE" => "wednesday", "TH" => "thursday", "FR" => "friday", "SA" => "saturday", "SU" => "sunday",
            _ => return None,
        })
    };
    let weekday_of_first = match first.weekday() {
        Weekday::Mon => "monday", Weekday::Tue => "tuesday", Weekday::Wed => "wednesday", Weekday::Thu => "thursday", Weekday::Fri => "friday", Weekday::Sat => "saturday", Weekday::Sun => "sunday",
    };
    let interval = i64::from(rule.interval);
    let pattern = match rule.freq {
        Freq::Daily => json!({"type": "daily", "interval": interval}),
        Freq::Weekly => {
            let days: Vec<&str> = if rule.byday.is_empty() { vec![weekday_of_first] } else { rule.byday.iter().filter_map(|d| day_long(&d.code)).collect() };
            let days = if days.is_empty() { vec![weekday_of_first] } else { days };
            json!({"type": "weekly", "interval": interval, "daysOfWeek": days, "firstDayOfWeek": "sunday"})
        }
        Freq::Monthly if !rule.byday.is_empty() => {
            let d = &rule.byday[0];
            let index = match d.nth { Some(2) => "second", Some(3) => "third", Some(4) => "fourth", Some(-1) => "last", _ => "first" };
            json!({"type": "relativeMonthly", "interval": interval, "daysOfWeek": [day_long(&d.code).unwrap_or(weekday_of_first)], "index": index})
        }
        Freq::Monthly => json!({"type": "absoluteMonthly", "interval": interval, "dayOfMonth": rule.bymonthday.unwrap_or(i64::from(first.day()))}),
        Freq::Yearly => json!({"type": "absoluteYearly", "interval": interval, "month": first.month(), "dayOfMonth": first.day()}),
    };
    let range = if let Some(c) = rule.count {
        json!({"type": "numbered", "startDate": first.to_string(), "numberOfOccurrences": c})
    } else if let Some(u) = rule.until {
        json!({"type": "endDate", "startDate": first.to_string(), "endDate": u.to_string()})
    } else {
        json!({"type": "noEnd", "startDate": first.to_string()})
    };
    json!({"pattern": pattern, "range": range})
}

/// True only when Graph rejected `/calendar/getSchedule` because personal Microsoft accounts do
/// not support `getSchedule` (HTTP 400 or 403). Never swallows 429, 5xx, reconnect, or network errors.
pub(crate) fn is_personal_schedule_error(err: &str) -> bool {
    (err.ends_with("(HTTP 400)") || err.ends_with("(HTTP 403)"))
        && !err.contains("needs reconnecting")
        && !err.contains("didn't give oBot permission")
}

/// Busy blocks per person. Other people's free time works only for work or school accounts.
pub(crate) async fn busy(st: &Shared, a: &Account, who: &[String], from: i64, to: i64) -> Result<Vec<(String, Result<Vec<(i64, i64)>, String>)>, String> {
    let body = json!({
        "schedules": who,
        "availabilityViewInterval": 15,
        "startTime": {"dateTime": utc(from).trim_end_matches('Z'), "timeZone": "UTC"},
        "endTime": {"dateTime": utc(to).trim_end_matches('Z'), "timeZone": "UTC"},
    });
    match api(st, a, "POST", &format!("{BASE}/calendar/getSchedule"), &[UTC], Some(body)).await {
        Ok(v) => {
            let parsed: MsScheduleResponse = serde_json::from_value(v).map_err(|e| format!("Unreadable Outlook schedule answer: {e}"))?;
            Ok(parsed
                .value
                .into_iter()
                .map(|x| {
                    let id = x.schedule_id.trim().to_string();
                    if let Some(err) = x.error {
                        return (id, Err(err.message.trim().to_string()));
                    }
                    let b = x
                        .schedule_items
                        .into_iter()
                        .filter(|i| i.status.trim() != "free")
                        .filter_map(|i| {
                            let s1 = parse_graph_time(&i.start?.date_time)?;
                            let e1 = parse_graph_time(&i.end?.date_time)?;
                            (e1 > s1).then_some((s1, e1))
                        })
                        .collect();
                    (id, Ok(b))
                })
                .collect())
        }
        Err(e) if is_personal_schedule_error(&e) => {
            let events = list(st, a, "", from, to, "", 250).await?;
            let mine = events.iter().filter(|e| !e.cancelled && e.show_as != "free" && e.my_response != "no").map(|e| (e.start, e.end)).collect();
            let mut out = vec![(a.email.clone(), Ok(mine))];
            for w in who.iter().skip(1) {
                out.push((w.clone(), Err("personal Microsoft accounts can't see other people's free time".into())));
            }
            Ok(out)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rrule_maps_to_outlook_recurrence() {
        let first = NaiveDate::from_ymd_opt(2026, 11, 2).unwrap();
        let p = rrule_to_outlook(&RRule::parse(&["RRULE:FREQ=WEEKLY;BYDAY=MO,WE;UNTIL=20270101".into()]).unwrap(), first);
        assert_eq!(p["pattern"]["daysOfWeek"], json!(["monday", "wednesday"]));
        assert_eq!(p["range"]["endDate"], json!("2027-01-01"));
        let p = rrule_to_outlook(&RRule::parse(&["RRULE:FREQ=MONTHLY;BYDAY=2TU;COUNT=5".into()]).unwrap(), first);
        assert_eq!((p["pattern"]["type"].clone(), p["pattern"]["index"].clone(), p["range"]["numberOfOccurrences"].clone()), (json!("relativeMonthly"), json!("second"), json!(5)));
    }

    #[test]
    fn outlook_schedule_fallback_only_matches_personal_400_or_403() {
        assert!(is_personal_schedule_error("MailboxNotEnabledForRESTAPI (HTTP 400)"));
        assert!(is_personal_schedule_error("Access is denied (HTTP 403)"));
        assert!(!is_personal_schedule_error("Too Many Requests (HTTP 429)"));
        assert!(!is_personal_schedule_error("Internal Server Error (HTTP 500)"));
        assert!(!is_personal_schedule_error("Service Unavailable (HTTP 503)"));
        assert!(!is_personal_schedule_error("couldn't reach the service (dns failed)"));
        assert!(!is_personal_schedule_error("The Microsoft account a@b.com needs reconnecting (HTTP 400)"));
    }

    #[test]
    fn unparseable_outlook_timestamps_are_rejected_not_zeroed() {
        assert!(parse_graph_time("not-a-timestamp").is_none());
        assert!(parse_graph_time("").is_none());
        assert!(parse_graph_time("2026-11-05T14:00:00.0000000").is_some());
        let bad: MsEvent = serde_json::from_value(json!({
            "id": "e1", "subject": "Bad",
            "start": {"dateTime": "garbage"},
            "end": {"dateTime": "2026-11-05T15:00:00"}
        })).unwrap();
        assert!(parse_event(bad, "me@x.com").is_err());
    }
}
