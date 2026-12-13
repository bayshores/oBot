//! Shared utilities: atomic private file writes, workdir path safety, filename sanitizing,
//! crypto/hex, SSRF-safe public URL checks, pooled HTTP agents, and timezone/WSL helpers.

use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub fn random_token(len: usize) -> String {
    use rand::Rng;
    rand::thread_rng()
        .sample_iter(&rand::distributions::Alphanumeric)
        .take(len)
        .map(char::from)
        .collect()
}

/// Cut a string to at most `max` characters (not bytes), adding "…" when cut.
pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

/// One-line preview used in the sidebar.
/// A file path in a Bot's folder as it goes in a web address ("shown/a b.png" -> "shown/a%20b.png").
pub fn url_path(rel: &str) -> String {
    let mut out = String::new();
    for c in rel.bytes() {
        match c {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(c as char),
            _ => out.push_str(&format!("%{c:02X}")),
        }
    }
    out
}

pub fn preview(s: &str) -> String {
    let flat = without_pictures(s).split_whitespace().collect::<Vec<_>>().join(" ");
    let flat = flat.replace(['*', '`', '#', '>'], "");
    let flat = flat.trim_start_matches(|c: char| c == '-' || c == '+' || c.is_whitespace());
    truncate_chars(flat.trim(), 120)
}

/// "Here ![Blue jeans](/api/…) look" -> "Here 🖼️ Blue jeans look" (for previews and notifications).
fn without_pictures(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("![") {
        let after = &rest[i + 2..];
        let Some(close) = after.find("](") else { break };
        let Some(end) = after[close + 2..].find(')') else { break };
        out.push_str(&rest[..i]);
        let alt = after[..close].trim();
        out.push_str(if alt.is_empty() { "🖼️ Picture" } else { "🖼️ " });
        out.push_str(alt);
        rest = &after[close + 2 + end + 1..];
    }
    out.push_str(rest);
    out
}

/// "A", "A and B", "A, B, and C".
pub fn join_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// Mask a secret so only its last 4 characters show: "sk-ant-api03-abcdef" -> "••••cdef".
/// Values of 8 characters or fewer show nothing but dots (4 would be half of it).
pub fn hint(secret: &str) -> String {
    let n = secret.chars().count();
    if n == 0 {
        return String::new();
    }
    if n <= 8 {
        return "••••".into();
    }
    let tail: String = secret.chars().skip(n - 4).collect();
    format!("••••{tail}")
}

/// What kind of computer this program runs on, as people say it.
pub fn platform_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "Mac"
    } else if cfg!(windows) {
        "Windows PC"
    } else {
        "Linux PC"
    }
}

/// On Windows, stop child processes from flashing a console window.
#[cfg(windows)]
pub fn hide_console(cmd: &mut tokio::process::Command) {
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
}
#[cfg(not(windows))]
pub fn hide_console(_cmd: &mut tokio::process::Command) {}

/// Apps started from the macOS Finder get a tiny PATH (/usr/bin:/bin...).
/// Ask the user's login shell for the real PATH so `claude`, `git`, `node`... are found.
pub fn fix_path_env() {
    #[cfg(target_os = "macos")]
    {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
        if let Ok(out) = std::process::Command::new(shell)
            .args(["-ilc", "printf '__OBOT_PATH__%s' \"$PATH\""])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        {
            let s = String::from_utf8_lossy(&out.stdout);
            if let Some(idx) = s.rfind("__OBOT_PATH__") {
                let p = s[idx + "__OBOT_PATH__".len()..].trim().to_string();
                if !p.is_empty() {
                    std::env::set_var("PATH", p);
                }
            }
        }
    }
}

/// Best guess at this machine's LAN IP (no packets are actually sent).
pub fn lan_ip() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip().to_string())
}

// ---------------------------------------------------------------- timezone
// The user's chosen timezone (Settings › General › Timezone). None = this computer's own timezone.
static TZ: std::sync::RwLock<Option<chrono_tz::Tz>> = std::sync::RwLock::new(None);

/// Set the timezone by IANA name like "America/Los_Angeles" ("" = auto). Returns false if unknown.
pub fn set_timezone(name: &str) -> bool {
    let tz = if name.trim().is_empty() {
        None
    } else {
        match name.trim().parse::<chrono_tz::Tz>() {
            Ok(t) => Some(t),
            Err(_) => return false,
        }
    };
    *TZ.write().unwrap_or_else(|e| e.into_inner()) = tz;
    true
}

