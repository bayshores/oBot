//! Claude Code process setup: macOS/WSL sandboxing, MCP config, hooks, env/WSLENV, and interrupts.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::anyhow;
use serde_json::{json, Value};
use tokio::process::Command;

use crate::config::Config;
use crate::db::Bot;
use crate::persona::{cache_ms, device_note, persona, persona_keys, stable_persona, uses_api_key};
use crate::routine_run::SIDE_SESSION;
use crate::runner::{chat_model, TurnMode};
use crate::state::Shared;
use crate::util::{append_wslenv, hide_console, write_private_atomic};

/// Tokens a conversation may reach before Claude Code summarizes its older messages.
pub(crate) const COMPACT_WINDOW: u32 = 150_000;

/// Claude Code's setting for how long a finished run waits for background work.
pub(crate) const HELPER_WAIT: &str = "CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS";

/// A run that writes nothing for this long is stopped. Longer than Claude Code's own 10-minute
/// limit for one shell command, so a slow command is never cut off by this.
#[cfg(not(test))]
pub(crate) const STUCK_MS: u64 = 15 * 60 * 1000;
#[cfg(test)]
pub(crate) const STUCK_MS: u64 = 1500;

/// Public code, skill and package hosts sandboxed shell commands may download from.
/// Claude Code's sandbox blocks every unlisted host silently in `-p` mode (no interactive prompt).
const SANDBOX_ALLOWED_DOMAINS: &[&str] = &[
    "github.com",
    "*.github.com",
    "*.githubusercontent.com",
    "gitlab.com",
    "*.gitlab.com",
    "codeberg.org",
    "registry.npmjs.org",
    "pypi.org",
    "files.pythonhosted.org",
    "crates.io",
    "static.crates.io",
    "skills.sh",
    "*.skills.sh",
    "clawhub.ai",
    "*.clawhub.ai",
];

/// Claude Code's native macOS Seatbelt sandbox settings: shell commands can write only in the Bot's
/// folder, temp folders, and the user's opened project folders (`this_computer.folders`), and can't
/// read oBot's own data (except the Bot's own skills) or private keys/logins (except the user's
/// installed Claude skills). `auto_allow`: sandboxed commands run without asking (not under "Never allow").
pub(crate) fn mac_sandbox_setting(data_dir: &Path, bot_id: &str, folders: &[String], auto_allow: bool) -> Value {
    let allow_write: Vec<String> = folders
        .iter()
        .filter_map(|f| crate::this_computer::check_folder(f, data_dir).ok())
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let mut deny_read = data_deny_read(data_dir, bot_id);
    if let Some(home) = dirs::home_dir() {
        for dot in crate::this_computer::PRIVATE_DOTS {
            if dot == ".claude" {
                deny_read.extend(claude_deny_read(&home));
            } else {
                deny_read.push(home.join(dot).to_string_lossy().into_owned());
            }
        }
    }
    json!({
        "enabled": true,
        "autoAllowBashIfSandboxed": auto_allow,
        "filesystem": {
            "allowWrite": allow_write,
            "denyRead": deny_read,
        },
        "network": {
            "allowedDomains": SANDBOX_ALLOWED_DOMAINS,
        }
    })
}

/// Deny every entry in `dir` (existing or listed in `known`) except `keep`.
/// Claude Code can't reopen a folder inside a denied one, so siblings are listed one by one.
fn deny_all_but(dir: &Path, keep: &[&str], known: &[&str], out: &mut Vec<String>) {
    let mut names: BTreeSet<String> = known.iter().map(|s| s.to_string()).collect();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        names.insert(e.file_name().to_string_lossy().into_owned());
    }
    for k in keep {
        names.remove(*k);
    }
    out.extend(names.into_iter().map(|n| dir.join(n).to_string_lossy().into_owned()));
}

