//! Connected accounts (Settings › Connections): Google (Gmail, Google Calendar, Google Drive) and Microsoft
//! (Outlook mail + Outlook calendar). You sign in once; oBot keeps the account's refresh token
//! (encrypted, see vault.rs) and gets fresh access tokens by itself, so you don't sign in again.
//!
//! Sign-in uses OAuth with PKCE and a loopback address (http://127.0.0.1:<port>/oauth/callback) on
//! the device whose browser you sign in with. When the app is connected to another computer, the
//! app's own local server receives the sign-in and passes it to that computer (`callback`).
//!
//! Bots use the accounts through oBot tools (email_* in email.rs, calendar_* in calendar.rs, drive_* in drive.rs).

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL_NOPAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::db::Bot;
use crate::state::Shared;
use crate::util::{bot_allowed, http_agent, http_agent_with_timeout, json_str, new_id, now_ms, random_token, truncate_chars};

// ------------------------------------------------------------------ settings

/// One connected account, saved in config.json.
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Account {
    pub id: String,
    /// "google" | "microsoft"
    pub provider: String,
    pub email: String,
    /// The person's name on the account.
    pub name: String,
    /// Saved encrypted (see vault.rs). Never sent to the app or to Bots.
    #[serde(with = "crate::vault::sealed")]
    pub refresh_token: String,
    /// Which Bots may use it (their ids). None = every Bot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bots: Option<Vec<String>>,
    pub added_at: i64,
    /// Last time oBot got a fresh token for it (used to keep it connected).
    pub last_refresh: i64,
    /// Google or Microsoft stopped accepting the saved sign-in (password change, access removed…).
    pub needs_reconnect: bool,
    /// What the account allowed, as Google / Microsoft reported it (space-separated). Filled in at
    /// sign-in and on every token refresh; empty for accounts saved before oBot kept it.
    pub scopes: String,
}

/// The OAuth apps oBot signs in with. Built in at compile time (CI secrets); config.json can
/// override them (`oauth` section), which is handy for development.
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct OAuthApps {
    pub google_client_id: String,
    /// Google requires it for desktop apps even though it can't be kept secret in an app.
    #[serde(with = "crate::vault::sealed")]
    pub google_client_secret: String,
    pub microsoft_client_id: String,
    /// GitHub OAuth app with Device Flow turned on (see github.rs). Not a secret.
    pub github_client_id: String,
}

impl OAuthApps {
    fn google(&self) -> Option<(String, String)> {
        let id = pick(&self.google_client_id, option_env!("OBOT_GOOGLE_CLIENT_ID"));
        let secret = pick(&self.google_client_secret, option_env!("OBOT_GOOGLE_CLIENT_SECRET"));
        (!id.is_empty() && !secret.is_empty()).then_some((id, secret))
    }
    fn microsoft(&self) -> Option<String> {
        let id = pick(&self.microsoft_client_id, option_env!("OBOT_MICROSOFT_CLIENT_ID"));
        (!id.is_empty()).then_some(id)
    }
    pub fn github(&self) -> Option<String> {
        let id = pick(&self.github_client_id, option_env!("OBOT_GITHUB_CLIENT_ID"));
        (!id.is_empty()).then_some(id)
    }
    /// Which providers can be connected with this build.
    pub fn ready(&self) -> Value {
        json!({ "google": self.google().is_some(), "microsoft": self.microsoft().is_some(), "github": self.github().is_some() })
    }
}

fn pick(configured: &str, built_in: Option<&str>) -> String {
    let c = configured.trim();
    if !c.is_empty() { c.to_string() } else { built_in.unwrap_or("").trim().to_string() }
}

/// What the app sees about an account (no tokens).
pub fn view(a: &Account) -> Value {
    json!({
        "id": a.id, "provider": a.provider, "email": a.email, "name": a.name, "bots": a.bots,
        "added_at": a.added_at, "needs_reconnect": a.needs_reconnect,
        "services": services(a), "drive": has_drive(a), "missing": missing(a),
    })
}

/// Features this account hasn't allowed yet (it was connected before they were added). The user
/// signs in again ("Update permissions") to allow them.
pub fn missing(a: &Account) -> Vec<&'static str> {
    let mut m = vec![];
    if a.provider == "google" && !has_drive(a) { m.push("Google Drive"); }
    if !crate::calendar::has_all_scopes(a) { m.push("other calendars and free time"); }
    m
}

/// Did this Google account allow Google Drive? (Accounts connected before Drive was added didn't.)
pub fn has_drive(a: &Account) -> bool {
    a.provider == "google" && a.scopes.split_whitespace().any(|x| x == DRIVE_SCOPE)
}