fn tz() -> Option<chrono_tz::Tz> {
    *TZ.read().unwrap_or_else(|e| e.into_inner())
}

/// Wall-clock time (in the user's timezone) for a unix ms timestamp.
pub fn to_local(ms: i64) -> Option<chrono::NaiveDateTime> {
    use chrono::TimeZone;
    match tz() {
        Some(t) => t.timestamp_millis_opt(ms).single().map(|d| d.naive_local()),
        None => chrono::Local.timestamp_millis_opt(ms).single().map(|d| d.naive_local()),
    }
}

/// Unix ms for a wall-clock time in the user's timezone.
pub fn from_local(n: chrono::NaiveDateTime) -> Option<i64> {
    use chrono::TimeZone;
    match tz() {
        Some(t) => t.from_local_datetime(&n).earliest().map(|d| d.timestamp_millis()),
        None => chrono::Local.from_local_datetime(&n).earliest().map(|d| d.timestamp_millis()),
    }
}

/// A unix-ms time in the user's timezone (falls back to UTC).
pub fn local_time(ms: i64) -> chrono::NaiveDateTime {
    to_local(ms).unwrap_or_else(|| chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().naive_utc())
}

pub fn now_local() -> chrono::NaiveDateTime {
    to_local(now_ms()).unwrap_or_else(|| chrono::Local::now().naive_local())
}

/// The user's timezone as an IANA name like "America/Los_Angeles" (Settings, else this computer's).
pub fn timezone_name() -> Option<String> {
    match tz() {
        Some(t) => Some(t.name().to_string()),
        None => iana_time_zone::get_timezone().ok().filter(|n| n.parse::<chrono_tz::Tz>().is_ok()),
    }
}

/// e.g. "America/Los_Angeles", or "this computer's timezone".
pub fn timezone_label() -> String {
    timezone_name().unwrap_or_else(|| "this computer's timezone".into())
}

/// `C:\Users\me\x` -> `/mnt/c/Users/me/x` (how a Windows path looks from inside WSL).
pub fn to_wsl_path(p: &std::path::Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s).to_string();
    let b = s.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        format!("/mnt/{}{}", (b[0] as char).to_ascii_lowercase(), &s[2..])
    } else {
        s
    }
}

/// `/mnt/c/Users/me/x` -> `C:\Users\me\x` on Windows (paths that bots running in WSL hand back).
/// Anything else is returned unchanged.
pub fn from_wsl_path(p: &str) -> std::path::PathBuf {
    if cfg!(windows) {
        let b = p.as_bytes();
        if p.starts_with("/mnt/") && b.len() >= 6 && b[5].is_ascii_alphabetic() && (b.len() == 6 || b[6] == b'/') {
            let rest = if b.len() > 6 { &p[6..] } else { "" };
            return std::path::PathBuf::from(format!("{}:{}", (b[5] as char).to_ascii_uppercase(), if rest.is_empty() { "\\".to_string() } else { rest.replace('/', "\\") }));
        }
    }
    std::path::PathBuf::from(p)
}

// ------------------------------------------------------------------ private atomic files