/// oBot's data folder for sandboxed commands: everything in it (settings, Vault key, chats, other
/// Bots' files) is unreadable except `bots/<bot_id>/skills-plugin`, where the Bot's skill scripts
/// run from.
fn data_deny_read(data_dir: &Path, bot_id: &str) -> Vec<String> {
    let data = data_dir.canonicalize().unwrap_or_else(|_| data_dir.to_path_buf());
    let mut out = Vec::new();
    let known = [
        "config.json", "vault.key", "pairing.json", "obot.db", "obot.db-wal",
        "obot.db-shm", "backups", "groups", "pages", "this-computer",
    ];
    deny_all_but(&data, &["bots"], &known, &mut out);
    deny_all_but(&data.join("bots"), &[bot_id], &[], &mut out);
    deny_all_but(
        &data.join("bots").join(bot_id),
        &["skills-plugin"],
        &["mcp.json", "persona.md", "memory-backup.json", "run-settings.json"],
        &mut out,
    );
    out
}

/// The user's `~/.claude` for sandboxed commands: credentials, settings, chat history, hooks,
/// projects and plugin data stay unreadable, while `skills`, `plugins/cache` and
/// `plugins/marketplaces` stay readable so Bots can use skills the user already installed.
fn claude_deny_read(home: &Path) -> Vec<String> {
    let claude = home.join(".claude");
    let mut out = Vec::new();
    let claude_known = [
        ".credentials.json", "settings.json", "settings.local.json", ".claude.json", "CLAUDE.md",
        "history.jsonl", "projects", "sessions", "session-env", "hooks", "backups", "ssh",
        "debug", "telemetry", "cache", "stats-cache.json", "mcp-needs-auth-cache.json",
    ];
    let plugins_known = [
        "data", "store", "installed_plugins.json", "known_marketplaces.json",
        "blocklist.json", "synced", ".install-manifests",
    ];
    deny_all_but(&claude, &["skills", "plugins"], &claude_known, &mut out);
    deny_all_but(&claude.join("plugins"), &["cache", "marketplaces"], &plugins_known, &mut out);
    out
}

/// The user's "Always allow" rules (Settings › Permissions) as the `permissions` part of the run's
/// settings file.
fn allow_rules_setting(rules: &[String]) -> Value {
    json!({ "allow": rules.iter().filter(|r| crate::config::usable_rule(r)).collect::<Vec<_>>() })
}

/// The user message as Claude Code's `--input-format stream-json` expects it: one JSON line.
pub(crate) fn stdin_message(text: &str) -> String {
    format!("{}\n", json!({ "type": "user", "message": { "role": "user", "content": text } }))
}

/// Ask a running Claude Code child process to end the turn cleanly.
pub(crate) fn interrupt(pid: Option<u32>) {
    let Some(pid) = pid else { return };
    #[cfg(windows)]
    {
        let mut c = std::process::Command::new("taskkill");
        c.args(["/PID", &pid.to_string(), "/T", "/F"]);
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
        let _ = c.status();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("kill").args(["-INT", &pid.to_string()]).status();
    }
}