pub(crate) fn services(a: &Account) -> &'static str {
    match (a.provider.as_str(), has_drive(a)) {
        ("google", true) => "Gmail, Google Calendar and Google Drive",
        ("google", false) => "Gmail and Google Calendar",
        _ => "Outlook mail and calendar",
    }
}

fn provider_label(provider: &str) -> &'static str {
    if provider == "google" { "Google" } else { "Microsoft" }
}

/// May this Bot use this account?
pub fn allowed(a: &Account, bot_id: &str) -> bool {
    bot_allowed(&a.bots, bot_id)
}

pub fn for_bot<'a>(cfg: &'a Config, bot_id: &str) -> Vec<&'a Account> {
    cfg.accounts.iter().filter(|a| allowed(a, bot_id)).collect()
}

/// The part of a Bot's instructions about its accounts.
pub fn persona(cfg: &Config, bot_id: &str) -> String {
    let mine = for_bot(cfg, bot_id);
    if mine.is_empty() {
        return "\nNo email or calendar accounts are connected for you. If the user wants help with their email or \
                calendar, tell them they can connect Gmail or Outlook in Settings › Connections (and pick you there).\n"
            .into();
    }
    let mut s = String::from(
        "\nAccounts connected for you (email_* and calendar_* tools; pass the address as \"account\"). Sending, \
         inviting, replying to invitations and deleting show the user a card first, so call those tools when the \
         user asked for it.\n",
    );
    let mut fixable = false;
    for a in &mine {
        let status = if a.needs_reconnect {
            fixable = true;
            " (needs reconnecting)".to_string()
        } else if !missing(a).is_empty() {
            fixable = true;
            format!(" (not allowed yet: {})", missing(a).join(", "))
        } else {
            String::new()
        };
        s.push_str(&format!("- {} ({}){status}\n", a.email, services(a)));
    }
    if fixable {
        s.push_str("The user fixes what isn't allowed yet in Settings › Connections (Reconnect or Update permissions).\n");
    }
    if mine.iter().any(|a| has_drive(a)) {
        s.push_str(
            "Google Drive: drive_* tools. With Google Drive for desktop, My Drive also shows up on the user's computer, \
             so putting files in the right Drive folder gets them there.\n",
        );
    }
    s
}

// ------------------------------------------------------------------ signing in

const GOOGLE_AUTH: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_SCOPES: &str = "openid email profile https://www.googleapis.com/auth/gmail.modify \
     https://www.googleapis.com/auth/calendar.events https://www.googleapis.com/auth/calendar.calendarlist.readonly \
     https://www.googleapis.com/auth/calendar.events.freebusy https://www.googleapis.com/auth/drive";
/// Full Drive access: Bots work with files the user already has (and ones shared with them).
const DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive";
const MS_AUTH: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";
const MS_TOKEN: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/token";
const MS_SCOPES: &str = "offline_access openid email profile User.Read Mail.ReadWrite Mail.Send Calendars.ReadWrite";

struct Pending {
    provider: String,
    verifier: String,
    redirect: String,
    created: i64,
    /// Reconnecting this account (keep its id and Bot choices).
    reconnect: Option<String>,
}

static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Pooled HTTP agent with a longer transfer timeout for Drive downloads/uploads.
static RAW_AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| http_agent_with_timeout(Duration::from_secs(10), Duration::from_secs(300)));

/// Percent-encode one URL component.
pub fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Only addresses on the signing-in device itself are accepted as the place to return to.
fn loopback_redirect(r: &str) -> Option<String> {
    let (host_port, path) = r.strip_prefix("http://")?.split_once('/')?;
    if path != "oauth/callback" { return None; }
    let (host, port) = host_port.rsplit_once(':')?;
    port.parse::<u16>().ok()?;
    matches!(host, "127.0.0.1" | "localhost" | "[::1]").then(|| r.to_string())
}