fn open_private_new(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Create a new private file (`0o600` on Unix from creation, no TOCTOU chmod window) only if it
/// does not already exist. Returns `Ok(true)` if created, `Ok(false)` if it already existed.
pub fn write_private_new(path: &Path, bytes: &[u8]) -> anyhow::Result<bool> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    match open_private_new(path) {
        Ok(mut f) => {
            if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
                drop(f);
                let _ = std::fs::remove_file(path);
                return Err(e.into());
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Write `bytes` atomically to `path` with `0o600` permissions on Unix from the moment the temp
/// file is created (unique sibling temp file -> `write_all` -> `sync_all` -> atomic `rename`).
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let stem = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    let tmp = parent.join(format!(".{stem}.tmp-{}", new_id()));
    let res = (|| -> std::io::Result<()> {
        let mut f = open_private_new(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.map_err(Into::into)
}

// ------------------------------------------------------------------ path & filename safety

/// Turn a path a Bot gave (possibly a `/mnt/c/...` WSL path or relative path) into a host path.
pub fn resolve_bot_path(workdir: &Path, p: &str) -> PathBuf {
    let path = from_wsl_path(p.trim());
    if path.is_relative() { workdir.join(path) } else { path }
}

/// Resolve `p` (relative to `workdir`, or absolute) and ensure it stays inside `workdir` even
/// through symlinks, dangling symlinks, or `..` segments. Works for both existing and new paths.
pub fn resolve_in_workdir(workdir: &Path, p: &str) -> anyhow::Result<PathBuf> {
    let root = std::fs::canonicalize(workdir).map_err(|e| anyhow::anyhow!("Bot folder unavailable: {e}"))?;
    let raw = resolve_bot_path(&root, p);

    if std::fs::symlink_metadata(&raw).is_ok() {
        let real = std::fs::canonicalize(&raw).map_err(|e| anyhow::anyhow!("unreadable path: {e}"))?;
        anyhow::ensure!(real.starts_with(&root), "path escapes the allowed folder");
        return Ok(real);
    }

    // Walk component-by-component, canonicalizing any existing symlink or parent before `..`.
    let mut cur = PathBuf::new();
    for comp in raw.components() {
        match comp {
            Component::Prefix(pr) => cur.push(pr.as_os_str()),
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if std::fs::symlink_metadata(&cur).is_ok() {
                    cur = std::fs::canonicalize(&cur).map_err(|e| anyhow::anyhow!("unreadable path: {e}"))?;
                }
                anyhow::ensure!(cur.pop(), "path escapes the allowed folder");
            }
            Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                    if meta.file_type().is_symlink() {
                        cur = std::fs::canonicalize(&cur).map_err(|e| anyhow::anyhow!("broken symlink: {e}"))?;
                    }
                }
            }
        }
    }

    if std::fs::symlink_metadata(&cur).is_ok() {
        let real = std::fs::canonicalize(&cur).map_err(|e| anyhow::anyhow!("unreadable path: {e}"))?;
        anyhow::ensure!(real.starts_with(&root), "path escapes the allowed folder");
        return Ok(real);
    }

    // Canonicalize the deepest existing ancestor and re-attach the remaining normal components.
    let mut tail = Vec::new();
    let mut probe = cur.clone();
    while std::fs::symlink_metadata(&probe).is_err() {
        let Some(name) = probe.file_name().map(|n| n.to_os_string()) else {
            anyhow::bail!("path escapes the allowed folder");
        };
        tail.push(name);
        anyhow::ensure!(probe.pop(), "path escapes the allowed folder");
    }
    let mut final_path = std::fs::canonicalize(&probe).map_err(|e| anyhow::anyhow!("unreadable path: {e}"))?;
    for seg in tail.into_iter().rev() {
        final_path.push(seg);
    }
    anyhow::ensure!(final_path.starts_with(&root), "path escapes the allowed folder");
    Ok(final_path)
}

/// Alias matching existing call sites that expect `Result<PathBuf, String>`.
pub fn in_workdir(workdir: &Path, p: &str) -> Result<PathBuf, String> {
    resolve_in_workdir(workdir, p).map_err(|e| e.to_string())
}

/// Clean an untrusted filename: keep only the final path segment, strip control characters and
/// Windows-illegal `<>:"/\|?*`, trim leading dots/whitespace and trailing dots/spaces, with a
/// non-empty `"file"` fallback.
pub fn safe_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.').trim_end_matches(['.', ' ']).trim();
    if trimmed.is_empty() {
        return "file".into();
    }
    let truncated: String = trimmed.chars().take(180).collect();
    let final_s = truncated.trim_end_matches(['.', ' ']);
    if final_s.is_empty() { "file".into() } else { final_s.to_string() }
}

/// Pick a non-colliding file path inside `dir` for `name` (sanitized via `safe_filename`).
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let clean = safe_filename(name);
    let first = dir.join(&clean);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match clean.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (clean.as_str(), None),
    };
    for n in 2..10_000 {
        let cand = match ext {
            Some(e) => dir.join(format!("{stem} ({n}).{e}")),
            None => dir.join(format!("{stem} ({n})")),
        };
        if !cand.exists() {
            return cand;
        }
    }
    dir.join(format!("{stem}-{}", new_id()))
}

// ------------------------------------------------------------------ shared helpers

/// Trimmed string field from a JSON object, or `""`.
pub fn json_str<'a>(v: &'a serde_json::Value, k: &str) -> &'a str {
    v.get(k).and_then(serde_json::Value::as_str).unwrap_or("").trim()
}

/// Escape `<` so untrusted text cannot close or forge oBot's XML-style prompt tags.
pub fn escape_tag(s: &str) -> String {
    s.replace('<', "&lt;")
}

