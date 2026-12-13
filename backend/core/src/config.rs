//! The settings file: `<data dir>/config.json`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::util::{hint, random_token};

/// The model Bots use unless Settings or the Bot says otherwise.
pub const DEFAULT_MODEL: &str = "claude-sonnet-5-5";
/// Claude Code's effort level unless Settings says otherwise.
pub const DEFAULT_EFFORT: &str = "xhigh";
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// Effort for routine runs on the routine model (see routines.rs). Not lower: a cheap model at a low
/// effort misses too much.
pub const DEFAULT_ROUTINE_EFFORT: &str = "high";

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Secret {
    pub name: String,
    /// Saved encrypted in config.json (see vault.rs); plain text in memory.
    #[serde(default, with = "crate::vault::sealed")]
    pub value: String,
    /// "What it is for" (shown to the bot so it knows when to use it).
    #[serde(default)]
    pub description: String,
    /// Which Bots get this secret (their ids). None = every Bot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bots: Option<Vec<String>>,
}

/// Which computer the UI should talk to. Only meaningful on the "home" server
/// (the one embedded in the desktop app).
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Connection {
    pub mode: String, // "local" | "remote"
    pub url: String,
    pub token: String,
}

impl Default for Connection {
    fn default() -> Self {
        Self { mode: "local".into(), url: String::new(), token: String::new() }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    /// Owner token: used by the desktop app on this same computer and the approval helper.
    /// Other devices pair with a code and get their own token instead. Generated on first run.
    pub token: String,
    /// "subscription" (use the Claude Code login) or "api_key".
    pub auth_mode: String,
    /// Saved encrypted in config.json (see vault.rs).
    #[serde(with = "crate::vault::sealed")]
    pub api_key: String,
    /// "ask" | "auto" | "accept_edits" | "allow_all"
    pub permission_mode: String,
    pub allow_rules: Vec<String>,
    /// Model for every Bot that doesn't pick its own: a full model name or an alias ("opus",
    /// "sonnet", "haiku", "fable"). "" = DEFAULT_MODEL.
    pub default_model: String,
    /// Claude Code effort level for every run: "low" | "medium" | "high" | "xhigh" | "max".
    pub effort: String,
    /// Model for routines that don't pick their own (Settings › Bot › Routine model). "" = the
    /// Bot's own model. Routines follow a playbook written by the Bot's model (routines.rs).
    pub routine_model: String,
    /// Effort for routine runs on the routine model. Runs on the Bot's own model use `effort`.
    pub routine_effort: String,
    /// Folder that holds one sub-folder per bot.
    pub workspace_root: String,
    pub vault: Vec<Secret>,
    pub connection: Connection,
    pub prefs: Value,
    /// Optional full path to the `claude` program (if it isn't on PATH).
    pub claude_path: String,
    /// Auto-review: a fast Claude model checks each action that needs approval against the rules below.
    pub auto_review: bool,
    /// Install new oBot versions by itself when no Bot is working (Settings › Updates).
    pub auto_update: bool,
    /// "Auto-approve" rules (plain language).
    pub review_allow: Vec<String>,
    /// "Ask first" rules (plain language). These win over allow rules.
    pub review_ask: Vec<String>,
    /// Protected sites (Settings › Permissions), tidied hosts like "teams.microsoft.com". On these sites
    /// and their subdomains, code, pictures and files are covered before a Bot's screenshot (screen.rs).
    pub protected_sites: Vec<String>,
    /// Extra MCP servers for every bot: {name, type:"http"|"stdio", url, headers, command, args, env}.
    pub mcp_servers: Vec<Value>,
    /// IANA timezone for routines, e.g. "America/Los_Angeles". "" = this computer's timezone.
    pub timezone: String,
    /// Devices paired with a pairing code. Each has its own token (only its hash is stored).
    pub devices: Vec<crate::security::Device>,
    /// Where bots run Claude Code: "native" (directly on this computer) or "wsl" (Windows only:
    /// inside a WSL Linux distro, with Claude Code's sandbox turned on).
    pub runner: String,
    /// The WSL distro used when runner = "wsl".
    pub wsl_distro: String,
    /// Website logins in the Vault (Settings › Vault › Logins; see logins.rs).
    pub logins: Vec<crate::logins::Login>,
    /// Contact info in the Vault (Settings › Vault › Contact info).
    pub contacts: Vec<crate::logins::Contact>,
    /// Connected Google / Microsoft accounts (Settings › Connections).
    pub accounts: Vec<crate::accounts::Account>,
    /// Override the built-in Google / Microsoft sign-in apps (for development).
    pub oauth: crate::accounts::OAuthApps,
    /// Phone notifications: this computer's push key and the phones that subscribed (see push.rs).
    pub push: crate::push::PushConfig,
    /// The connected GitHub account (see github.rs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github: Option<crate::github::Connection>,
    /// "Let Bots work on this Mac": lets Bots that run on another computer (`connection`) work in
    /// folders here (see this_computer.rs). Only this computer's own app can change it.
    /// In local Mac mode, `this_computer.folders` is also the list of extra project folders Bots may use.
    pub this_computer: crate::this_computer::Share,
    /// On macOS: run Claude Code's shell commands inside macOS's built-in Seatbelt sandbox.
    pub mac_sandbox: bool,
    /// On macOS desktop app: prevent system sleep while plugged into AC power (`caffeinate -s`).
    pub keep_awake: bool,
}

impl Default for Config {
    fn default() -> Self {
        let root = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("oBot");
        Self {
            token: random_token(32),
            auth_mode: "subscription".into(),
            api_key: String::new(),
            permission_mode: "ask".into(),
            allow_rules: vec![],
            default_model: String::new(),
            effort: DEFAULT_EFFORT.into(),
            routine_model: String::new(),
            routine_effort: DEFAULT_ROUTINE_EFFORT.into(),
            workspace_root: root.to_string_lossy().into_owned(),
            vault: vec![],
            connection: Connection::default(),
            prefs: json!({}),
            claude_path: String::new(),
            auto_review: true,
            auto_update: true,
            review_allow: vec![],
            review_ask: vec![],
            protected_sites: vec![],
            mcp_servers: vec![],
            timezone: String::new(),
            devices: vec![],
            runner: "native".into(),
            wsl_distro: "Ubuntu".into(),
            logins: vec![],
            contacts: vec![],
            accounts: vec![],
            oauth: Default::default(),
            push: Default::default(),
            github: None,
            this_computer: Default::default(),
            mac_sandbox: true,
            keep_awake: false,
        }
    }
}

/// Can this Settings › Permissions rule be saved and passed to Claude Code? A rule is one line: an
/// "Always allow" on a command of several lines is allowed that once and not saved as a rule.
pub fn usable_rule(rule: &str) -> bool {
    !rule.trim().is_empty() && !rule.contains(['\n', '\r', '\0'])
}

impl Config {
    pub fn load_or_create(path: &Path) -> anyhow::Result<Config> {
        // The Vault key must be ready before secret values are read (they are saved encrypted).
        crate::vault::init(path.parent().unwrap_or(Path::new(".")));
        let mut cfg = if path.exists() {
            let text = std::fs::read_to_string(path)?;
            match serde_json::from_str::<Config>(&text) {
                Ok(c) => c,
                Err(e) => {
                    let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or(std::borrow::Cow::Borrowed("config.json"));
                    let backup = path.with_file_name(format!("{name}.corrupt-{}", crate::util::now_ms()));
                    let _ = crate::util::write_private_atomic(&backup, text.as_bytes());
                    anyhow::bail!(
                        "Couldn't read {} ({e}); backed up to {} instead of overwriting it",
                        path.display(),
                        backup.display()
                    );
                }
            }
        } else {
            Config::default()
        };
        if cfg.token.len() < 16 {
            cfg.token = random_token(32);
        }
        if cfg.workspace_root.trim().is_empty() {
            cfg.workspace_root = Config::default().workspace_root;
        }
        if !cfg.prefs.is_object() {
            cfg.prefs = json!({});
        }
        cfg.allow_rules.retain(|r| usable_rule(r));
        // Saving right away also encrypts values that older versions saved as plain text.
        cfg.save(path)?;
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        crate::vault::init(path.parent().unwrap_or(Path::new(".")));
        let bytes = serde_json::to_vec_pretty(self)?;
        crate::util::write_private_atomic(path, &bytes)?;
        crate::vault::remember_values(self);
        Ok(())
    }