/// Start signing in: returns the Google / Microsoft page to open in the browser.
pub fn start_login(cfg: &Config, provider: &str, redirect: &str, reconnect: Option<String>) -> Result<String, String> {
    let redirect = loopback_redirect(redirect).ok_or("The sign-in has to come back to this device (http://127.0.0.1:<port>/oauth/callback)")?;
    let verifier = random_token(64);
    let challenge = B64URL_NOPAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_token(32);
    let hint = reconnect
        .as_ref()
        .and_then(|id| cfg.accounts.iter().find(|a| &a.id == id))
        .map(|a| a.email.clone())
        .unwrap_or_default();
    let (url, redirect) = match provider {
        "google" => {
            let (id, _) = cfg.oauth.google().ok_or("Google sign-in isn't set up in this version of oBot yet")?;
            let mut u = format!(
                "{GOOGLE_AUTH}?client_id={}&redirect_uri={}&response_type=code&scope={}&state={state}&code_challenge={challenge}\
                 &code_challenge_method=S256&access_type=offline&prompt=consent",
                enc(&id), enc(&redirect), enc(GOOGLE_SCOPES)
            );
            if !hint.is_empty() {
                u.push_str(&format!("&login_hint={}", enc(&hint)));
            }
            (u, redirect)
        }
        "microsoft" => {
            let id = cfg.oauth.microsoft().ok_or("Microsoft sign-in isn't set up in this version of oBot yet")?;
            // Microsoft lets desktop apps use any port on http://localhost.
            let redirect = redirect.replacen("http://127.0.0.1:", "http://localhost:", 1).replacen("http://[::1]:", "http://localhost:", 1);
            let mut u = format!(
                "{MS_AUTH}?client_id={}&redirect_uri={}&response_type=code&response_mode=query&scope={}&state={state}\
                 &code_challenge={challenge}&code_challenge_method=S256&prompt=select_account",
                enc(&id), enc(&redirect), enc(MS_SCOPES)
            );
            if !hint.is_empty() {
                u.push_str(&format!("&login_hint={}", enc(&hint)));
            }
            (u, redirect)
        }
        _ => return Err("Pick Google or Microsoft".into()),
    };
    let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let now = now_ms();
    p.retain(|_, v| now - v.created < 15 * 60_000);
    p.insert(state, Pending { provider: provider.into(), verifier, redirect, created: now, reconnect });
    Ok(url)
}

/// Is this sign-in waiting on this server?
pub fn is_pending(state: &str) -> bool {
    PENDING.lock().map(|p| p.contains_key(state)).unwrap_or(false)
}

#[derive(Debug)]
enum HttpErr {
    Status(u16, String),
    Net(String),
}

impl HttpErr {
    fn message(&self) -> String {
        match self {
            HttpErr::Net(e) => format!("couldn't reach the service ({e})"),
            HttpErr::Status(code, body) => {
                let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                let msg = v
                    .pointer("/error/message")
                    .or_else(|| v.get("error_description"))
                    .or_else(|| v.get("error"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| truncate_chars(body.trim(), 300));
                format!("{msg} (HTTP {code})")
            }
        }
    }
}

fn read_body(resp: ureq::Response) -> Result<Value, HttpErr> {
    let text = resp.into_string().map_err(|e| HttpErr::Net(e.to_string()))?;
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|e| HttpErr::Net(format!("unreadable answer: {e}")))
}

/// Run a request, trying again (up to 3 times) when the connection couldn't be opened. Nothing was
/// sent in that case, so it's safe even for sending email or using a one-time sign-in code.
fn with_retry<T>(
    make: impl Fn() -> Result<ureq::Response, Box<ureq::Error>>,
    parse: impl FnOnce(ureq::Response) -> Result<T, HttpErr>,
) -> Result<T, HttpErr> {
    let mut attempt = 0;
    loop {
        match make() {
            Ok(r) => return parse(r),
            Err(e) => match *e {
                ureq::Error::Status(code, r) => return Err(HttpErr::Status(code, r.into_string().unwrap_or_default())),
                ureq::Error::Transport(t) if attempt < 2 && matches!(t.kind(), ureq::ErrorKind::ConnectionFailed | ureq::ErrorKind::Dns) => {
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(700 * attempt));
                }
                other => return Err(HttpErr::Net(other.to_string())),
            },
        }
    }
}

fn post_form(url: &str, form: &[(&str, &str)]) -> Result<Value, HttpErr> {
    with_retry(|| http_agent().post(url).send_form(form).map_err(Box::new), read_body)
}

/// One API call with an access token. `body` is JSON unless it's None.
fn http(method: &str, url: &str, token: &str, headers: &[(&str, &str)], body: Option<&Value>) -> Result<Value, HttpErr> {
    with_retry(
        || {
            let mut req = http_agent().request(method, url).set("Authorization", &format!("Bearer {token}"));
            for (k, v) in headers {
                req = req.set(k, v);
            }
            match body {
                Some(b) => req.send_json(b.clone()),
                None => req.call(),
            }
            .map_err(Box::new)
        },
        read_body,
    )
}

