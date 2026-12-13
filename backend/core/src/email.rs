//! Email tools for Bots (Gmail and Outlook): search, read, save attachments, draft/send,
//! reply, and organize (read/unread, star/flag, archive, Gmail labels, trash). Sending and
//! moving to the trash always show the user an Allow / Deny card first.

use std::path::Path;

use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE as B64URL, URL_SAFE_NO_PAD as B64URL_NOPAD};
use base64::Engine;
use futures_util::stream::{self, StreamExt};
use serde_json::{json, Value};

use crate::accounts::{api, choose, confirm, enc, fmt_ms, for_bot, services, Account};
use crate::db::Bot;
use crate::state::Shared;
use crate::util::{json_str, random_token, resolve_bot_path, truncate_chars, unique_path};

const CONCURRENCY: usize = 8;

pub fn tool_definitions() -> Vec<Value> {
    let account = json!({"type": "string", "description": "The account's email address (see list_accounts). Can be left out when you have only one account."});
    let to = json!({"type": "array", "items": {"type": "string"}});
    vec![
        json!({"name": "list_accounts", "description": "List the email/calendar accounts the user connected for you.",
               "inputSchema": {"type": "object", "properties": {}}}),
        json!({"name": "email_search", "description": "Search or list email (newest first). Google accounts use Gmail search syntax (from:ann is:unread newer_than:7d subject:invoice has:attachment in:inbox). Microsoft accounts use Outlook search words (from:ann subject:invoice, or plain words); leave query empty for the latest mail.",
               "inputSchema": {"type": "object", "properties": {"account": account, "query": {"type": "string"},
                   "max": {"type": "integer", "description": "1-25, default 10"}}}}),
        json!({"name": "email_read", "description": "Read one email: headers, the text of the message and its attachments (names and ids).",
               "inputSchema": {"type": "object", "properties": {"account": account, "id": {"type": "string", "description": "The email's id from email_search"}}, "required": ["id"]}}),
        json!({"name": "email_attachment", "description": "Save an email attachment into your working folder (then you can open it, or pass it on with send_file).",
               "inputSchema": {"type": "object", "properties": {"account": account, "id": {"type": "string", "description": "The email's id"},
                   "attachment_id": {"type": "string"}}, "required": ["id", "attachment_id"]}}),
        json!({"name": "email_send", "description": "Send an email, or reply to one (give reply_to = the email's id; the reply stays in the same conversation). The user sees the whole email on an Allow / Deny card and it's only sent if they allow it; this waits for their answer. Set draft:true to only save a draft in their mailbox (no card).",
               "inputSchema": {"type": "object", "properties": {"account": account, "to": to, "cc": to, "bcc": to,
                   "subject": {"type": "string", "description": "Can be left out when replying"},
                   "body": {"type": "string", "description": "Plain text, laid out the way a person writes an email, with real line breaks: the greeting on its own line, a blank line between paragraphs, and the sign-off and the name each on their own line. Never one long line."},
                   "reply_to": {"type": "string", "description": "Id of the email you're replying to"},
                   "attachments": {"type": "array", "items": {"type": "string"}, "description": "File paths (absolute or in your working folder)"},
                   "draft": {"type": "boolean"}}, "required": ["body"]}}),
        json!({"name": "email_update", "description": "Organize emails: mark read/unread, archive, star/flag, add or remove Gmail labels, or move to trash (trash asks the user first).",
               "inputSchema": {"type": "object", "properties": {"account": account, "ids": {"type": "array", "items": {"type": "string"}},
                   "read": {"type": "boolean"}, "archive": {"type": "boolean"}, "star": {"type": "boolean"}, "trash": {"type": "boolean"},
                   "add_labels": {"type": "array", "items": {"type": "string"}, "description": "Gmail only: label names"},
                   "remove_labels": {"type": "array", "items": {"type": "string"}, "description": "Gmail only: label names"}}, "required": ["ids"]}}),
    ]
}

/// Tools that may wait for the user's Allow / Deny.
pub fn waits_for_user(name: &str) -> bool {
    matches!(name, "email_send" | "email_update")
}

pub fn is_tool(name: &str) -> bool {
    name == "list_accounts" || name.starts_with("email_")
}

fn list(v: &Value, k: &str) -> Vec<String> {
    match v.get(k) {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
        Some(Value::String(t)) => t.split([',', ';']).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
        _ => vec![],
    }
}

fn flag(v: &Value, k: &str) -> Option<bool> {
    v.get(k).and_then(Value::as_bool)
}