    /// Every secret string held in this config, across all credential classes, for redaction.
    pub fn secret_values(&self) -> Vec<String> {
        let mut out = Vec::new();
        for s in &self.vault {
            out.push(s.value.clone());
        }
        for l in &self.logins {
            out.push(l.password.clone());
        }
        out.push(self.api_key.clone());
        out.push(self.token.clone());
        out.push(self.connection.token.clone());
        for a in &self.accounts {
            out.push(a.refresh_token.clone());
        }
        if let Some(g) = &self.github {
            out.push(g.token.clone());
        }
        out.push(self.push.vapid.clone());
        out.push(self.oauth.google_client_secret.clone());
        for srv in &self.mcp_servers {
            for key in ["headers", "env"] {
                if let Some(obj) = srv.get(key).and_then(Value::as_object) {
                    for val in obj.values() {
                        if let Some(s) = val.as_str() {
                            out.push(s.to_string());
                        }
                    }
                }
            }
        }
        out
    }

    /// The `Settings` object the UI sees (secrets are masked).
    pub fn settings_json(&self) -> Value {
        json!({
            "auth_mode": self.auth_mode,
            "api_key_set": !self.api_key.is_empty(),
            "api_key_locked": crate::vault::is_locked(&self.api_key),
            "api_key_hint": if crate::vault::is_locked(&self.api_key) { String::new() } else { hint(&self.api_key) },
            "permission_mode": self.permission_mode,
            "allow_rules": self.allow_rules,
            "default_model": self.default_model,
            "model_default": DEFAULT_MODEL,
            "effort": self.effort,
            "routine_model": self.routine_model,
            "routine_effort": self.routine_effort,
            "workspace_root": self.workspace_root,
            "vault": self.vault.iter().map(|s| {
                let locked = crate::vault::is_locked(&s.value);
                json!({"name": s.name, "hint": if locked { String::new() } else { hint(&s.value) },
                       "description": s.description, "bots": s.bots, "locked": locked,
                       "name_problem": crate::vault::name_problem(&s.name)})
            }).collect::<Vec<_>>(),
            "logins": self.logins.iter().map(crate::logins::view).collect::<Vec<_>>(),
            "contacts": self.contacts,
            "vault_limits": {"logins": crate::logins::MAX_LOGINS, "contacts": crate::logins::MAX_CONTACTS},
            "vault_protection": crate::vault::protection(),
            "vault_reserved": {"names": &crate::vault::RESERVED_NAMES[..], "prefixes": &crate::vault::RESERVED_PREFIXES[..]},
            "auto_review": self.auto_review,
            "auto_update": self.auto_update,
            "review_allow": self.review_allow,
            "review_ask": self.review_ask,
            "protected_sites": self.protected_sites,
            "mcp_servers": self.mcp_servers.iter().map(mask_mcp).collect::<Vec<_>>(),
            "timezone": self.timezone,
            "runner": self.runner,
            "wsl_distro": self.wsl_distro,
            "wsl_available": cfg!(windows),
            "mac_sandbox": self.mac_sandbox,
            "mac_sandbox_available": cfg!(target_os = "macos"),
            "keep_awake": self.keep_awake,
            "accounts": self.accounts.iter().map(crate::accounts::view).collect::<Vec<_>>(),
            "accounts_ready": self.oauth.ready(),
            "github": self.github.as_ref().map(crate::github::view),
        })
    }
}

/// Hide header/env values of MCP servers when showing them in the UI.
fn mask_mcp(v: &Value) -> Value {
    let mut v = v.clone();
    for key in ["headers", "env"] {
        if let Some(obj) = v.get_mut(key).and_then(Value::as_object_mut) {
            for (_, val) in obj.iter_mut() {
                if let Some(s) = val.as_str() {
                    *val = json!(hint(s));
                }
            }
        }
    }
    v
}

/// Remove secret `headers` and `env` values from an MCP server entry (for secret-free exports).
pub(crate) fn strip_mcp_secrets(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(obj) = v.as_object_mut() {
        obj.remove("headers");
        obj.remove("env");
    }
    v
}

/// Where oBot keeps its files.
/// macOS: ~/Library/Application Support/oBot · Windows: %APPDATA%\oBot · Linux: ~/.local/share/oBot
pub fn default_data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("OBOT_DATA_DIR") {
        if !d.trim().is_empty() {
            return PathBuf::from(d);
        }
    }
    crate::migrate::data_dir(&dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_with_line_breaks_are_dropped() {
        assert!(usable_rule("Bash(npm test)"));
        assert!(!usable_rule("Bash(cat > a <<'EOF'\nhi\nEOF)"));
        assert!(!usable_rule("  "));
        let dir = std::env::temp_dir().join(format!("obot-rules-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, r#"{"allow_rules": ["Bash(ls)", "Bash(cat <<EOF\nx\nEOF)"]}"#).unwrap();
        let cfg = Config::load_or_create(&path).unwrap();
        assert_eq!(cfg.allow_rules, vec!["Bash(ls)".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_config_refuses_overwrite_and_backs_up() {
        let dir = std::env::temp_dir().join(format!("obot-corrupt-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let raw = r#"{"token": "keep-me", "vault": [{"name": "API_KEY""#;
        std::fs::write(&path, raw).unwrap();

        let err = Config::load_or_create(&path).unwrap_err();
        assert!(err.to_string().contains("backed up"), "{err}");
        // Original corrupt file must never be overwritten with defaults!
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("config.json.corrupt-"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read_to_string(backups[0].path()).unwrap(), raw);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn concurrent_update_config_is_serialized_and_transactional() {
        let dir = std::env::temp_dir().join(format!("obot-conc-cfg-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let st = crate::state::test_state(&dir);

        let mut tasks = tokio::task::JoinSet::new();
        for i in 0..12 {
            let st = st.clone();
            tasks.spawn(async move {
                st.update_config(|cfg| {
                    cfg.allow_rules.push(format!("Bash(cmd-{i})"));
                    Ok(())
                })
                .await
                .unwrap();
            });
        }
        while let Some(res) = tasks.join_next().await {
            res.unwrap();
        }
        assert_eq!(st.config.read().await.allow_rules.len(), 12);

        // A failing update must leave both memory and disk untouched.
        let err: anyhow::Result<()> = st
            .update_config(|cfg| {
                cfg.allow_rules.push("Bash(should-not-stick)".into());
                anyhow::bail!("validation failed")
            })
            .await;
        assert!(err.is_err());
        assert_eq!(st.config.read().await.allow_rules.len(), 12);
        let on_disk: Config = serde_json::from_str(&std::fs::read_to_string(&st.config_path).unwrap()).unwrap();
        assert_eq!(on_disk.allow_rules.len(), 12);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