/// Finish signing in with the code Google / Microsoft sent back. Returns the account's address.
pub async fn finish_login(st: &Shared, state: &str, code: &str) -> Result<String, String> {
    let p = PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(state)
        .ok_or("This sign-in expired or was already used. Start again from Settings › Connections.")?;
    if now_ms() - p.created > 15 * 60_000 {
        return Err("This sign-in took too long. Start again from Settings › Connections.".into());
    }
    let apps = st.config.read().await.oauth.clone();
    let provider = p.provider.clone();
    let code = code.to_string();
    let (refresh, access, expires_in, scopes) = tokio::task::spawn_blocking(move || -> Result<(String, String, i64, String), String> {
        let v = match provider.as_str() {
            "google" => {
                let (id, secret) = apps.google().ok_or("Google sign-in isn't set up")?;
                post_form(GOOGLE_TOKEN, &[
                    ("code", &code), ("client_id", &id), ("client_secret", &secret), ("redirect_uri", &p.redirect),
                    ("grant_type", "authorization_code"), ("code_verifier", &p.verifier),
                ])
            }
            _ => {
                let id = apps.microsoft().ok_or("Microsoft sign-in isn't set up")?;
                post_form(MS_TOKEN, &[
                    ("code", &code), ("client_id", &id), ("redirect_uri", &p.redirect), ("scope", MS_SCOPES),
                    ("grant_type", "authorization_code"), ("code_verifier", &p.verifier),
                ])
            }
        }
        .map_err(|e| format!("Sign-in failed: {}", e.message()))?;
        let refresh = v.get("refresh_token").and_then(Value::as_str).unwrap_or("").to_string();
        let access = v.get("access_token").and_then(Value::as_str).unwrap_or("").to_string();
        if refresh.is_empty() || access.is_empty() {
            return Err("Sign-in didn't give oBot lasting access. Try again and allow everything on the permission screen.".into());
        }
        Ok((refresh, access, v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600), json_str(&v, "scope").to_string()))
    })
    .await
    .map_err(|e| e.to_string())??;

    // Who is this? (Also checks that the permissions were granted.)
    let provider = p.provider.clone();
    let token = access.clone();
    let (email, name) = tokio::task::spawn_blocking(move || -> Result<(String, String), String> {
        if provider == "google" {
            let v = http("GET", "https://openidconnect.googleapis.com/v1/userinfo", &token, &[], None).map_err(|e| e.message())?;
            Ok((json_str(&v, "email").to_string(), json_str(&v, "name").to_string()))
        } else {
            let v = http("GET", "https://graph.microsoft.com/v1.0/me?$select=mail,userPrincipalName,displayName", &token, &[], None)
                .map_err(|e| e.message())?;
            let mail = json_str(&v, "mail");
            Ok((if mail.is_empty() { json_str(&v, "userPrincipalName") } else { mail }.to_string(), json_str(&v, "displayName").to_string()))
        }
    })
    .await
    .map_err(|e| e.to_string())??;
    if email.is_empty() {
        return Err("Couldn't read the account's email address".into());
    }

    let email_copy = email.clone();
    let provider_copy = p.provider.clone();
    let reconnect = p.reconnect.clone();
    let id = st.update_config(move |cfg| {
        let now = now_ms();
        let existing = cfg.accounts.iter().position(|a| {
            reconnect.as_deref() == Some(a.id.as_str()) || (a.provider == provider_copy && a.email.eq_ignore_ascii_case(&email_copy))
        });
        Ok(match existing {
            Some(i) => {
                let a = &mut cfg.accounts[i];
                a.email = email_copy; a.name = name; a.refresh_token = refresh;
                a.last_refresh = now; a.needs_reconnect = false; a.scopes = scopes;
                a.id.clone()
            }
            None => {
                let id = new_id();
                cfg.accounts.push(Account {
                    id: id.clone(), provider: provider_copy, email: email_copy, name, refresh_token: refresh,
                    bots: None, added_at: now, last_refresh: now, needs_reconnect: false, scopes,
                });
                id
            }
        })
    }).await.map_err(|e| e.to_string())?;
    cache_token(&id, &access, expires_in);
    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    st.emit("account.connected", json!({ "id": id, "email": email, "provider": p.provider }));
    Ok(email)
}

/// Sign out: tell Google to forget oBot's access (Microsoft has no such call for apps like this),
/// then remove the account.
pub async fn remove(st: &Shared, id: &str) -> Result<(), String> {
    let target = id.to_string();
    let acct = st.update_config(move |cfg| {
        let pos = cfg.accounts.iter().position(|a| a.id == target).ok_or_else(|| anyhow::anyhow!("No such account"))?;
        Ok(cfg.accounts.remove(pos))
    }).await.map_err(|e| e.to_string())?;
    forget_token(id);
    if let Ok(mut locks) = REFRESH_LOCKS.lock() { locks.remove(id); }
    if acct.provider == "google" && !crate::vault::is_locked(&acct.refresh_token) {
        let token = acct.refresh_token.clone();
        let _ = tokio::task::spawn_blocking(move || post_form("https://oauth2.googleapis.com/revoke", &[("token", &token)])).await;
    }
    Ok(())
}