/// Whether `bot_id` is allowed by an optional allowlist (`None` = every Bot).
pub fn bot_allowed(bots: &Option<Vec<String>>, bot_id: &str) -> bool {
    bots.as_ref().is_none_or(|ids| ids.iter().any(|i| i == bot_id))
}

/// Merge env-var entries into an existing `WSLENV` value without duplicates.
pub fn merge_wslenv(existing: &str, vars: &[&str]) -> String {
    let mut parts: Vec<String> = existing.split(':').filter(|s| !s.is_empty()).map(str::to_string).collect();
    for v in vars {
        if !v.is_empty() && !parts.iter().any(|p| p == v) {
            parts.push((*v).to_string());
        }
    }
    parts.join(":")
}

/// Append `vars` to `WSLENV` on a child command while preserving any existing `WSLENV` entries.
pub fn append_wslenv(cmd: &mut tokio::process::Command, vars: &[&str]) {
    let cur = std::env::var("WSLENV").unwrap_or_default();
    let merged = merge_wslenv(&cur, vars);
    if !merged.is_empty() {
        cmd.env("WSLENV", merged);
    }
}

/// Lowercase hex encoding.
pub fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Lowercase hex SHA-256 digest.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex_encode(&Sha256::digest(bytes))
}

// ------------------------------------------------------------------ HTTP & SSRF safety

static HTTP_AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
});

static HTTP_AGENT_NO_REDIRECTS: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(6))
        .timeout(Duration::from_secs(20))
        .redirects(0)
        .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36")
        .build()
});

/// Shared pooled HTTP agent (10s connect, 30s total timeout).
pub fn http_agent() -> &'static ureq::Agent {
    &HTTP_AGENT
}

/// Shared pooled HTTP agent that does not follow redirects automatically (for SSRF-checked hops).
pub fn http_agent_no_redirects() -> &'static ureq::Agent {
    &HTTP_AGENT_NO_REDIRECTS
}

/// Build an HTTP agent with custom timeouts (only for long transfers like updates or backups).
pub fn http_agent_with_timeout(connect: Duration, total: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(connect).timeout(total).build()
}

/// True when `ip` is private, loopback, link-local, unspecified, CGNAT/Tailscale, or multicast.
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_blocked_v4(v4);
            }
            let seg = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg[0] & 0xfe00) == 0xfc00 // fc00::/7 unique local
                || (seg[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation
        }
    }
}

fn is_blocked_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || o[0] == 0 // 0.0.0.0/8
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64.0.0/10 CGNAT / Tailscale
        || (o[0] == 192 && o[1] == 0 && (o[2] == 0 || o[2] == 2))
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // benchmark
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        || o[0] >= 240 // reserved
}

