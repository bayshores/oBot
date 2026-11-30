//! Portable export, import, and 1-click remote migration of oBot Bots and data.
//!
//! Lets you move Bots, chats, memories, routines, skills, chat pictures, settings, Vault items
//! and connected accounts from one computer (such as a remote Windows PC) to another (such as
//! your Mac) without breaking Windows DPAPI vs. macOS Keychain encryption or Windows file paths.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::{Config, Secret};
use crate::db::{Bot, Memory, Message, Routine};
use crate::state::Shared;
use crate::util::{now_ms, truncate_chars};

const BUNDLE_VERSION: u32 = 1;
/// Cap individual attached/shown files in a bundle so huge temp artifacts don't stall migration.
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Cap total embedded file bytes across all Bots in one bundle.
const MAX_TOTAL_FILE_BYTES: u64 = 120 * 1024 * 1024;
const MAX_HANDOFF_MSGS: usize = 6;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Bundle {
    pub version: u32,
    pub source_host: String,
    pub source_os: String,
    pub exported_at: i64,
    pub main_bot: Option<String>,
    pub bots: Vec<Bot>,
    pub messages: Vec<Message>,
    pub memories: Vec<Memory>,
    pub routines: Vec<Routine>,
    pub files: Vec<BotFile>,
    pub settings: PortableSettings,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault: Option<PortableVault>,
}