// ------------------------------------------------------------------ access tokens

/// Access tokens in memory only (account id -> token, expiry in unix ms).
static TOKENS: LazyLock<Mutex<HashMap<String, (String, i64)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Per-account refresh singleflight locks so concurrent callers never race rotating refresh tokens.
static REFRESH_LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn refresh_lock(id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = REFRESH_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(id.to_string()).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))).clone()
}

fn cache_token(id: &str, token: &str, expires_in: i64) {
    let mut t = TOKENS.lock().unwrap_or_else(|e| e.into_inner());
    t.insert(id.to_string(), (token.to_string(), now_ms() + (expires_in - 120).max(60) * 1000));
}

fn cached_token(id: &str) -> Option<String> {
    let t = TOKENS.lock().ok()?;
    let (tok, exp) = t.get(id)?;
    (*exp > now_ms()).then(|| tok.clone())
}

fn forget_token(id: &str) {
    if let Ok(mut t) = TOKENS.lock() {
        t.remove(id);
    }
}

/// A working access token for the account, refreshing (and saving a new refresh token) when needed.
async fn access_token(st: &Shared, id: &str, force: bool, failed_token: Option<&str>) -> Result<String, String> {
    access_token_with(st, id, force, failed_token, |acct, apps| async move {
        tokio::task::spawn_blocking(move || match acct.provider.as_str() {
            "google" => {
                let (cid, secret) = apps.google().ok_or_else(|| HttpErr::Net("Google sign-in isn't set up".into()))?;
                post_form(GOOGLE_TOKEN, &[("client_id", &cid), ("client_secret", &secret), ("refresh_token", &acct.refresh_token), ("grant_type", "refresh_token")])
            }
            _ => {
                let cid = apps.microsoft().ok_or_else(|| HttpErr::Net("Microsoft sign-in isn't set up".into()))?;
                post_form(MS_TOKEN, &[("client_id", &cid), ("refresh_token", &acct.refresh_token), ("grant_type", "refresh_token"), ("scope", MS_SCOPES)])
            }
        })
        .await
        .map_err(|e| HttpErr::Net(e.to_string()))?
    })
    .await
}