pub async fn tool(st: &Shared, bot: &Bot, name: &str, args: &Value) -> Result<String, String> {
    let cfg = st.config.read().await.clone();
    if name == "list_accounts" {
        let mine = for_bot(&cfg, &bot.id);
        if mine.is_empty() {
            return Ok("No accounts are connected for you. The user can connect Gmail or Outlook in Settings › Connections.".into());
        }
        return Ok(mine
            .iter()
            .map(|a| format!("- {} · {}{}", a.email, services(a), if a.needs_reconnect { " · needs reconnecting" } else { "" }))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let acct = choose(&cfg, bot, args)?;
    let google = acct.provider == "google";
    match name {
        "email_search" => if google { gmail::search(st, &acct, args).await } else { outlook::search(st, &acct, args).await },
        "email_read" => if google { gmail::read(st, &acct, args).await } else { outlook::read(st, &acct, args).await },
        "email_attachment" => {
            let (fname, bytes) = if google { gmail::attachment(st, &acct, args).await? } else { outlook::attachment(st, &acct, args).await? };
            let dir = Path::new(&bot.workdir).join("attachments");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let path = unique_path(&dir, &fname);
            std::fs::write(&path, &bytes).map_err(|e| e.to_string())?;
            Ok(format!("Saved {} ({} KB) to {}", fname, bytes.len() / 1024 + 1, path.display()))
        }
        "email_send" => send(st, bot, &acct, args).await,
        "email_update" => update(st, bot, &acct, args).await,
        _ => Err(format!("unknown tool {name}")),
    }
}

/// One outgoing email, after checks.
pub struct Outgoing {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub body: String,
    pub reply_to: String,
    /// (file name, mime type, bytes)
    pub files: Vec<(String, String, Vec<u8>)>,
}

async fn send(st: &Shared, bot: &Bot, acct: &Account, args: &Value) -> Result<String, String> {
    let draft = flag(args, "draft").unwrap_or(false);
    let mut out = Outgoing {
        to: list(args, "to"),
        cc: list(args, "cc"),
        bcc: list(args, "bcc"),
        subject: json_str(args, "subject").to_string(),
        body: args.get("body").and_then(Value::as_str).unwrap_or("").to_string(),
        reply_to: json_str(args, "reply_to").to_string(),
        files: vec![],
    };
    for a in out.to.iter().chain(&out.cc).chain(&out.bcc) {
        if !a.contains('@') {
            return Err(format!("“{a}” isn't an email address"));
        }
    }
    if out.reply_to.is_empty() && out.to.is_empty() {
        return Err("Say who it's to (\"to\")".into());
    }
    if out.body.trim().is_empty() {
        return Err("The email has no text (\"body\")".into());
    }
    let mut total = 0usize;
    let workdir = Path::new(&bot.workdir);
    for p in list(args, "attachments") {
        let path = resolve_bot_path(workdir, &p);
        let bytes = std::fs::read(&path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
        total += bytes.len();
        let fname = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let mime = mime_guess::from_path(&path).first_or_octet_stream().essence_str().to_string();
        out.files.push((fname, mime, bytes));
    }
    if total > 20 * 1024 * 1024 {
        return Err("Attachments are too big (more than 20 MB together)".into());
    }
    // Replies: fill in the subject and who it goes to from the original.
    let google = acct.provider == "google";
    let original = if out.reply_to.is_empty() {
        None
    } else if google {
        Some(gmail::reply_info(st, acct, &out.reply_to).await?)
    } else {
        Some(outlook::reply_info(st, acct, &out.reply_to).await?)
    };
    if let Some(o) = &original {
        if out.subject.is_empty() {
            out.subject = if o.subject.to_lowercase().starts_with("re:") { o.subject.clone() } else { format!("Re: {}", o.subject) };
        }
        if out.to.is_empty() {
            out.to = vec![o.reply_address.clone()];
        }
    }
    let files: Vec<String> = out.files.iter().map(|f| f.0.clone()).collect();
    if !draft {
        let summary = format!("Send an email from {} to {}: “{}”", acct.email, out.to.join(", "), out.subject);
        let input = json!({
            "kind": "email", "account": acct.email, "to": out.to, "cc": out.cc, "bcc": out.bcc,
            "subject": out.subject, "body": truncate_chars(&out.body, 8000), "attachments": files,
            "reply_to_subject": original.as_ref().map(|o| o.subject.clone()),
        });
        if !confirm(st, bot, "email_send", &summary, input, "").await? {
            return Ok("The user said no, so the email was not sent.".into());
        }
    }
    let what = if google { gmail::send(st, acct, &out, original.as_ref(), draft).await? } else { outlook::send(st, acct, &out, draft).await? };
    Ok(if draft {
        format!("Saved a draft in {}'s mailbox ({what}). It wasn't sent.", acct.email)
    } else {
        format!("Sent “{}” to {}.", out.subject, out.to.join(", "))
    })
}

async fn update(st: &Shared, bot: &Bot, acct: &Account, args: &Value) -> Result<String, String> {
    let ids = list(args, "ids");
    if ids.is_empty() {
        return Err("Give the emails' ids (\"ids\")".into());
    }
    if ids.len() > 100 {
        return Err("At most 100 emails at once".into());
    }
    let trash = flag(args, "trash").unwrap_or(false);
    if trash {
        let summary = format!("Move {} to the trash in {}", if ids.len() == 1 { "1 email".to_string() } else { format!("{} emails", ids.len()) }, acct.email);
        let subjects = if acct.provider == "google" { gmail::subjects(st, acct, &ids).await } else { outlook::subjects(st, acct, &ids).await };
        if !confirm(st, bot, "email_update", &summary, json!({"kind": "email-trash", "account": acct.email, "subjects": subjects}), "").await? {
            return Ok("The user said no, so nothing was moved to the trash.".into());
        }
    }
    if acct.provider == "google" { gmail::update(st, acct, &ids, args).await } else { outlook::update(st, acct, &ids, args).await }
}

/// Rough plain text from an HTML email or calendar description.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    let b = html.as_bytes();
    while i < b.len() {
        if b[i] == b'<' {
            let rest = &lower[i..];
            for skip in ["<style", "<script", "<head"] {
                if rest.starts_with(skip) {
                    let close = format!("</{}", &skip[1..]);
                    if let Some(end) = rest.find(&close) {
                        i += end;
                        break;
                    }
                }
            }
            let rest = &lower[i..];
            if rest.starts_with("<br") || rest.starts_with("<p") || rest.starts_with("</p") || rest.starts_with("<div") || rest.starts_with("</div")
                || rest.starts_with("<tr") || rest.starts_with("<li") || rest.starts_with("<h")
            {
                out.push('\n');
            }
            match html[i..].find('>') {
                Some(e) => i += e + 1,
                None => break,
            }
        } else {
            let next = html[i..].find('<').map(|n| i + n).unwrap_or(b.len());
            out.push_str(&html[i..next]);
            i = next;
        }
    }
    let out = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace('\r', "");
    // Collapse runs of blank lines and spaces.
    let mut clean = String::new();
    let mut blank = 0;
    for line in out.lines() {
        let l = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if l.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        clean.push_str(&l);
        clean.push('\n');
    }
    clean.trim().to_string()
}

/// What a reply needs from the original email.
pub struct ReplyInfo {
    pub subject: String,
    pub reply_address: String,
    pub thread_id: String,
    pub message_id: String,
    pub references: String,
}

mod gmail {
    use super::*;

    const BASE: &str = "https://gmail.googleapis.com/gmail/v1/users/me";

    fn header(msg: &Value, name: &str) -> String {
        msg.pointer("/payload/headers")
            .and_then(Value::as_array)
            .and_then(|hs| hs.iter().find(|h| h.get("name").and_then(Value::as_str).is_some_and(|n| n.eq_ignore_ascii_case(name))))
            .and_then(|h| h.get("value").and_then(Value::as_str))
            .unwrap_or("")
            .to_string()
    }

    pub async fn search(st: &Shared, a: &Account, args: &Value) -> Result<String, String> {
        let max = args.get("max").and_then(Value::as_i64).unwrap_or(10).clamp(1, 25);
        let q = json_str(args, "query");
        let v = api(st, a, "GET", &format!("{BASE}/messages?maxResults={max}&q={}", enc(q)), &[], None).await?;
        let ids: Vec<String> = v
            .get("messages")
            .and_then(Value::as_array)
            .map(|m| m.iter().filter_map(|x| x.get("id")?.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        if ids.is_empty() {
            return Ok(format!("No emails found in {}{}.", a.email, if q.is_empty() { String::new() } else { format!(" for “{q}”") }));
        }
        let fetched: Vec<Result<(String, Value), String>> = stream::iter(ids.iter().cloned())
            .map(|id| async move {
                let url = format!("{BASE}/messages/{}?format=metadata&metadataHeaders=From&metadataHeaders=To&metadataHeaders=Subject&metadataHeaders=Date", enc(&id));
                let m = api(st, a, "GET", &url, &[], None).await?;
                Ok((id, m))
            })
            .buffered(CONCURRENCY)
            .collect()
            .await;
        let mut lines = vec![format!("{} email(s) in {} (newest first):", ids.len(), a.email)];
        for res in fetched {
            let (id, m) = res?;
            let unread = m.get("labelIds").and_then(Value::as_array).is_some_and(|l| l.iter().any(|x| x == "UNREAD"));
            let when = m.get("internalDate").and_then(Value::as_str).and_then(|d| d.parse::<i64>().ok()).map(fmt_ms).unwrap_or_default();
            lines.push(format!(
                "- id: {id} · {when} · From: {} · Subject: {}{}\n  {}",
                header(&m, "From"),
                header(&m, "Subject"),
                if unread { " · unread" } else { "" },
                truncate_chars(&json_str(&m, "snippet").replace("&#39;", "'").replace("&quot;", "\"").replace("&amp;", "&"), 200)
            ));
        }
        Ok(lines.join("\n"))
    }

    fn decode(data: &str) -> Vec<u8> {
        B64URL.decode(data.trim_end_matches('=').as_bytes()).or_else(|_| B64URL_NOPAD.decode(data.trim_end_matches('='))).unwrap_or_default()
    }

    /// One attachment of an email. Gmail gives an attachment a new `attachmentId` every time the
    /// email is fetched, so the id oBot shows the Bot is the stable MIME part number (`partId`).
    struct File {
        name: String,
        part_id: String,
        attachment_id: String,
        size: i64,
        inline: String,
    }

    fn walk(part: &Value, plain: &mut String, html: &mut String, files: &mut Vec<File>) {
        let mime = json_str(part, "mimeType");
        let fname = json_str(part, "filename");
        let body = part.get("body").cloned().unwrap_or(Value::Null);
        if !fname.is_empty() {
            files.push(File {
                name: fname.to_string(),
                part_id: json_str(part, "partId").to_string(),
                attachment_id: json_str(&body, "attachmentId").to_string(),
                size: body.get("size").and_then(Value::as_i64).unwrap_or(0),
                inline: json_str(&body, "data").to_string(),
            });
        } else if mime == "text/plain" && plain.is_empty() {
            *plain = String::from_utf8_lossy(&decode(json_str(&body, "data"))).into_owned();
        } else if mime == "text/html" && html.is_empty() {
            *html = String::from_utf8_lossy(&decode(json_str(&body, "data"))).into_owned();
        }
        if let Some(parts) = part.get("parts").and_then(Value::as_array) {
            for p in parts {
                walk(p, plain, html, files);
            }
        }
    }

    pub async fn read(st: &Shared, a: &Account, args: &Value) -> Result<String, String> {
        let id = json_str(args, "id");
        if id.is_empty() {
            return Err("Give the email's id".into());
        }
        let m = api(st, a, "GET", &format!("{BASE}/messages/{}?format=full", enc(id)), &[], None).await?;
        let (mut plain, mut html, mut files) = (String::new(), String::new(), vec![]);
        if let Some(p) = m.get("payload") {
            walk(p, &mut plain, &mut html, &mut files);
        }
        let text = if !plain.trim().is_empty() { plain } else { html_to_text(&html) };
        let mut out = format!(
            "From: {}\nTo: {}\n{}Date: {}\nSubject: {}\nThread: {}\n\n{}",
            header(&m, "From"),
            header(&m, "To"),
            match header(&m, "Cc") { c if c.is_empty() => String::new(), c => format!("Cc: {c}\n") },
            header(&m, "Date"),
            header(&m, "Subject"),
            json_str(&m, "threadId"),
            truncate_chars(text.trim(), 20_000)
        );
        if !files.is_empty() {
            out.push_str("\n\nAttachments (save one with email_attachment):\n");
            for f in files {
                out.push_str(&format!("- {} ({} KB) · attachment_id: {}\n", f.name, f.size / 1024 + 1, f.part_id));
            }
        }
        Ok(out)
    }

    pub async fn attachment(st: &Shared, a: &Account, args: &Value) -> Result<(String, Vec<u8>), String> {
        let (id, aid) = (json_str(args, "id"), json_str(args, "attachment_id"));
        let m = api(st, a, "GET", &format!("{BASE}/messages/{}?format=full", enc(id)), &[], None).await?;
        let (mut p, mut h, mut files) = (String::new(), String::new(), vec![]);
        if let Some(pl) = m.get("payload") {
            walk(pl, &mut p, &mut h, &mut files);
        }
        let f = files
            .into_iter()
            .find(|f| f.part_id == aid || f.attachment_id == aid)
            .ok_or("That email has no attachment with this id (use the attachment_id email_read shows)")?;
        if f.attachment_id.is_empty() {
            return Ok((f.name, decode(&f.inline)));
        }
        let v = api(st, a, "GET", &format!("{BASE}/messages/{}/attachments/{}", enc(id), enc(&f.attachment_id)), &[], None).await?;
        Ok((f.name, decode(json_str(&v, "data"))))
    }

    pub async fn reply_info(st: &Shared, a: &Account, id: &str) -> Result<ReplyInfo, String> {
        let m = api(
            st, a, "GET",
            &format!("{BASE}/messages/{}?format=metadata&metadataHeaders=Subject&metadataHeaders=From&metadataHeaders=Reply-To&metadataHeaders=Message-ID&metadataHeaders=References", enc(id)),
            &[], None,
        )
        .await
        .map_err(|e| format!("Couldn't find the email you're replying to: {e}"))?;
        let reply = match header(&m, "Reply-To") { r if r.is_empty() => header(&m, "From"), r => r };
        let mid = header(&m, "Message-ID");
        let refs = header(&m, "References");
        Ok(ReplyInfo {
            subject: header(&m, "Subject"),
            reply_address: reply,
            thread_id: json_str(&m, "threadId").to_string(),
            references: if refs.is_empty() { mid.clone() } else { format!("{refs} {mid}") },
            message_id: mid,
        })
    }

    pub async fn send(st: &Shared, a: &Account, o: &Outgoing, orig: Option<&ReplyInfo>, draft: bool) -> Result<String, String> {
        let raw = B64URL.encode(super::mime(&a.email, &a.name, o, orig));
        let mut msg = json!({ "raw": raw });
        if let Some(r) = orig {
            msg["threadId"] = json!(r.thread_id);
        }
        if draft {
            let v = api(st, a, "POST", &format!("{BASE}/drafts"), &[], Some(json!({ "message": msg }))).await?;
            Ok(format!("draft id {}", json_str(&v, "id")))
        } else {
            let v = api(st, a, "POST", &format!("{BASE}/messages/send"), &[], Some(msg)).await?;
            Ok(format!("id {}", json_str(&v, "id")))
        }
    }

    pub async fn subjects(st: &Shared, a: &Account, ids: &[String]) -> Vec<String> {
        let mut out: Vec<String> = stream::iter(ids.iter().take(10).cloned())
            .map(|id| async move {
                api(st, a, "GET", &format!("{BASE}/messages/{}?format=metadata&metadataHeaders=Subject&metadataHeaders=From", enc(&id)), &[], None)
                    .await
                    .ok()
                    .map(|m| format!("{} · {}", header(&m, "From"), header(&m, "Subject")))
            })
            .buffered(CONCURRENCY)
            .filter_map(|x| async move { x })
            .collect()
            .await;
        if ids.len() > 10 {
            out.push(format!("…and {} more", ids.len() - 10));
        }
        out
    }

    pub(super) fn build_batch_modify(args: &Value) -> (Vec<String>, Vec<String>, Vec<&'static str>) {
        let mut add: Vec<String> = vec![];
        let mut remove: Vec<String> = vec![];
        let mut done = vec![];
        match flag(args, "read") {
            Some(true) => { remove.push("UNREAD".into()); done.push("marked read"); }
            Some(false) => { add.push("UNREAD".into()); done.push("marked unread"); }
            None => {}
        }
        match flag(args, "star") {
            Some(true) => { add.push("STARRED".into()); done.push("starred"); }
            Some(false) => { remove.push("STARRED".into()); done.push("unstarred"); }
            None => {}
        }
        if flag(args, "archive") == Some(true) {
            remove.push("INBOX".into());
            done.push("archived");
        }
        if flag(args, "trash") == Some(true) {
            add.push("TRASH".into());
            if !remove.iter().any(|l| l == "INBOX") {
                remove.push("INBOX".into());
            }
            done.push("moved to the trash");
        }
        (add, remove, done)
    }

    pub async fn update(st: &Shared, a: &Account, ids: &[String], args: &Value) -> Result<String, String> {
        let (mut add, mut remove, mut done) = build_batch_modify(args);
        let (want_add, want_remove) = (list(args, "add_labels"), list(args, "remove_labels"));
        if !want_add.is_empty() || !want_remove.is_empty() {
            let v = api(st, a, "GET", &format!("{BASE}/labels"), &[], None).await?;
            let labels: Vec<(String, String)> = v
                .get("labels")
                .and_then(Value::as_array)
                .map(|l| l.iter().map(|x| (json_str(x, "name").to_string(), json_str(x, "id").to_string())).collect())
                .unwrap_or_default();
            let find = |n: &str| labels.iter().find(|l| l.0.eq_ignore_ascii_case(n)).map(|l| l.1.clone());
            for n in &want_add {
                let id = match find(n) {
                    Some(id) => id,
                    None => {
                        let v = api(st, a, "POST", &format!("{BASE}/labels"), &[], Some(json!({"name": n}))).await?;
                        json_str(&v, "id").to_string()
                    }
                };
                add.push(id);
            }
            for n in &want_remove {
                remove.push(find(n).ok_or_else(|| format!("There's no label called “{n}”"))?);
            }
            done.push("labels changed");
        }
        if done.is_empty() {
            return Err("Say what to change (read, archive, star, trash, add_labels or remove_labels)".into());
        }
        if !add.is_empty() || !remove.is_empty() {
            api(st, a, "POST", &format!("{BASE}/messages/batchModify"), &[], Some(json!({"ids": ids, "addLabelIds": add, "removeLabelIds": remove}))).await?;
        }
        Ok(format!("{} email(s) {}.", ids.len(), done.join(", ")))
    }
}

mod outlook {
    use super::*;

    const BASE: &str = "https://graph.microsoft.com/v1.0/me";

    fn addr(v: &Value) -> String {
        let n = v.pointer("/emailAddress/name").and_then(Value::as_str).unwrap_or("");
        let a = v.pointer("/emailAddress/address").and_then(Value::as_str).unwrap_or("");
        if n.is_empty() || n == a { a.to_string() } else { format!("{n} <{a}>") }
    }

    fn addrs(v: &Value, k: &str) -> String {
        v.get(k).and_then(Value::as_array).map(|l| l.iter().map(addr).collect::<Vec<_>>().join(", ")).unwrap_or_default()
    }

    fn recips(list: &[String]) -> Value {
        json!(list.iter().map(|a| json!({"emailAddress": {"address": bare(a)}})).collect::<Vec<_>>())
    }

    /// "Ann <ann@x.com>" -> "ann@x.com"
    fn bare(a: &str) -> String {
        match (a.find('<'), a.rfind('>')) {
            (Some(i), Some(j)) if j > i => a[i + 1..j].trim().to_string(),
            _ => a.trim().to_string(),
        }
    }

    pub async fn search(st: &Shared, a: &Account, args: &Value) -> Result<String, String> {
        let max = args.get("max").and_then(Value::as_i64).unwrap_or(10).clamp(1, 25);
        let q = json_str(args, "query");
        let select = "id,subject,from,receivedDateTime,bodyPreview,isRead,hasAttachments";
        let url = if q.is_empty() {
            format!("{BASE}/messages?$top={max}&$select={select}&$orderby=receivedDateTime%20desc")
        } else {
            format!("{BASE}/messages?$top={max}&$select={select}&$search={}", enc(&format!("\"{}\"", q.replace('"', ""))))
        };
        let v = api(st, a, "GET", &url, &[], None).await?;
        let items = v.get("value").and_then(Value::as_array).cloned().unwrap_or_default();
        if items.is_empty() {
            return Ok(format!("No emails found in {}{}.", a.email, if q.is_empty() { String::new() } else { format!(" for “{q}”") }));
        }
        let mut lines = vec![format!("{} email(s) in {}:", items.len(), a.email)];
        for m in items {
            let when = chrono::DateTime::parse_from_rfc3339(json_str(&m, "receivedDateTime")).map(|d| fmt_ms(d.timestamp_millis())).unwrap_or_default();
            lines.push(format!(
                "- id: {} · {when} · From: {} · Subject: {}{}{}\n  {}",
                json_str(&m, "id"),
                m.get("from").map(addr).unwrap_or_default(),
                json_str(&m, "subject"),
                if m.get("isRead").and_then(Value::as_bool) == Some(false) { " · unread" } else { "" },
                if m.get("hasAttachments").and_then(Value::as_bool) == Some(true) { " · has attachments" } else { "" },
                truncate_chars(json_str(&m, "bodyPreview"), 200)
            ));
        }
        Ok(lines.join("\n"))
    }

    pub async fn read(st: &Shared, a: &Account, args: &Value) -> Result<String, String> {
        let id = json_str(args, "id");
        if id.is_empty() {
            return Err("Give the email's id".into());
        }
        let m = api(
            st, a, "GET",
            &format!("{BASE}/messages/{}?$select=subject,from,toRecipients,ccRecipients,receivedDateTime,body,hasAttachments,conversationId", enc(id)),
            &[("Prefer", "outlook.body-content-type=\"text\"")], None,
        )
        .await?;
        let mut out = format!(
            "From: {}\nTo: {}\n{}Date: {}\nSubject: {}\n\n{}",
            m.get("from").map(addr).unwrap_or_default(),
            addrs(&m, "toRecipients"),
            match addrs(&m, "ccRecipients") { c if c.is_empty() => String::new(), c => format!("Cc: {c}\n") },
            json_str(&m, "receivedDateTime"),
            json_str(&m, "subject"),
            truncate_chars(m.pointer("/body/content").and_then(Value::as_str).unwrap_or("").trim(), 20_000)
        );
        if m.get("hasAttachments").and_then(Value::as_bool) == Some(true) {
            let v = api(st, a, "GET", &format!("{BASE}/messages/{}/attachments?$select=id,name,size", enc(id)), &[], None).await?;
            out.push_str("\n\nAttachments (save one with email_attachment):\n");
            for f in v.get("value").and_then(Value::as_array).cloned().unwrap_or_default() {
                out.push_str(&format!("- {} ({} KB) · attachment_id: {}\n", json_str(&f, "name"), f.get("size").and_then(Value::as_i64).unwrap_or(0) / 1024 + 1, json_str(&f, "id")));
            }
        }
        Ok(out)
    }

    pub async fn attachment(st: &Shared, a: &Account, args: &Value) -> Result<(String, Vec<u8>), String> {
        let (id, aid) = (json_str(args, "id"), json_str(args, "attachment_id"));
        let v = api(st, a, "GET", &format!("{BASE}/messages/{}/attachments/{}", enc(id), enc(aid)), &[], None).await?;
        let bytes = B64.decode(json_str(&v, "contentBytes")).map_err(|_| "That attachment can't be downloaded (it may be a linked file or an attached email)".to_string())?;
        Ok((json_str(&v, "name").to_string(), bytes))
    }

    pub async fn reply_info(st: &Shared, a: &Account, id: &str) -> Result<ReplyInfo, String> {
        let m = api(st, a, "GET", &format!("{BASE}/messages/{}?$select=subject,from,replyTo,conversationId", enc(id)), &[], None)
            .await
            .map_err(|e| format!("Couldn't find the email you're replying to: {e}"))?;
        let reply = m.get("replyTo").and_then(Value::as_array).and_then(|l| l.first()).map(addr).unwrap_or_else(|| m.get("from").map(addr).unwrap_or_default());
        Ok(ReplyInfo { subject: json_str(&m, "subject").to_string(), reply_address: reply, thread_id: json_str(&m, "conversationId").to_string(), message_id: id.to_string(), references: String::new() })
    }

    pub async fn send(st: &Shared, a: &Account, o: &Outgoing, draft: bool) -> Result<String, String> {
        let body = json!({"contentType": "Text", "content": o.body});
        // Make a draft first (a reply keeps the conversation and quotes the original), then send it.
        let d = if o.reply_to.is_empty() {
            api(st, a, "POST", &format!("{BASE}/messages"), &[], Some(json!({
                "subject": o.subject, "body": body, "toRecipients": recips(&o.to), "ccRecipients": recips(&o.cc), "bccRecipients": recips(&o.bcc),
            }))).await?
        } else {
            let d = api(st, a, "POST", &format!("{BASE}/messages/{}/createReply", enc(&o.reply_to)), &[], Some(json!({"comment": o.body}))).await?;
            let mut patch = json!({"toRecipients": recips(&o.to), "subject": o.subject});
            if !o.cc.is_empty() { patch["ccRecipients"] = recips(&o.cc); }
            if !o.bcc.is_empty() { patch["bccRecipients"] = recips(&o.bcc); }
            api(st, a, "PATCH", &format!("{BASE}/messages/{}", enc(json_str(&d, "id"))), &[], Some(patch)).await?;
            d
        };
        let did = json_str(&d, "id").to_string();
        for (name, mime, bytes) in &o.files {
            api(st, a, "POST", &format!("{BASE}/messages/{}/attachments", enc(&did)), &[], Some(json!({
                "@odata.type": "#microsoft.graph.fileAttachment", "name": name, "contentType": mime, "contentBytes": B64.encode(bytes),
            }))).await?;
        }
        if !draft {
            api(st, a, "POST", &format!("{BASE}/messages/{}/send", enc(&did)), &[], None).await?;
        }
        Ok(format!("id {did}"))
    }

    pub async fn subjects(st: &Shared, a: &Account, ids: &[String]) -> Vec<String> {
        let mut out: Vec<String> = stream::iter(ids.iter().take(10).cloned())
            .map(|id| async move {
                api(st, a, "GET", &format!("{BASE}/messages/{}?$select=subject,from", enc(&id)), &[], None)
                    .await
                    .ok()
                    .map(|m| format!("{} · {}", m.get("from").map(addr).unwrap_or_default(), json_str(&m, "subject")))
            })
            .buffered(CONCURRENCY)
            .filter_map(|x| async move { x })
            .collect()
            .await;
        if ids.len() > 10 {
            out.push(format!("…and {} more", ids.len() - 10));
        }
        out
    }

    pub async fn update(st: &Shared, a: &Account, ids: &[String], args: &Value) -> Result<String, String> {
        if !list(args, "add_labels").is_empty() || !list(args, "remove_labels").is_empty() {
            return Err("Labels are a Gmail feature; Outlook accounts can be marked read, flagged (star), archived or trashed".into());
        }
        let mut patch = json!({});
        let mut done = vec![];
        if let Some(r) = flag(args, "read") {
            patch["isRead"] = json!(r);
            done.push(if r { "marked read" } else { "marked unread" });
        }
        if let Some(f) = flag(args, "star") {
            patch["flag"] = json!({"flagStatus": if f { "flagged" } else { "notFlagged" }});
            done.push(if f { "flagged" } else { "unflagged" });
        }
        let dest = if flag(args, "trash") == Some(true) { Some("deleteditems") } else if flag(args, "archive") == Some(true) { Some("archive") } else { None };
        if dest == Some("deleteditems") { done.push("moved to the trash"); } else if dest.is_some() { done.push("archived"); }
        if done.is_empty() {
            return Err("Say what to change (read, archive, star or trash)".into());
        }
        let has_patch = patch.as_object().is_some_and(|o| !o.is_empty());
        let results: Vec<Result<(), String>> = stream::iter(ids.iter().cloned())
            .map(|id| {
                let patch = patch.clone();
                async move {
                    if has_patch {
                        api(st, a, "PATCH", &format!("{BASE}/messages/{}", enc(&id)), &[], Some(patch)).await?;
                    }
                    if let Some(d) = dest {
                        api(st, a, "POST", &format!("{BASE}/messages/{}/move", enc(&id)), &[], Some(json!({"destinationId": d}))).await?;
                    }
                    Ok(())
                }
            })
            .buffered(CONCURRENCY)
            .collect()
            .await;
        let succeeded = results.iter().filter(|r| r.is_ok()).count();
        let first_err = results.into_iter().find_map(Result::err);
        let failed = ids.len() - succeeded;
        match (succeeded, first_err) {
            (0, Some(e)) => Err(e),
            (n, Some(e)) => Ok(format!("{n} email(s) {}; {failed} failed ({e}).", done.join(", "))),
            (n, None) => Ok(format!("{n} email(s) {}.", done.join(", "))),
        }
    }
}

/// An RFC 5322 email (for Gmail), with attachments when there are any.
fn mime(from_addr: &str, from_name: &str, o: &Outgoing, orig: Option<&ReplyInfo>) -> String {
    fn word(s: &str) -> String {
        if s.is_ascii() && !s.contains(['\r', '\n']) { s.to_string() } else { format!("=?UTF-8?B?{}?=", B64.encode(s.as_bytes())) }
    }
    fn wrap(b64: &str) -> String {
        b64.as_bytes().chunks(76).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("\r\n")
    }
    let clean = |s: &str| s.replace(['\r', '\n'], " ");
    let mut h = String::new();
    h.push_str(&if from_name.is_empty() { format!("From: {from_addr}\r\n") } else { format!("From: {} <{from_addr}>\r\n", word(from_name)) });
    h.push_str(&format!("To: {}\r\n", clean(&o.to.join(", "))));
    if !o.cc.is_empty() {
        h.push_str(&format!("Cc: {}\r\n", clean(&o.cc.join(", "))));
    }
    if !o.bcc.is_empty() {
        h.push_str(&format!("Bcc: {}\r\n", clean(&o.bcc.join(", "))));
    }
    h.push_str(&format!("Subject: {}\r\n", word(&clean(&o.subject))));
    if let Some(r) = orig {
        if !r.message_id.is_empty() {
            h.push_str(&format!("In-Reply-To: {}\r\nReferences: {}\r\n", clean(&r.message_id), clean(&r.references)));
        }
    }
    h.push_str("MIME-Version: 1.0\r\n");
    let text = wrap(&B64.encode(o.body.replace("\r\n", "\n").replace('\n', "\r\n").as_bytes()));
    if o.files.is_empty() {
        h.push_str("Content-Type: text/plain; charset=\"UTF-8\"\r\nContent-Transfer-Encoding: base64\r\n\r\n");
        h.push_str(&text);
        return h;
    }
    let boundary = format!("oBot-{}", random_token(24));
    h.push_str(&format!("Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n"));
    h.push_str(&format!("--{boundary}\r\nContent-Type: text/plain; charset=\"UTF-8\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{text}\r\n"));
    for (name, mime, bytes) in &o.files {
        let n = word(name).replace('"', "");
        h.push_str(&format!(
            "--{boundary}\r\nContent-Type: {mime}; name=\"{n}\"\r\nContent-Disposition: attachment; filename=\"{n}\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
            wrap(&B64.encode(bytes))
        ));
    }
    h.push_str(&format!("--{boundary}--\r\n"));
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_text() {
        let t = html_to_text("<html><head><style>p{color:red}</style></head><body><p>Hi&nbsp;Ann,</p><div>See <b>you</b> &amp; Bob</div><script>x()</script></body></html>");
        assert_eq!(t, "Hi Ann,\n\nSee you & Bob");
    }

    #[test]
    fn mime_message() {
        let o = Outgoing { to: vec!["a@x.com".into()], cc: vec![], bcc: vec![], subject: "Héllo".into(), body: "Line1\nLine2".into(), reply_to: String::new(), files: vec![("r.txt".into(), "text/plain".into(), b"hi".to_vec())] };
        let m = mime("me@x.com", "Me", &o, None);
        assert!(m.contains("Subject: =?UTF-8?B?"));
        assert!(m.contains("multipart/mixed"));
        assert!(m.contains("filename=\"r.txt\""));
        assert!(m.contains(&B64.encode("Line1\r\nLine2")));
    }

    #[test]
    fn gmail_trash_folds_into_batch_modify() {
        let (add, remove, done) = gmail::build_batch_modify(&json!({"read": true, "trash": true}));
        assert!(add.contains(&"TRASH".to_string()));
        assert!(remove.contains(&"UNREAD".to_string()));
        assert!(remove.contains(&"INBOX".to_string()));
        assert!(done.contains(&"moved to the trash"));
    }
}