/// A file from a Bot's working folder (`.claude/skills/...`, `shown/...`, `uploads/...`).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct BotFile {
    pub bot_id: String,
    /// Relative forward-slash path inside the Bot's working folder.
    pub rel_path: String,
    pub data_b64: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PortableSettings {
    pub default_model: String,
    pub effort: String,
    pub routine_model: String,
    pub routine_effort: String,
    pub allow_rules: Vec<String>,
    pub auto_review: bool,
    pub review_allow: Vec<String>,
    pub review_ask: Vec<String>,
    pub protected_sites: Vec<String>,
    pub mcp_servers: Vec<Value>,
    pub timezone: String,
    pub prefs: Value,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PortableVault {
    pub auth_mode: String,
    pub api_key: String,
    pub secrets: Vec<PortableSecret>,
    pub logins: Vec<PortableLogin>,
    pub contacts: Vec<crate::logins::Contact>,
    pub accounts: Vec<PortableAccount>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github: Option<PortableGithub>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PortableSecret {
    pub name: String,
    pub value: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bots: Option<Vec<String>>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PortableLogin {
    pub id: String,
    pub sites: Vec<String>,
    pub username: String,
    pub password: String,
    pub hints: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bots: Option<Vec<String>>,
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PortableAccount {
    pub id: String,
    pub provider: String,
    pub email: String,
    pub name: String,
    pub refresh_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bots: Option<Vec<String>>,
    pub added_at: i64,
    pub last_refresh: i64,
    pub needs_reconnect: bool,
    pub scopes: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PortableGithub {
    pub login: String,
    pub name: String,
    pub user_id: i64,
    pub token: String,
    pub scopes: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bots: Option<Vec<String>>,
    pub added_at: i64,
    pub needs_reconnect: bool,
}

/// Extract the folder basename from a Windows (`C:\Users\sam\oBot\Life Admin`) or Unix path.
fn folder_basename(workdir: &str, fallback_name: &str) -> String {
    let last = workdir
        .trim()
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim();
    let candidate = if last.is_empty() || last.ends_with(':') { fallback_name } else { last };
    crate::this_computer::safe_folder_name(candidate)
}

/// Rewrite a Bot's working folder to live under this computer's `workspace_root`, in a folder no
/// other Bot works in (`taken`), e.g. "General Bot 2" when this computer has its own General Bot.
fn local_workdir(workspace_root: &str, bot: &Bot, taken: &[String]) -> String {
    if bot.is_group() {
        return String::new();
    }
    crate::bots::free_dir(Path::new(workspace_root), &folder_basename(&bot.workdir, &bot.name), taken)
        .to_string_lossy()
        .into_owned()
}

/// Validate a relative forward-slash path inside a Bot's folder so a crafted bundle can't escape it.
fn safe_rel_path(rel: &str) -> Option<PathBuf> {
    let rel = rel.trim().replace('\\', "/");
    if rel.is_empty() || rel.starts_with('/') {
        return None;
    }
    let allowed = rel.starts_with(".claude/skills/") || rel.starts_with("shown/") || rel.starts_with("uploads/");
    if !allowed {
        return None;
    }
    let mut out = PathBuf::new();
    for c in Path::new(&rel).components() {
        match c {
            Component::Normal(p) => out.push(p),
            _ => return None,
        }
    }
    Some(out)
}

/// Recursively gather regular files under `base/sub` up to byte caps.
fn collect_dir(bot_id: &str, base: &Path, sub: &str, depth: usize, total: &mut u64, out: &mut Vec<BotFile>) {
    if depth > 5 {
        return;
    }
    let dir = base.join(sub);
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    for entry in rd.flatten() {
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = format!("{sub}/{name}");
        if meta.is_dir() {
            collect_dir(bot_id, base, &rel, depth + 1, total, out);
        } else if meta.is_file() && meta.len() <= MAX_FILE_BYTES && *total + meta.len() <= MAX_TOTAL_FILE_BYTES {
            if let Ok(bytes) = std::fs::read(entry.path()) {
                *total += bytes.len() as u64;
                out.push(BotFile {
                    bot_id: bot_id.to_string(),
                    rel_path: rel,
                    data_b64: B64.encode(&bytes),
                });
            }
        }
    }
}

/// Export all Bots, chats, memories, routines, skills, chat pictures, settings, and (optionally)
/// decrypted Vault/account secrets for safe transfer over HTTPS or local backup.
pub async fn export_bundle(st: &Shared, include_secrets: bool) -> anyhow::Result<Bundle> {
    let cfg = st.config.read().await.clone();
    let bots = st.db.list_bots()?;
    let messages = st.db.all_messages()?;
    let memories = st.db.all_memories()?;
    let routines = st.db.routines_for(None)?;
    let main_bot = st.db.kv_get("main_bot");

    let mut files: Vec<BotFile> = vec![];
    let mut total_bytes = 0u64;
    for b in &bots {
        if b.is_group() || b.workdir.trim().is_empty() {
            continue;
        }
        let work = PathBuf::from(&b.workdir);
        for sub in [".claude/skills", "shown", "uploads"] {
            collect_dir(&b.id, &work, sub, 0, &mut total_bytes, &mut files);
        }
    }

    let settings = PortableSettings {
        default_model: cfg.default_model.clone(),
        effort: cfg.effort.clone(),
        routine_model: cfg.routine_model.clone(),
        routine_effort: cfg.routine_effort.clone(),
        allow_rules: cfg.allow_rules.clone(),
        auto_review: cfg.auto_review,
        review_allow: cfg.review_allow.clone(),
        review_ask: cfg.review_ask.clone(),
        protected_sites: cfg.protected_sites.clone(),
        mcp_servers: cfg.mcp_servers.clone(),
        timezone: cfg.timezone.clone(),
        prefs: cfg.prefs.clone(),
    };

    let vault = if include_secrets {
        let unlocked = |s: &str| !s.is_empty() && !crate::vault::is_locked(s);
        Some(PortableVault {
            auth_mode: cfg.auth_mode.clone(),
            api_key: if unlocked(&cfg.api_key) { cfg.api_key.clone() } else { String::new() },
            secrets: cfg
                .vault
                .iter()
                .filter(|s| unlocked(&s.value))
                .map(|s| PortableSecret {
                    name: s.name.clone(),
                    value: s.value.clone(),
                    description: s.description.clone(),
                    bots: s.bots.clone(),
                })
                .collect(),
            logins: cfg
                .logins
                .iter()
                .filter(|l| unlocked(&l.password))
                .map(|l| PortableLogin {
                    id: l.id.clone(),
                    sites: l.sites.clone(),
                    username: l.username.clone(),
                    password: l.password.clone(),
                    hints: l.hints.clone(),
                    bots: l.bots.clone(),
                    updated_at: l.updated_at,
                })
                .collect(),
            contacts: cfg.contacts.clone(),
            accounts: cfg
                .accounts
                .iter()
                .filter(|a| unlocked(&a.refresh_token))
                .map(|a| PortableAccount {
                    id: a.id.clone(),
                    provider: a.provider.clone(),
                    email: a.email.clone(),
                    name: a.name.clone(),
                    refresh_token: a.refresh_token.clone(),
                    bots: a.bots.clone(),
                    added_at: a.added_at,
                    last_refresh: a.last_refresh,
                    needs_reconnect: a.needs_reconnect,
                    scopes: a.scopes.clone(),
                })
                .collect(),
            github: cfg.github.as_ref().filter(|g| unlocked(&g.token)).map(|g| PortableGithub {
                login: g.login.clone(),
                name: g.name.clone(),
                user_id: g.user_id,
                token: g.token.clone(),
                scopes: g.scopes.clone(),
                bots: g.bots.clone(),
                added_at: g.added_at,
                needs_reconnect: g.needs_reconnect,
            }),
        })
    } else {
        None
    };

    Ok(Bundle {
        version: BUNDLE_VERSION,
        source_host: sysinfo::System::host_name().unwrap_or_else(|| "another computer".into()),
        source_os: sysinfo::System::name().unwrap_or_else(|| std::env::consts::OS.into()),
        exported_at: now_ms(),
        main_bot,
        bots,
        messages,
        memories,
        routines,
        files,
        settings,
        vault,
    })
}

/// Snapshot existing `obot.db` and `config.json` into `<data_dir>/backups/before-import-<ts>/`
/// so nothing is ever lost before importing.
fn backup_existing(data_dir: &Path, config_path: &Path) -> Option<PathBuf> {
    let dir = data_dir.join("backups").join(format!("before-import-{}", now_ms()));
    std::fs::create_dir_all(&dir).ok()?;
    for name in ["obot.db", "oBot.db"] {
        let src = data_dir.join(name);
        if src.is_file() {
            let _ = std::fs::copy(&src, dir.join(name));
        }
    }
    if config_path.is_file() {
        let _ = std::fs::copy(config_path, dir.join("config.json"));
    }
    Some(dir)
}

/// Build a short handoff note from the Bot's most recent messages so its fresh local Claude Code
/// session picks up seamlessly after moving computers.
fn handoff_note(source_host: &str, msgs: &[&Message]) -> String {
    let mut lines: Vec<String> = vec![];
    for m in msgs.iter().rev() {
        if lines.len() >= MAX_HANDOFF_MSGS {
            break;
        }
        if (m.role == "user" || m.role == "bot") && !m.text.trim().is_empty() {
            let who = if m.role == "user" { "User" } else { "You" };
            lines.push(format!("{who}: {}", truncate_chars(m.text.trim(), 500)));
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    lines.reverse();
    format!(
        "Moved from {source_host} to this computer. Your earlier Claude session stayed on {source_host}, \
         so this is a fresh session with all your memories, skills, routines and chat history intact. \
         Last messages before the move:\n{}\n",
        lines.join("\n")
    )
}

/// Merge `bundle` into this computer's database, Bot folders, and `config.json` (re-encrypting
/// any included Vault logins, secrets, and OAuth tokens with this computer's Vault key).
pub async fn import_bundle(st: &Shared, bundle: Bundle, include_secrets: bool) -> Result<Value, String> {
    if bundle.version == 0 || bundle.version > BUNDLE_VERSION {
        return Err(format!("Unsupported backup version ({}). Update oBot and try again.", bundle.version));
    }
    let backup_dir = backup_existing(&st.data_dir, &st.config_path);
    let workspace_root = st.config.read().await.workspace_root.clone();

    let mut bots_imported = 0usize;
    let mut messages_imported = 0usize;
    let mut memories_imported = 0usize;
    let mut routines_imported = 0usize;
    let mut files_imported = 0usize;
    let mut logins_imported = 0usize;
    let mut secrets_imported = 0usize;
    let mut accounts_imported = 0usize;

    let mut workdirs: std::collections::HashMap<String, PathBuf> = std::collections::HashMap::new();
    let mut imported_bot_ids: Vec<String> = vec![];
    // Bot id -> working folder, for every Bot on this computer.
    let mut in_use: std::collections::HashMap<String, String> = st.db.list_bots().unwrap_or_default().into_iter().map(|b| (b.id, b.workdir)).collect();

    for mut b in bundle.bots {
        let taken: Vec<String> = in_use.iter().filter(|(id, _)| **id != b.id).map(|(_, w)| w.clone()).collect();
        let dir = local_workdir(&workspace_root, &b, &taken);
        in_use.insert(b.id.clone(), dir.clone());
        if !b.is_group() && !dir.is_empty() {
            std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't create folder {dir}: {e}"))?;
            workdirs.insert(b.id.clone(), PathBuf::from(&dir));
        }
        b.workdir = dir;
        // Claude Code session files live on the old machine; clear session_id so Mac starts cleanly.
        b.session_id.clear();
        b.running = false;
        b.activity = Value::Null;
        st.db.upsert_bot(&b).map_err(|e| format!("Couldn't save Bot {}: {e}", b.name))?;
        st.db.kv_set(&format!("persona_snap:{}", b.id), "");
        st.db.kv_set(&format!("persona_seen:{}", b.id), "");
        imported_bot_ids.push(b.id.clone());
        bots_imported += 1;
    }

    if let Some(main_id) = &bundle.main_bot {
        if !main_id.is_empty() && st.db.get_bot(main_id).ok().flatten().is_some() {
            st.db.kv_set("main_bot", main_id);
        }
    }

    for m in &bundle.messages {
        if !st.db.has_message(&m.id) {
            st.db.upsert_message(m).map_err(|e| format!("Couldn't save message: {e}"))?;
            messages_imported += 1;
        }
    }

    // Queue a brief context handoff note for each moved non-group Bot with chat history.
    let src_name = if bundle.source_host.trim().is_empty() { "your other computer" } else { bundle.source_host.trim() };
    for id in &imported_bot_ids {
        if workdirs.contains_key(id) {
            let bot_msgs: Vec<&Message> = bundle.messages.iter().filter(|m| &m.bot_id == id).collect();
            let note = handoff_note(src_name, &bot_msgs);
            if !note.is_empty() {
                let key = format!("side_news:{id}");
                if st.db.kv_get(&key).unwrap_or_default().is_empty() {
                    st.db.kv_set(&key, &note);
                }
            }
        }
    }

    for mem in &bundle.memories {
        if !st.db.has_memory(&mem.id) {
            st.db.add_memory(mem).map_err(|e| format!("Couldn't save memory: {e}"))?;
            memories_imported += 1;
        }
    }

    let existing_routines: std::collections::HashSet<String> = st
        .db
        .routines_for(None)
        .unwrap_or_default()
        .into_iter()
        .map(|r| r.id)
        .collect();
    for r in &bundle.routines {
        if !existing_routines.contains(&r.id) {
            st.db.upsert_routine(r).map_err(|e| format!("Couldn't save routine {}: {e}", r.name))?;
            routines_imported += 1;
        }
    }

    for f in &bundle.files {
        let Some(work) = workdirs.get(&f.bot_id) else { continue };
        let Some(rel) = safe_rel_path(&f.rel_path) else { continue };
        let Ok(bytes) = B64.decode(&f.data_b64) else { continue };
        if bytes.len() as u64 > MAX_FILE_BYTES {
            continue;
        }
        let dest = work.join(&rel);
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::write(&dest, &bytes).is_ok() {
            files_imported += 1;
        }
    }

    // Merge portable settings & (optionally) Vault/accounts, then save so local Vault key re-encrypts them.
    {
        let mut cfg = st.config.write().await;
        merge_settings(&mut cfg, &bundle.settings);
        if include_secrets {
            if let Some(v) = &bundle.vault {
                if v.auth_mode == "api_key" && !v.api_key.is_empty() && cfg.api_key.is_empty() {
                    cfg.auth_mode = "api_key".into();
                    cfg.api_key = v.api_key.clone();
                }
                for s in &v.secrets {
                    if !s.name.is_empty() && !cfg.vault.iter().any(|x| x.name == s.name) {
                        cfg.vault.push(Secret {
                            name: s.name.clone(),
                            value: s.value.clone(),
                            description: s.description.clone(),
                            bots: s.bots.clone(),
                        });
                        secrets_imported += 1;
                    }
                }
                for l in &v.logins {
                    let exists = cfg.logins.iter().any(|x| x.id == l.id || (x.sites == l.sites && x.username == l.username));
                    if !exists {
                        cfg.logins.push(crate::logins::Login {
                            id: l.id.clone(),
                            sites: l.sites.clone(),
                            username: l.username.clone(),
                            password: l.password.clone(),
                            hints: l.hints.clone(),
                            bots: l.bots.clone(),
                            updated_at: l.updated_at,
                        });
                        logins_imported += 1;
                    }
                }
                for c in &v.contacts {
                    if !cfg.contacts.iter().any(|x| x.id == c.id) {
                        cfg.contacts.push(c.clone());
                    }
                }
                for a in &v.accounts {
                    let exists = cfg.accounts.iter().any(|x| x.id == a.id || (x.provider == a.provider && x.email.eq_ignore_ascii_case(&a.email)));
                    if !exists {
                        cfg.accounts.push(crate::accounts::Account {
                            id: a.id.clone(),
                            provider: a.provider.clone(),
                            email: a.email.clone(),
                            name: a.name.clone(),
                            refresh_token: a.refresh_token.clone(),
                            bots: a.bots.clone(),
                            added_at: a.added_at,
                            last_refresh: a.last_refresh,
                            needs_reconnect: a.needs_reconnect,
                            scopes: a.scopes.clone(),
                        });
                        accounts_imported += 1;
                    }
                }
                if cfg.github.is_none() {
                    if let Some(g) = &v.github {
                        cfg.github = Some(crate::github::Connection {
                            login: g.login.clone(),
                            name: g.name.clone(),
                            user_id: g.user_id,
                            token: g.token.clone(),
                            scopes: g.scopes.clone(),
                            bots: g.bots.clone(),
                            added_at: g.added_at,
                            needs_reconnect: g.needs_reconnect,
                        });
                        accounts_imported += 1;
                    }
                }
            }
        }
    }
    st.save_config().await.map_err(|e| format!("Couldn't save settings: {e}"))?;

    let settings = st.config.read().await.settings_json();
    st.emit("settings.updated", json!({ "settings": settings }));
    st.emit("routines.updated", json!({}));
    st.emit("memories.updated", json!({}));
    for id in &imported_bot_ids {
        st.emit_bot(id).await;
    }

    Ok(json!({
        "ok": true,
        "source_host": bundle.source_host,
        "bots": bots_imported,
        "messages": messages_imported,
        "memories": memories_imported,
        "routines": routines_imported,
        "files": files_imported,
        "logins": logins_imported,
        "secrets": secrets_imported,
        "accounts": accounts_imported,
        "backup_dir": backup_dir.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
    }))
}

fn merge_settings(cfg: &mut Config, s: &PortableSettings) {
    if cfg.default_model.is_empty() && !s.default_model.is_empty() {
        cfg.default_model = s.default_model.clone();
    }
    if !s.effort.is_empty() && crate::config::EFFORTS.contains(&s.effort.as_str()) {
        cfg.effort = s.effort.clone();
    }
    if cfg.routine_model.is_empty() && !s.routine_model.is_empty() {
        cfg.routine_model = s.routine_model.clone();
    }
    if !s.routine_effort.is_empty() && crate::config::EFFORTS.contains(&s.routine_effort.as_str()) {
        cfg.routine_effort = s.routine_effort.clone();
    }
    for r in &s.allow_rules {
        if crate::config::usable_rule(r) && !cfg.allow_rules.contains(r) {
            cfg.allow_rules.push(r.clone());
        }
    }
    for r in &s.review_allow {
        if !r.trim().is_empty() && !cfg.review_allow.contains(r) && cfg.review_allow.len() < 20 {
            cfg.review_allow.push(r.clone());
        }
    }
    for r in &s.review_ask {
        if !r.trim().is_empty() && !cfg.review_ask.contains(r) && cfg.review_ask.len() < 20 {
            cfg.review_ask.push(r.clone());
        }
    }
    for site in &s.protected_sites {
        if !site.trim().is_empty() && !cfg.protected_sites.contains(site) {
            cfg.protected_sites.push(site.clone());
        }
    }
    for srv in &s.mcp_servers {
        let name = srv.get("name").and_then(Value::as_str).unwrap_or("");
        if !name.is_empty() && !cfg.mcp_servers.iter().any(|x| x.get("name").and_then(Value::as_str) == Some(name)) {
            cfg.mcp_servers.push(srv.clone());
        }
    }
    if cfg.timezone.is_empty() && !s.timezone.is_empty() {
        cfg.timezone = s.timezone.clone();
    }
    if let (Some(dst), Some(src)) = (cfg.prefs.as_object_mut(), s.prefs.as_object()) {
        for (k, v) in src {
            if !dst.contains_key(k) {
                dst.insert(k.clone(), v.clone());
            }
        }
    }
}

/// Pull a bundle directly from this app's saved remote computer (e.g. your Windows PC over
/// Tailscale HTTPS) and import it into this computer. `code`: a pairing code made on that computer
/// itself, which it needs before it sends passwords and logins.
pub async fn import_from_remote(st: &Shared, include_secrets: bool, code: &str) -> Result<Value, String> {
    let conn = st.config.read().await.connection.clone();
    let url = conn.url.trim().trim_end_matches('/').to_string();
    let token = conn.token.trim().to_string();
    if url.is_empty() || token.is_empty() {
        return Err("No remote computer is paired with this app. Pair it first, or import a backup file instead.".into());
    }
    let endpoint = format!("{url}/api/export?include_secrets={}", if include_secrets { "1" } else { "0" });
    let code = code.trim().to_string();
    let bundle: Bundle = tokio::task::spawn_blocking(move || {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .build();
        let resp = match agent.get(&endpoint).set("Authorization", &format!("Bearer {token}")).set(crate::api::EXPORT_CODE_HEADER, &code).call() {
            Ok(r) => r,
            Err(ureq::Error::Status(404, _)) => {
                return Err("Your other computer is running an older version of oBot. Update it first in Settings › Updates, then try again.".into());
            }
            Err(ureq::Error::Status(401, _)) => {
                return Err("This computer isn't paired with that PC anymore. Pair it again in Settings › Computer.".into());
            }
            // The other computer's own sentence (the code for passwords is missing or wrong).
            Err(ureq::Error::Status(403, r)) => {
                let v: Value = r.into_json().unwrap_or_default();
                return Err(v["error"].as_str().unwrap_or("The other computer refused to send its data.").to_string());
            }
            Err(e) => return Err(format!("Couldn't reach the other computer: {e}")),
        };
        resp.into_json::<Bundle>().map_err(|e| format!("Couldn't read the exported data: {e}"))
    })
    .await
    .map_err(|e| e.to_string())??;
    import_bundle(st, bundle, include_secrets).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_workdirs_rewrite_to_local_mac_paths() {
        let bot = Bot {
            id: "b1".into(),
            name: "Life Admin".into(),
            workdir: r"C:\Users\sean\oBot\Life Admin".into(),
            color: "violet".into(),
            shape: "ball".into(),
            instructions: String::new(),
            model: String::new(),
            hidden: false,
            created_at: 0,
            updated_at: 0,
            last_preview: String::new(),
            unread: 0,
            running: false,
            activity: Value::Null,
            session_id: "win-session-123".into(),
            label: String::new(),
            pinned: false,
            notifications: true,
            main: false,
            conversation_id: String::new(),
            kind: String::new(),
            members: vec![],
        };
        let got = local_workdir("/Users/sean/oBot", &bot, &[]);
        assert_eq!(got, "/Users/sean/oBot/Life Admin");
        // This computer already has a Bot working in that folder: the moved one gets its own.
        let got = local_workdir("/Users/sean/oBot", &bot, &["/Users/sean/oBot/Life Admin".into()]);
        assert_eq!(got, "/Users/sean/oBot/Life Admin 2");
    }

    #[test]
    fn rel_path_blocks_traversal_and_unsafe_dirs() {
        assert!(safe_rel_path(".claude/skills/report/SKILL.md").is_some());
        assert!(safe_rel_path("shown/pic.png").is_some());
        assert!(safe_rel_path("uploads/doc.pdf").is_some());
        assert!(safe_rel_path("../evil.sh").is_none());
        assert!(safe_rel_path(".claude/skills/../../.ssh/id_rsa").is_none());
        assert!(safe_rel_path("/etc/passwd").is_none());
        assert!(safe_rel_path(".claude/settings.json").is_none());
    }

    #[tokio::test]
    async fn export_and_import_round_trip_is_idempotent_and_preserves_vault() {
        let base = std::env::temp_dir().join(format!("obot-backup-test-{}", crate::util::new_id()));
        let src_dir = base.join("win");
        let dst_dir = base.join("mac");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        let src = crate::state::test_state(&src_dir);
        let src_work = src_dir.join("bots").join("Life Admin");
        std::fs::create_dir_all(&src_work).unwrap();
        crate::skills::save(src_work.to_str().unwrap(), "weekly-plan", "Plan the week", "Step 1: check calendar").unwrap();
        std::fs::create_dir_all(src_work.join("shown")).unwrap();
        std::fs::write(src_work.join("shown/chart.png"), b"PNGDATA").unwrap();

        let bot = Bot {
            id: "bot-1".into(),
            name: "Life Admin".into(),
            color: "violet".into(),
            shape: "ball".into(),
            instructions: "Be brief.".into(),
            model: String::new(),
            hidden: false,
            created_at: 100,
            updated_at: 200,
            last_preview: "All set!".into(),
            unread: 0,
            running: false,
            activity: Value::Null,
            workdir: src_work.to_string_lossy().into_owned(),
            session_id: "old-win-session".into(),
            label: "Daily help".into(),
            pinned: true,
            notifications: true,
            main: true,
            conversation_id: String::new(),
            kind: String::new(),
            members: vec![],
        };
        src.db.upsert_bot(&bot).unwrap();
        src.db.kv_set("main_bot", "bot-1");
        src.db
            .upsert_message(&Message {
                id: "m1".into(),
                bot_id: "bot-1".into(),
                role: "user".into(),
                text: "Remind me about Friday".into(),
                html: String::new(),
                status: "done".into(),
                meta: json!({}),
                created_at: 150,
            })
            .unwrap();
        src.db
            .add_memory(&Memory { id: "mem1".into(), bot_id: Some("bot-1".into()), text: "Likes tea".into(), created_at: 160, tier: crate::db::PROFILE.into() })
            .unwrap();
        src.db
            .upsert_routine(&Routine {
                id: "r1".into(),
                bot_id: "bot-1".into(),
                name: "Morning brief".into(),
                prompt: "Check mail".into(),
                schedule: json!({"kind": "daily", "hour": 8, "minute": 0}),
                enabled: true,
                created_at: 170,
                ..Default::default()
            })
            .unwrap();
        {
            let mut cfg = src.config.write().await;
            cfg.vault.push(Secret { name: "MY_KEY".into(), value: "top-secret-123".into(), description: "API".into(), bots: None });
            cfg.logins.push(crate::logins::Login {
                id: "l1".into(),
                sites: vec!["example.com".into()],
                username: "sean".into(),
                password: "pw!".into(),
                hints: String::new(),
                bots: None,
                updated_at: 180,
            });
            cfg.protected_sites = vec!["teams.microsoft.com".into()];
        }

        let bundle = export_bundle(&src, true).await.unwrap();
        assert_eq!(bundle.bots.len(), 1);
        assert_eq!(bundle.messages.len(), 1);
        assert_eq!(bundle.memories.len(), 1);
        assert_eq!(bundle.routines.len(), 1);
        assert!(bundle.files.iter().any(|f| f.rel_path == ".claude/skills/weekly-plan/SKILL.md"));
        assert!(bundle.files.iter().any(|f| f.rel_path == "shown/chart.png"));

        let dst = crate::state::test_state(&dst_dir);
        dst.config.write().await.workspace_root = dst_dir.join("oBot").to_string_lossy().into_owned();
        let res = import_bundle(&dst, bundle.clone(), true).await.unwrap();
        assert_eq!(res["bots"], 1);
        assert_eq!(res["messages"], 1);
        assert_eq!(res["memories"], 1);
        assert_eq!(res["routines"], 1);
        assert_eq!(res["logins"], 1);
        assert_eq!(res["secrets"], 1);
        assert!(PathBuf::from(res["backup_dir"].as_str().unwrap()).is_dir());

        let moved = dst.db.get_bot("bot-1").unwrap().unwrap();
        assert_eq!(moved.workdir, dst_dir.join("oBot").join("Life Admin").to_string_lossy());
        assert!(moved.session_id.is_empty(), "old machine's Claude session_id must be cleared");
        assert!(PathBuf::from(&moved.workdir).join(".claude/skills/weekly-plan/SKILL.md").is_file());
        assert!(PathBuf::from(&moved.workdir).join("shown/chart.png").is_file());
        assert!(dst.db.kv_get("side_news:bot-1").unwrap_or_default().contains("Remind me about Friday"));

        let dst_cfg = dst.config.read().await.clone();
        assert_eq!(dst_cfg.vault[0].value, "top-secret-123");
        assert_eq!(dst_cfg.logins[0].password, "pw!");
        assert_eq!(dst_cfg.protected_sites, vec!["teams.microsoft.com".to_string()]);

        // Re-importing the exact same bundle must not duplicate messages, memories, routines, or logins.
        let res2 = import_bundle(&dst, bundle, true).await.unwrap();
        assert_eq!(res2["messages"], 0);
        assert_eq!(res2["memories"], 0);
        assert_eq!(res2["routines"], 0);
        assert_eq!(res2["logins"], 0);
        assert_eq!(res2["secrets"], 0);

        let _ = std::fs::remove_dir_all(&base);
    }
}