/// Core singleflight OAuth refresh implementation (accepts a pluggable refresh call for testing).
async fn access_token_with<F, Fut>(
    st: &Shared,
    id: &str,
    force: bool,
    failed_token: Option<&str>,
    refresh: F,
) -> Result<String, String>
where
    F: FnOnce(Account, OAuthApps) -> Fut,
    Fut: Future<Output = Result<Value, HttpErr>>,
{
    if !force && failed_token.is_none() {
        if let Some(t) = cached_token(id) {
            return Ok(t);
        }
    }
    let lock = refresh_lock(id);
    let _guard = lock.lock().await;

    // Re-check cache under the singleflight lock: another caller may have already refreshed.
    if !force {
        if let Some(t) = cached_token(id) {
            if failed_token != Some(t.as_str()) {
                return Ok(t);
            }
            forget_token(id);
        }
    }

    let (acct, apps) = {
        let cfg = st.config.read().await;
        let a = cfg.accounts.iter().find(|a| a.id == id).cloned().ok_or("That account was removed")?;
        (a, cfg.oauth.clone())
    };
    let reconnect_msg = format!(
        "The {} account {} needs reconnecting: ask the user to open Settings › Connections and click Reconnect.",
        provider_label(&acct.provider),
        acct.email
    );
    if acct.needs_reconnect || acct.refresh_token.is_empty() || crate::vault::is_locked(&acct.refresh_token) {
        return Err(reconnect_msg);
    }

    match refresh(acct.clone(), apps).await {
        Ok(v) => {
            let access = v.get("access_token").and_then(Value::as_str).unwrap_or("").to_string();
            if access.is_empty() {
                return Err("Couldn't get access to the account (no token in the answer)".into());
            }
            let expires_in = v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
            // Microsoft hands out a new single-use refresh token each time; persist transactionally.
            let new_rt = v.get("refresh_token").and_then(Value::as_str).unwrap_or("").to_string();
            let rotated = !new_rt.is_empty();
            let scopes = json_str(&v, "scope").to_string();
            let acct_id = id.to_string();
            let save_res = st.update_config(move |cfg| {
                let mut scopes_changed = false;
                if let Some(a) = cfg.accounts.iter_mut().find(|a| a.id == acct_id) {
                    if !new_rt.is_empty() { a.refresh_token = new_rt; }
                    if !scopes.is_empty() && a.scopes != scopes { a.scopes = scopes; scopes_changed = true; }
                    a.last_refresh = now_ms();
                }
                Ok(scopes_changed)
            }).await;
            let scopes_changed = match save_res {
                Ok(changed) => changed,
                Err(e) if rotated => {
                    tracing::error!("accounts: failed to persist rotated refresh token for {}: {e}", acct.email);
                    return Err(format!("Couldn't save refreshed sign-in for {}: {e}", acct.email));
                }
                Err(e) => {
                    tracing::warn!("accounts: failed to save last_refresh for {}: {e}", acct.email);
                    false
                }
            };
            cache_token(id, &access, expires_in);
            if scopes_changed {
                let settings = st.config.read().await.settings_json();
                st.emit("settings.updated", json!({ "settings": settings }));
            }
            Ok(access)
        }
        Err(HttpErr::Status(400, body)) | Err(HttpErr::Status(401, body)) if body.contains("invalid_grant") => {
            let acct_id = id.to_string();
            if let Err(e) = st.update_config(move |cfg| {
                if let Some(a) = cfg.accounts.iter_mut().find(|a| a.id == acct_id) { a.needs_reconnect = true; }
                Ok(())
            }).await {
                tracing::warn!("accounts: failed to save needs_reconnect for {}: {e}", acct.email);
            }
            let settings = st.config.read().await.settings_json();
            st.emit("settings.updated", json!({ "settings": settings }));
            tracing::warn!("accounts: {} {} needs reconnecting", acct.provider, acct.email);
            Err(reconnect_msg)
        }
        Err(e) => Err(format!("Couldn't get access to {}: {}", acct.email, e.message())),
    }
}

/// Keep every account's sign-in fresh: Microsoft drops sign-ins unused for 90 days and Google for
/// 6 months, so oBot renews any that haven't been used for a week. Runs every 6 hours.
pub fn spawn_keep_alive(st: Shared) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let stale: Vec<String> = st
                .config
                .read()
                .await
                .accounts
                .iter()
                .filter(|a| !a.needs_reconnect && now_ms() - a.last_refresh > 7 * 24 * 3_600_000)
                .map(|a| a.id.clone())
                .collect();
            for id in stale {
                if let Err(e) = access_token(&st, &id, true, None).await {
                    tracing::warn!("accounts: couldn't renew a sign-in: {e}");
                }
            }
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
        }
    });
}

/// An API call for an account. Retries once with a fresh token if the old one was refused, and
/// once more for reads when the connection dropped.
pub(crate) async fn api(st: &Shared, acct: &Account, method: &str, url: &str, headers: &[(&str, &str)], body: Option<Value>) -> Result<Value, String> {
    let (m, u) = (method.to_string(), url.to_string());
    let hs: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    with_token(st, acct, method, move |t| {
        let hs: Vec<(&str, &str)> = hs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        http(&m, &u, t, &hs, body.as_ref())
    })
    .await
}

/// A raw API call: optional body bytes in, (body bytes, Location header) out. For file downloads
/// and uploads. `max` caps how much is read back.
pub(crate) async fn api_raw(
    st: &Shared,
    acct: &Account,
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<Arc<Vec<u8>>>,
    max: u64,
) -> Result<(Vec<u8>, Option<String>), String> {
    let (m, u) = (method.to_string(), url.to_string());
    let hs: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    with_token(st, acct, method, move |t| {
        with_retry(
            || {
                let mut req = RAW_AGENT.request(&m, &u).set("Authorization", &format!("Bearer {t}"));
                for (k, v) in &hs {
                    req = req.set(k, v);
                }
                match &body {
                    Some(b) => req.send_bytes(b),
                    None => req.call(),
                }
                .map_err(Box::new)
            },
            |r| {
                let location = r.header("location").map(str::to_string);
                let mut out = vec![];
                use std::io::Read;
                r.into_reader().take(max + 1).read_to_end(&mut out).map_err(|e| HttpErr::Net(e.to_string()))?;
                if out.len() as u64 > max {
                    return Err(HttpErr::Net(format!("the file is bigger than {} MB", max / (1024 * 1024))));
                }
                Ok((out, location))
            },
        )
    })
    .await
}