/// Build the configured Claude Code `Command` and any setup-change note to prepend to the prompt.
pub(crate) fn build_command(
    state: &Shared,
    bot: &Bot,
    mode: &TurnMode,
    cfg: &Config,
    claude: &PathBuf,
    resume: bool,
) -> anyhow::Result<(Command, String)> {
    let bot_dir = state.data_dir.join("bots").join(&bot.id);
    std::fs::create_dir_all(&bot_dir)?;
    std::fs::create_dir_all(&bot.workdir)?;

    let wsl = cfg!(windows) && cfg.runner == "wsl";
    let p = |path: &Path| if wsl { crate::util::to_wsl_path(path) } else { path.to_string_lossy().into_owned() };
    let group = mode.group_id();

    let persona_path = bot_dir.join("persona.md");
    let mut current = persona(state, bot, cfg);
    if let Some(g) = group {
        current.push_str(&crate::group::persona(state, g, bot));
    }
    if wsl {
        current = current.replace(&bot.workdir, &crate::util::to_wsl_path(Path::new(&bot.workdir)));
    }
    let session = match mode {
        TurnMode::Group { group_id } => state.db.kv_get(&crate::group::session_key(group_id, &bot.id)).unwrap_or_default(),
        TurnMode::Routine(_) => state.db.kv_get(&format!("{SIDE_SESSION}{}", bot.id)).unwrap_or_default(),
        TurnMode::Main { .. } | TurnMode::IdleCompact => bot.session_id.clone(),
    };
    let (persona_text, change_note) = match mode {
        TurnMode::Routine(_) => (current, String::new()),
        TurnMode::IdleCompact => {
            let snap = state.db.kv_get(&persona_keys(&bot.id, None).0).filter(|s| !s.is_empty());
            (snap.ok_or_else(|| anyhow!("the conversation's instructions weren't saved"))?, String::new())
        }
        TurnMode::Main { .. } | TurnMode::Group { .. } => {
            let resuming = resume && !session.is_empty();
            let (text, note) = stable_persona(state, bot, group, current, resuming, cache_ms(cfg));
            (text, format!("{note}{}", device_note(state, cfg, bot, group, resuming)))
        }
    };
    std::fs::write(&persona_path, persona_text)?;

    let mut args: Vec<String> = vec![
        "-p".into(),
        "--input-format".into(),
        "stream-json".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--include-partial-messages".into(),
        "--append-system-prompt-file".into(),
        p(&persona_path),
        "--system-prompt-snapshot".into(),
        "off".into(),
    ];
    if resume && !session.is_empty() {
        args.push("--resume".into());
        args.push(session);
    }
    let (model, effort) = match mode.routine() {
        Some(rt) => (rt.model.clone(), rt.effort.as_str()),
        None => (chat_model(bot, cfg), cfg.effort.as_str()),
    };
    args.push("--model".into());
    args.push(model);
    let effort = if crate::config::EFFORTS.contains(&effort) { effort } else { crate::config::DEFAULT_EFFORT };
    args.push("--effort".into());
    args.push(effort.into());

    let perm_mode = match cfg.permission_mode.as_str() {
        "auto" => "auto",
        "accept_edits" => "acceptEdits",
        "allow_all" => "bypassPermissions",
        "never" => "dontAsk",
        _ => "default",
    };
    args.push("--permission-mode".into());
    args.push(perm_mode.into());

    // oBot's own MCP server: approvals + oBot tools.
    let mcp_path = bot_dir.join("mcp.json");
    let mut servers = serde_json::Map::new();
    for srv in &cfg.mcp_servers {
        let Some(name) = srv.get("name").and_then(Value::as_str) else { continue };
        if name.is_empty() || name == "obot" {
            continue;
        }
        let entry = if srv.get("type").and_then(Value::as_str) == Some("http") {
            json!({"type": "http", "url": srv.get("url").cloned().unwrap_or(json!("")),
                   "headers": srv.get("headers").cloned().unwrap_or(json!({}))})
        } else {
            json!({"type": "stdio", "command": srv.get("command").cloned().unwrap_or(json!("")),
                   "args": srv.get("args").cloned().unwrap_or(json!([])),
                   "env": srv.get("env").cloned().unwrap_or(json!({}))})
        };
        servers.insert(name.to_string(), entry);
    }
    let mut helper_env = json!({
        "OBOT_URL": format!("http://127.0.0.1:{}", state.port),
        "OBOT_TOKEN": cfg.token,
        "OBOT_BOT_ID": bot.id,
    });
    if wsl {
        helper_env["WSLENV"] = json!("OBOT_URL:OBOT_TOKEN:OBOT_BOT_ID");
    }
    servers.insert("obot".into(), json!({
        "type": "stdio",
        "command": p(&state.self_exe),
        "args": ["mcp-approve"],
        "env": helper_env,
    }));
    let mcp = json!({ "mcpServers": servers });
    write_private_atomic(&mcp_path, &serde_json::to_vec_pretty(&mcp)?)?;
    args.push("--mcp-config".into());
    args.push(p(&mcp_path));
    args.push("--strict-mcp-config".into());
    args.push("--setting-sources=".into());

    match crate::skills::build_plugin(&bot.workdir, &bot_dir) {
        Ok(Some(dir)) => {
            args.push("--plugin-dir".into());
            args.push(p(&dir));
        }
        Ok(None) => {}
        Err(e) => tracing::warn!("couldn't prepare the skills of bot {}: {e}", bot.id),
    }

    let arg = |s: String| if s.contains(' ') { format!("\"{s}\"") } else { s };
    let hook = |event: &str| {
        let mut c = format!(
            "{} hook {event} --config {}",
            arg(p(&state.self_exe).replace('\\', "/")),
            arg(p(&mcp_path).replace('\\', "/"))
        );
        if wsl {
            c.push_str(&format!(" --distro {}", arg(cfg.wsl_distro.clone())));
        }
        json!([{ "hooks": [{ "type": "command", "command": c, "timeout": 30 }] }])
    };
    let mut after_ask = hook("after-ask");
    after_ask[0]["matcher"] = json!(crate::tools::after_ask_matcher());
    let mut settings = json!({
        "autoCompactEnabled": true,
        "skillOverrides": { "dataviz": "off" },
        "hooks": { "Stop": hook("stop"), "PreCompact": hook("precompact"), "PostToolUse": after_ask },
        "permissions": allow_rules_setting(&cfg.allow_rules)
    });
    let auto_allow = perm_mode != "dontAsk";
    if wsl {
        settings["sandbox"] = json!({
            "enabled": true,
            "autoAllowBashIfSandboxed": auto_allow,
            "network": { "allowedDomains": SANDBOX_ALLOWED_DOMAINS }
        });
    } else if cfg!(target_os = "macos") && cfg.mac_sandbox {
        settings["sandbox"] = mac_sandbox_setting(&state.data_dir, &bot.id, &cfg.this_computer.folders, auto_allow);
    }
    if cfg!(target_os = "macos") {
        for f in &cfg.this_computer.folders {
            if let Ok(real) = crate::this_computer::check_folder(f, &state.data_dir) {
                args.push("--add-dir".into());
                args.push(real.to_string_lossy().into_owned());
            }
        }
    }
    let settings_path = bot_dir.join("run-settings.json");
    std::fs::write(&settings_path, serde_json::to_vec_pretty(&settings)?)?;
    let _ = std::fs::remove_file(bot_dir.join("sandbox-settings.json"));
    args.push("--settings".into());
    args.push(p(&settings_path));
    if perm_mode != "bypassPermissions" {
        args.push("--permission-prompt-tool".into());
        args.push("mcp__obot__approve".into());
    }
    args.push("--disallowedTools".into());
    args.push("AskUserQuestion".into());
    args.push("--allowedTools".into());
    args.push("mcp__obot".into());

    let mut cmd = if wsl {
        let mut c = Command::new("wsl.exe");
        c.args(["-d", &cfg.wsl_distro, "--cd", &bot.workdir, "--exec", "sh", "-c", r#"exec "$HOME/.local/bin/claude" "$@""#, "claude"]);
        c.args(&args);
        c
    } else {
        let mut c = Command::new(claude);
        c.args(&args);
        c
    };
    cmd.current_dir(&bot.workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("OBOT", "1");
    if std::env::var_os("CLAUDE_CODE_AUTO_COMPACT_WINDOW").is_none() {
        cmd.env("CLAUDE_CODE_AUTO_COMPACT_WINDOW", COMPACT_WINDOW.to_string());
    }
    if std::env::var_os(HELPER_WAIT).is_none() {
        cmd.env(HELPER_WAIT, "0");
    }

    if uses_api_key(cfg) {
        cmd.env("ANTHROPIC_API_KEY", &cfg.api_key);
    } else {
        cmd.env_remove("ANTHROPIC_API_KEY").env_remove("ANTHROPIC_AUTH_TOKEN");
    }
    let mut passed: Vec<String> = vec!["OBOT".into(), "CLAUDE_CODE_AUTO_COMPACT_WINDOW".into(), HELPER_WAIT.into()];
    if uses_api_key(cfg) {
        passed.push("ANTHROPIC_API_KEY".into());
    }
    for s in crate::vault::for_bot(cfg, &bot.id) {
        cmd.env(s.name.trim(), &s.value);
        passed.push(s.name.trim().to_string());
    }
    if wsl {
        let refs: Vec<&str> = passed.iter().map(String::as_str).collect();
        append_wslenv(&mut cmd, &refs);
    }
    hide_console(&mut cmd);
    Ok((cmd, change_note))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::new_id;

    #[test]
    fn allow_rules_go_in_the_settings_file() {
        let rules = vec!["Bash(npm test)".to_string(), "Bash(cat <<EOF\nx\nEOF)".to_string(), "WebFetch".to_string()];
        assert_eq!(allow_rules_setting(&rules), json!({ "allow": ["Bash(npm test)", "WebFetch"] }));
        assert_eq!(allow_rules_setting(&[]), json!({ "allow": [] }));
    }

    #[test]
    fn message_goes_in_as_one_json_line() {
        let line = stdin_message("hi \"there\"\nsecond line");
        assert!(line.ends_with('\n') && line.matches('\n').count() == 1);
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(v["type"], "user");
        assert_eq!(v["message"]["content"], "hi \"there\"\nsecond line");
    }

    #[test]
    fn mac_sandbox_setting_allows_valid_folders_and_denies_data_and_keys() {
        let base = std::env::temp_dir().join(format!("obot-mac-sb-{}", new_id()));
        let data = base.join("data");
        let proj = base.join("project");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&proj).unwrap();

        std::fs::create_dir_all(data.join("bots/me/skills-plugin/skills/letter/scripts")).unwrap();
        std::fs::create_dir_all(data.join("bots/other")).unwrap();
        std::fs::write(data.join("bots/me/mcp.json"), "{}").unwrap();
        std::fs::write(data.join("notes-made-later.txt"), "").unwrap();

        let s = mac_sandbox_setting(
            &data,
            "me",
            &[
                proj.to_string_lossy().into_owned(),
                data.to_string_lossy().into_owned(),
                "/nonexistent-obot-test-dir".into(),
            ],
            true,
        );
        assert_eq!(s["enabled"], true);
        assert_eq!(s["autoAllowBashIfSandboxed"], true);
        let allow: Vec<&str> = s["filesystem"]["allowWrite"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        let proj_real = proj.canonicalize().unwrap().to_string_lossy().into_owned();
        let data_real = data.canonicalize().unwrap();
        assert_eq!(allow, vec![proj_real.as_str()]);
        let deny: Vec<&str> = s["filesystem"]["denyRead"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        let denied = |rel: &str| deny.contains(&data_real.join(rel).to_string_lossy().as_ref());
        for rel in [
            "config.json", "vault.key", "obot.db", "obot.db-wal", "notes-made-later.txt",
            "bots/other", "bots/me/mcp.json", "bots/me/persona.md",
        ] {
            assert!(denied(rel), "{rel} must be denied");
        }
        assert!(!deny.iter().any(|p| data_real.join("bots/me/skills-plugin").starts_with(p)), "{deny:?}");
        assert!(deny.iter().any(|p| Path::new(p).ends_with(".ssh")));
        let domains: Vec<&str> = s["network"]["allowedDomains"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(domains.contains(&"github.com") && domains.contains(&"*.github.com") && domains.contains(&"*.githubusercontent.com"));
        assert!(!domains.contains(&"*"));
        assert_eq!(mac_sandbox_setting(&data, "me", &[], false)["autoAllowBashIfSandboxed"], false);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn claude_deny_read_keeps_skills_and_plugins_open_and_blocks_secrets() {
        let home = std::env::temp_dir().join(format!("obot-claude-sb-{}", new_id()));
        std::fs::create_dir_all(home.join(".claude/skills/humanizer")).unwrap();
        std::fs::create_dir_all(home.join(".claude/plugins/cache/watermarks-remover")).unwrap();
        std::fs::create_dir_all(home.join(".claude/plugins/marketplaces/watermarks-remover")).unwrap();
        std::fs::create_dir_all(home.join(".claude/plugins/data/secret-plugin")).unwrap();
        std::fs::write(home.join(".claude/settings.json"), "{}").unwrap();
        std::fs::write(home.join(".claude/custom-secret.txt"), "shh").unwrap();

        let deny = claude_deny_read(&home);
        let blocked = |rel: &str| deny.iter().any(|p| home.join(rel).starts_with(p));
        for rel in [
            ".claude/settings.json",
            ".claude/.credentials.json",
            ".claude/history.jsonl",
            ".claude/projects",
            ".claude/custom-secret.txt",
            ".claude/plugins/data/secret-plugin",
            ".claude/plugins/installed_plugins.json",
        ] {
            assert!(blocked(rel), "{rel} must be denied: {deny:?}");
        }
        for rel in [
            ".claude/skills/humanizer",
            ".claude/plugins/cache/watermarks-remover",
            ".claude/plugins/marketplaces/watermarks-remover",
        ] {
            assert!(!blocked(rel), "{rel} must stay readable: {deny:?}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}