/// Ensure a URL targets a public internet host (not localhost, `.local`, or any private/loopback/
/// link-local IP). When `resolve_dns` is true, also resolves the hostname and rejects any private IP.
pub fn check_public_url(url: &str, resolve_dns: bool) -> Result<(), String> {
    let uri: http::Uri = url.parse().map_err(|_| "Invalid URL".to_string())?;
    let scheme = uri.scheme_str().unwrap_or("");
    if scheme != "http" && scheme != "https" {
        return Err("Only http:// and https:// URLs are allowed".into());
    }
    let host = uri.host().ok_or("URL is missing a host")?;
    let bare = host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    if bare.is_empty() || bare == "localhost" || bare.ends_with(".localhost") || bare.ends_with(".local") || bare.ends_with(".internal") {
        return Err("Private or local addresses are not allowed".into());
    }
    if let Ok(ip) = bare.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err("Private or local IP addresses are not allowed".into());
        }
        return Ok(());
    }
    if resolve_dns {
        let port = uri.port_u16().unwrap_or(if scheme == "https" { 443 } else { 80 });
        let addrs: Vec<_> = (bare.as_str(), port)
            .to_socket_addrs()
            .map_err(|e| format!("Couldn't resolve {bare}: {e}"))?
            .collect();
        if addrs.is_empty() {
            return Err(format!("Couldn't resolve {bare}"));
        }
        for addr in addrs {
            if is_blocked_ip(addr.ip()) {
                return Err("Private or local IP addresses are not allowed".into());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod wsl_path_tests {
    use super::*;
    #[test]
    fn to_wsl() {
        assert_eq!(to_wsl_path(std::path::Path::new(r"C:\Users\me\oBot\x")), "/mnt/c/Users/me/oBot/x");
        assert_eq!(to_wsl_path(std::path::Path::new(r"\\?\D:\a b")), "/mnt/d/a b");
        assert_eq!(to_wsl_path(std::path::Path::new("/home/me")), "/home/me");
    }
    #[test]
    fn from_wsl_non_windows_is_unchanged() {
        if !cfg!(windows) {
            assert_eq!(from_wsl_path("/mnt/c/x"), std::path::PathBuf::from("/mnt/c/x"));
        }
    }

    #[test]
    fn write_private_atomic_sets_0600_and_leaves_no_tmp() {
        let dir = std::env::temp_dir().join(format!("obot-util-priv-{}", new_id()));
        let path = dir.join("secret.json");
        write_private_atomic(&path, b"first").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        write_private_atomic(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1, "no leftover tmp files");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_in_workdir_blocks_traversal_and_symlinks() {
        let base = std::env::temp_dir().join(format!("obot-util-jail-{}", new_id()));
        let work = base.join("work");
        let outside = base.join("outside");
        std::fs::create_dir_all(work.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(work.join("sub/ok.txt"), b"ok").unwrap();
        std::fs::write(outside.join("secret.txt"), b"nope").unwrap();

        assert!(resolve_in_workdir(&work, "sub/ok.txt").is_ok());
        assert!(resolve_in_workdir(&work, "new_dir/nested/file.txt").is_ok());
        assert!(resolve_in_workdir(&work, "sub/../ok2.txt").is_ok());
        assert!(resolve_in_workdir(&work, "../outside/secret.txt").is_err());
        assert!(resolve_in_workdir(&work, "sub/../../outside/secret.txt").is_err());
        assert!(resolve_in_workdir(&work, outside.join("secret.txt").to_str().unwrap()).is_err());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, work.join("escape_dir")).unwrap();
            std::os::unix::fs::symlink(outside.join("secret.txt"), work.join("escape_file")).unwrap();
            std::os::unix::fs::symlink(outside.join("missing.txt"), work.join("dangling")).unwrap();
            assert!(resolve_in_workdir(&work, "escape_dir/secret.txt").is_err());
            assert!(resolve_in_workdir(&work, "escape_dir/new_file.txt").is_err());
            assert!(resolve_in_workdir(&work, "escape_file").is_err());
            assert!(resolve_in_workdir(&work, "dangling").is_err());
            assert!(resolve_in_workdir(&work, "dangling/x").is_err());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn safe_filename_and_unique_path_and_helpers() {
        assert_eq!(safe_filename("../../etc/passwd"), "passwd");
        assert_eq!(safe_filename("..hidden.txt"), "hidden.txt");
        assert_eq!(safe_filename("a<b>c:d\"e|f?g*h\x00.pdf"), "abcdefgh.pdf");
        assert_eq!(safe_filename("...///   "), "file");

        let dir = std::env::temp_dir().join(format!("obot-util-uniq-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p1 = unique_path(&dir, "report.pdf");
        assert_eq!(p1.file_name().unwrap(), "report.pdf");
        std::fs::write(&p1, b"1").unwrap();
        let p2 = unique_path(&dir, "report.pdf");
        assert_eq!(p2.file_name().unwrap(), "report (2).pdf");
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(json_str(&serde_json::json!({"k": "  hi  "}), "k"), "hi");
        assert_eq!(escape_tag("a<b>c"), "a&lt;b>c");
        assert!(bot_allowed(&None, "b1"));
        assert!(bot_allowed(&Some(vec!["b1".into()]), "b1"));
        assert!(!bot_allowed(&Some(vec!["b2".into()]), "b1"));
        assert_eq!(merge_wslenv("FOO:BAR/p", &["BAR/p", "BAZ/u"]), "FOO:BAR/p:BAZ/u");
        assert_eq!(hex_encode(&[0x0a, 0xff]), "0aff");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn public_url_blocks_loopback_private_and_metadata() {
        for bad in [
            "http://127.0.0.1/a.png",
            "https://[::1]/a.png",
            "http://localhost:7777/a.png",
            "http://169.254.169.254/latest/meta-data",
            "https://10.0.0.5/x",
            "https://192.168.1.1/x",
            "https://172.16.0.1/x",
            "https://100.64.0.1/x",
            "https://[::ffff:127.0.0.1]/x",
            "https://my-host.local/x",
            "file:///etc/passwd",
        ] {
            assert!(check_public_url(bad, false).is_err(), "{bad} should be blocked");
        }
        assert!(check_public_url("https://example.com/pic.png", false).is_ok());
    }
}