/// Run a blocking API call with the account's access token: gets a new token once if the old
/// one was refused, reads again once after a dropped connection, and explains errors.
async fn with_token<T: Send + 'static>(
    st: &Shared,
    acct: &Account,
    method: &str,
    call: impl Fn(&str) -> Result<T, HttpErr> + Send + Sync + 'static,
) -> Result<T, String> {
    let call = Arc::new(call);
    let mut token = access_token(st, &acct.id, false, None).await?;
    for attempt in 0..2 {
        let (c, t) = (call.clone(), token.clone());
        let res = tokio::task::spawn_blocking(move || c(&t)).await.map_err(|e| e.to_string())?;
        match res {
            Ok(v) => return Ok(v),
            Err(HttpErr::Status(401, _)) if attempt == 0 => {
                token = access_token(st, &acct.id, false, Some(&token)).await?;
            }
            // A dropped connection: reading again is safe; changes aren't retried (they may have happened).
            Err(HttpErr::Net(_)) if attempt == 0 && method == "GET" => {
                tokio::time::sleep(Duration::from_millis(800)).await;
            }
            Err(HttpErr::Status(403, body)) if body.contains("insufficient") || body.contains("ACCESS_TOKEN_SCOPE_INSUFFICIENT") => {
                return Err(format!(
                    "{} didn't give oBot permission for this. Ask the user to reconnect the account in Settings › Connections and allow everything on the permission screen.",
                    acct.email
                ));
            }
            Err(HttpErr::Status(403, body)) if body.contains("SERVICE_DISABLED") || body.contains("has not been used in project") => {
                let link = body
                    .split(['"', ' ', '\\'])
                    .find(|w| w.starts_with("https://console.developers.google.com/apis/api/") || w.starts_with("https://console.cloud.google.com/apis/"))
                    .map(|l| format!(" Turn it on here: {l}"))
                    .unwrap_or_default();
                return Err(format!(
                    "This Google API isn't turned on in oBot's Google Cloud project yet. The person who set up oBot needs to enable it (Gmail, Google Calendar and Google Drive APIs).{link}"
                ));
            }
            Err(e) => return Err(e.message()),
        }
    }
    Err("Couldn't get access to the account".into())
}

// ------------------------------------------------------------------ shared tool helpers & email delegates

/// Pick the account a tool call is about.
pub(crate) fn choose(cfg: &Config, bot: &Bot, args: &Value) -> Result<Account, String> {
    let mine = for_bot(cfg, &bot.id);
    if mine.is_empty() {
        return Err("No email or calendar account is connected for you. Ask the user to connect one in Settings › Connections and pick you there.".into());
    }
    let want = json_str(args, "account");
    if want.is_empty() {
        if mine.len() == 1 {
            return Ok(mine[0].clone());
        }
        let names: Vec<_> = mine.iter().map(|a| a.email.as_str()).collect();
        return Err(format!("Say which account (\"account\"): {}", names.join(", ")));
    }
    mine.iter()
        .find(|a| a.email.eq_ignore_ascii_case(want) || a.id == want)
        .map(|a| (*a).clone())
        .ok_or_else(|| {
            let names: Vec<_> = mine.iter().map(|a| a.email.as_str()).collect();
            format!("{want} isn't one of your accounts. You can use: {}", names.join(", "))
        })
}

/// Ask the user with an Allow / Deny card. Never offers "Always allow".
pub(crate) async fn confirm(st: &Shared, bot: &Bot, tool: &str, summary: &str, input: Value, reason: &str) -> Result<bool, String> {
    crate::review::ask_approval(st, &bot.id, &format!("mcp__obot__{tool}"), summary, &input, "", reason, None)
        .await
        .map_err(|e| e.to_string())
}

