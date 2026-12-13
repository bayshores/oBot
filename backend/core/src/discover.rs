//! Finding computers that run oBot, for the "Connect to another computer" setup.
//!
//! oBot only answers on Tailscale (see README), so discovery asks this computer's Tailscale
//! for the list of your devices and checks each online one for oBot at
//! `https://<device>.<tailnet>.ts.net/api/hello`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};

use crate::util::{hide_console, http_agent_with_timeout};

/// Where the `tailscale` command lives on this computer, if it's installed.
pub fn find_tailscale() -> Option<PathBuf> {
    if let Ok(p) = which::which("tailscale") {
        return Some(p);
    }
    let candidates: &[&str] = if cfg!(target_os = "macos") {
        &[
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            "/usr/local/bin/tailscale",
            "/opt/homebrew/bin/tailscale",
        ]
    } else if cfg!(windows) {
        &[r"C:\Program Files\Tailscale\tailscale.exe", r"C:\Program Files (x86)\Tailscale\tailscale.exe"]
    } else {
        &["/usr/bin/tailscale", "/usr/local/bin/tailscale"]
    };
    candidates.iter().map(PathBuf::from).find(|p| p.exists())
}

fn clean_dns(v: &Value) -> String {
    v.as_str().unwrap_or("").trim_end_matches('.').to_string()
}

fn device(v: &Value) -> Value {
    json!({
        "name": v.get("HostName").and_then(Value::as_str).unwrap_or(""),
        "dns": clean_dns(v.get("DNSName").unwrap_or(&Value::Null)),
        "os": v.get("OS").and_then(Value::as_str).unwrap_or(""),
        "online": v.get("Online").and_then(Value::as_bool).unwrap_or(false),
    })
}

async fn run_tailscale(ts: &Path, args: &[&str], timeout: Duration, quiet_stderr: bool) -> Result<std::process::Output, String> {
    let mut cmd = tokio::process::Command::new(ts);
    cmd.args(args).stdin(Stdio::null()).kill_on_drop(true);
    if quiet_stderr {
        cmd.stderr(Stdio::null());
    }
    hide_console(&mut cmd);
    tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| "Tailscale didn't respond in time.".to_string())?
        .map_err(|e| format!("Couldn't run Tailscale: {e}"))
}

/// `{installed, running, needs_login, self, peers:[{name, dns, os, online}]}`
pub async fn tailscale_status() -> Value {
    let Some(ts) = find_tailscale() else {
        return json!({ "installed": false, "running": false, "needs_login": false, "self": null, "peers": [] });
    };
    let v: Value = match run_tailscale(&ts, &["status", "--json"], Duration::from_secs(6), true).await {
        Ok(o) => serde_json::from_slice(&o.stdout).unwrap_or(Value::Null),
        Err(_) => Value::Null,
    };
    let state = v.get("BackendState").and_then(Value::as_str).unwrap_or("");
    let running = state == "Running";
    let mut peers: Vec<Value> = v
        .get("Peer")
        .and_then(Value::as_object)
        .map(|m| m.values().map(device).collect())
        .unwrap_or_default();
    // Online first, then by name.
    peers.sort_by(|a, b| {
        let ao = a["online"].as_bool().unwrap_or(false);
        let bo = b["online"].as_bool().unwrap_or(false);
        bo.cmp(&ao).then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
    });
    json!({
        "installed": true,
        "running": running,
        // "NeedsLogin" / "NoState" / "Stopped" (app open but switched off)
        "needs_login": state == "NeedsLogin" || state == "NoState",
        "state": state,
        "self": v.get("Self").map(device),
        "peers": peers,
    })
}

/// Ask one address whether oBot runs there. Returns its /api/hello answer.
pub fn probe(url: &str) -> Option<Value> {
    let agent = http_agent_with_timeout(Duration::from_millis(3500), Duration::from_millis(3500));
    let v: Value = agent.get(&format!("{}/api/hello", url.trim_end_matches('/'))).call().ok()?.into_json().ok()?;
    // "openbot" is what computers answer before they update to oBot.
    matches!(v.get("app").and_then(Value::as_str), Some("oBot" | "openbot")).then_some(v)
}

/// Check every online Tailscale device for oBot (in parallel). `[{name, dns, os, url, version, computer_name}]`
pub async fn discover() -> Value {
    let status = tailscale_status().await;
    let peers: Vec<Value> = status["peers"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p["online"].as_bool().unwrap_or(false) && !p["dns"].as_str().unwrap_or("").is_empty())
        .collect();
    let mut tasks = vec![];
    for p in peers {
        tasks.push(tokio::task::spawn_blocking(move || {
            let url = format!("https://{}", p["dns"].as_str().unwrap_or(""));
            probe(&url).map(|hello| {
                json!({
                    "name": p["name"], "dns": p["dns"], "os": p["os"], "url": url,
                    "version": hello.get("version"), "computer_name": hello.get("name"),
                })
            })
        }));
    }
    let mut found = vec![];
    for t in tasks {
        if let Ok(Some(v)) = t.await {
            found.push(v);
        }
    }
    json!({ "tailscale": status, "found": found })
}

/// Match `host:port` only at token boundaries so `127.0.0.1:7777` never matches `127.0.0.1:77770`.
fn contains_host_port(text: &str, host: &str, port: u16) -> bool {
    let needle = format!("{host}:{port}");
    let bytes = text.as_bytes();
    let mut pos = 0;
    while let Some(rel) = text[pos..].find(&needle) {
        let start = pos + rel;
        let end = start + needle.len();
        let before_ok = start == 0 || !matches!(bytes[start - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-');
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_digit();
        if before_ok && after_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

/// Inspect `tailscale serve status` text to see whether HTTPS is forwarding to oBot's `port`
/// or already pointing at something else.
pub fn parse_serve_status(text: &str, port: u16, dns: &str) -> Value {
    let serving_obot = contains_host_port(text, "127.0.0.1", port) || contains_host_port(text, "localhost", port);
    let has_https = text.contains("https://");
    let serving_other = has_https && !serving_obot;
    let url = if serving_obot && dns.ends_with(".ts.net") {
        format!("https://{dns}")
    } else {
        String::new()
    };
    json!({
        "serving_obot": serving_obot,
        "serving_other": serving_other,
        "url": url,
    })
}

/// Check whether Tailscale Serve is currently forwarding this computer's HTTPS address to `port`.
pub async fn tailscale_serve_status(port: u16, dns: &str) -> Value {
    let Some(ts) = find_tailscale() else {
        return json!({ "serving_obot": false, "serving_other": false, "url": "" });
    };
    let text = match run_tailscale(&ts, &["serve", "status"], Duration::from_secs(6), false).await {
        Ok(o) => format!("{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)),
        Err(_) => String::new(),
    };
    parse_serve_status(&text, port, dns)
}

/// Turn Tailscale Serve on or off for oBot's local `port`. Refuses to overwrite a Serve config
/// pointing at another program.
pub async fn set_tailscale_serve(port: u16, enable: bool) -> Result<Value, String> {
    let ts = find_tailscale().ok_or("Tailscale isn't installed on this computer.")?;
    let st = tailscale_status().await;
    if st["running"].as_bool() != Some(true) {
        return Err("Tailscale isn't signed in. Open Tailscale in the menu bar and sign in first.".into());
    }
    let dns = st["self"]["dns"].as_str().unwrap_or("").trim_end_matches('.').to_string();
    let current = tailscale_serve_status(port, &dns).await;
    if enable {
        if current["serving_other"].as_bool() == Some(true) {
            return Err("Tailscale Serve is already forwarding to another app on this computer. Leaving it untouched.".into());
        }
        if current["serving_obot"].as_bool() == Some(true) {
            return Ok(current);
        }
        let port_arg = port.to_string();
        let out = run_tailscale(&ts, &["serve", "--bg", "--yes", &port_arg], Duration::from_secs(15), false)
            .await
            .map_err(|e| if e.contains("didn't respond") { "Tailscale Serve didn't respond in time.".to_string() } else { e })?;
        if !out.status.success() {
            let err = format!("{} {}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            if err.to_ascii_lowercase().contains("serve is not enabled") || err.to_ascii_lowercase().contains("https") {
                return Err("Enable MagicDNS and HTTPS Certificates in Tailscale Admin (login.tailscale.com/admin/dns), then try again.".into());
            }
            return Err(format!("Tailscale Serve couldn't start: {}", crate::util::truncate_chars(err.trim(), 240)));
        }
        Ok(tailscale_serve_status(port, &dns).await)
    } else {
        if current["serving_obot"].as_bool() != Some(true) {
            return Ok(current);
        }
        let _ = run_tailscale(&ts, &["serve", "--https=443", "off"], Duration::from_secs(10), false).await;
        Ok(tailscale_serve_status(port, &dns).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serve_status_distinguishes_obot_from_other_apps() {
        let obot = "https://mac.tail1234.ts.net (tailnet only)\n|-- / proxy http://127.0.0.1:7777\n";
        let v = parse_serve_status(obot, 7777, "mac.tail1234.ts.net");
        assert_eq!(v["serving_obot"], true);
        assert_eq!(v["serving_other"], false);
        assert_eq!(v["url"], "https://mac.tail1234.ts.net");

        let other = "https://mac.tail1234.ts.net (tailnet only)\n|-- / proxy http://127.0.0.1:3000\n";
        let v = parse_serve_status(other, 7777, "mac.tail1234.ts.net");
        assert_eq!(v["serving_obot"], false);
        assert_eq!(v["serving_other"], true);
        assert_eq!(v["url"], "");

        let none = "No serve config\n";
        let v = parse_serve_status(none, 7777, "mac.tail1234.ts.net");
        assert_eq!(v["serving_obot"], false);
        assert_eq!(v["serving_other"], false);
    }

    #[test]
    fn serve_status_enforces_port_boundaries() {
        let longer_port = "https://mac.tail1234.ts.net (tailnet only)\n|-- / proxy http://127.0.0.1:77770\n";
        let v = parse_serve_status(longer_port, 7777, "mac.tail1234.ts.net");
        assert_eq!(v["serving_obot"], false);
        assert_eq!(v["serving_other"], true);

        let trailing_slash = "https://mac.tail1234.ts.net (tailnet only)\n|-- / proxy http://localhost:7777/\n";
        let v = parse_serve_status(trailing_slash, 7777, "mac.tail1234.ts.net");
        assert_eq!(v["serving_obot"], true);
        assert_eq!(v["serving_other"], false);

        let fake_host = "https://mac.tail1234.ts.net (tailnet only)\n|-- / proxy http://my-localhost:7777\n";
        let v = parse_serve_status(fake_host, 7777, "mac.tail1234.ts.net");
        assert_eq!(v["serving_obot"], false);
        assert_eq!(v["serving_other"], true);
    }
}