/// A time for the Bot, in the user's timezone: "Thu 2026-11-05 14:00".
pub(crate) fn fmt_ms(ms: i64) -> String {
    crate::util::to_local(ms).map(|d| d.format("%a %Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}

pub fn tool_definitions() -> Vec<Value> { crate::email::tool_definitions() }
pub fn waits_for_user(name: &str) -> bool { crate::email::waits_for_user(name) }
pub fn is_tool(name: &str) -> bool { crate::email::is_tool(name) }
pub async fn tool(st: &Shared, bot: &Bot, name: &str, args: &Value) -> Result<String, String> { crate::email::tool(st, bot, name, args).await }
pub fn html_to_text(html: &str) -> String { crate::email::html_to_text(html) }

// ------------------------------------------------------------------ the sign-in page

/// The page the browser lands on after signing in (on the device you signed in with).
pub fn landing_page(ok: bool, text: &str) -> String {
    let esc = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let (title, color) = if ok { ("Connected", "#3ecf8e") } else { ("Couldn't connect", "#ff6463") };
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>oBot · {title}</title><style>body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#0b0b0c;color:#f5f5f5;\
         font:15px/1.5 -apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif}}main{{max-width:420px;padding:32px;text-align:center}}\
         h1{{font-size:20px;font-weight:600;margin:0 0 8px;color:{color}}}p{{margin:0;color:#f5f5f5b0}}</style></head>\
         <body><main><h1>{title}</h1><p>{esc}</p></main></body></html>"
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn redirect_must_be_loopback() {
        assert!(loopback_redirect("http://127.0.0.1:5123/oauth/callback").is_some());
        assert!(loopback_redirect("http://localhost:80/oauth/callback").is_some());
        assert!(loopback_redirect("https://127.0.0.1:5123/oauth/callback").is_none());
        assert!(loopback_redirect("http://evil.com:80/oauth/callback").is_none());
        assert!(loopback_redirect("http://127.0.0.1:5123/other").is_none());
        assert!(loopback_redirect("http://127.0.0.1.evil.com:1/oauth/callback").is_none());
    }

    #[tokio::test]
    async fn oauth_refresh_singleflight_deduplicates_concurrent_callers() {
        let dir = std::env::temp_dir().join(format!("obot-acct-sf-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let st = crate::state::test_state(&dir);
        let acct_id = format!("sf-{}", new_id());
        st.config.write().await.accounts.push(Account {
            id: acct_id.clone(), provider: "microsoft".into(), email: "sam@example.com".into(), refresh_token: "rt-initial".into(), ..Default::default()
        });
        st.save_config().await.unwrap();

        let refresh_calls = Arc::new(AtomicUsize::new(0));
        let mut tasks = vec![];
        for _ in 0..8 {
            let (st, id, calls) = (st.clone(), acct_id.clone(), refresh_calls.clone());
            tasks.push(tokio::spawn(async move {
                access_token_with(&st, &id, false, None, move |acct, _| async move {
                    let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    assert_eq!(acct.refresh_token, "rt-initial");
                    Ok(json!({"access_token": format!("access-{n}"), "refresh_token": format!("rt-rotated-{n}"), "expires_in": 3600}))
                }).await
            }));
        }
        let mut tokens = vec![];
        for t in tasks { tokens.push(t.await.unwrap().unwrap()); }
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 1, "concurrent refresh must run exactly once");
        assert!(tokens.iter().all(|t| t == "access-1"));
        assert_eq!(st.config.read().await.accounts[0].refresh_token, "rt-rotated-1");

        let mut retry_tasks = vec![];
        for _ in 0..6 {
            let (st, id, calls) = (st.clone(), acct_id.clone(), refresh_calls.clone());
            retry_tasks.push(tokio::spawn(async move {
                access_token_with(&st, &id, false, Some("access-1"), move |acct, _| async move {
                    let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    assert_eq!(acct.refresh_token, "rt-rotated-1");
                    Ok(json!({"access_token": format!("access-{n}"), "refresh_token": format!("rt-rotated-{n}"), "expires_in": 3600}))
                }).await
            }));
        }
        for t in retry_tasks { assert_eq!(t.await.unwrap().unwrap(), "access-2"); }
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 2, "concurrent 401 retries must also singleflight");
        assert_eq!(st.config.read().await.accounts[0].refresh_token, "rt-rotated-2");

        forget_token(&acct_id);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rotated_refresh_token_propagates_save_error() {
        let dir = std::env::temp_dir().join(format!("obot-acct-save-err-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let st = crate::state::test_state(&dir);
        let acct_id = format!("save-err-{}", new_id());
        st.config.write().await.accounts.push(Account {
            id: acct_id.clone(),
            provider: "microsoft".into(),
            email: "sam@example.com".into(),
            refresh_token: "rt-1".into(),
            ..Default::default()
        });
        // Make config_path a directory so atomic rename onto it fails!
        std::fs::create_dir_all(&st.config_path).unwrap();

        let err = access_token_with(&st, &acct_id, false, None, |_, _| async {
            Ok(json!({ "access_token": "tok-new", "refresh_token": "rt-2", "expires_in": 3600 }))
        })
        .await
        .unwrap_err();
        assert!(err.contains("Couldn't save refreshed sign-in"), "unexpected error: {err}");
        // In-memory config must NOT be mutated if disk save failed.
        assert_eq!(st.config.read().await.accounts[0].refresh_token, "rt-1");

        forget_token(&acct_id);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
