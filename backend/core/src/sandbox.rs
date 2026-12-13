//! macOS Seatbelt sandbox profiles, platform shell builder, and filesystem folder jail for
//! running Bot commands and file tools safely inside the folders the user opened on their computer.

use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;

use crate::util::{hide_console, resolve_in_workdir, truncate_chars};

/// The home folder is closed to commands as a whole, hidden files too: apps keep their logins in
/// all kinds of them. Opened again for reading: these, which toolchains and git need. (Folders on
/// PATH are opened too, see `tool_dirs`.)
const TOOL_DOTS: [&str; 7] = [".cargo", ".rustup", ".pyenv", ".rbenv", ".gitconfig", ".config/git", ".zshenv"];

/// Keys and logins that stay closed even inside an opened folder (the user may have opened one that
/// holds them).
pub(crate) const PRIVATE_DOTS: [&str; 22] = [
    ".ssh", ".aws", ".gnupg", ".kube", ".docker", ".azure", ".netrc", ".git-credentials", ".npmrc", ".pypirc",
    ".password-store", ".config/gh", ".config/gcloud", ".config/op", ".claude", ".claude.json", ".codex", ".gemini",
    ".cargo/credentials", ".cargo/credentials.toml", ".zsh_history", ".bash_history",
];

/// Commands can be kept inside the folders only on macOS (`sandbox-exec`).
pub fn has_sandbox() -> bool {
    cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").is_file()
}

/// The folders on PATH inside the home folder, and where the programs linked from them are
/// installed (`~/.local/bin/node` -> `~/.hermes/node/bin/node` opens `~/.hermes/node`), so the
/// commands the user has keep working without opening the rest of the home folder.
pub(crate) fn tool_dirs(user_home: &Path) -> Vec<PathBuf> {
    let deeper = |p: &Path| p.starts_with(user_home) && p != user_home;
    let mut out: Vec<PathBuf> = vec![];
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path).filter_map(|d| d.canonicalize().ok()).filter(|d| deeper(d)) {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(target) = entry.path().canonicalize() else { continue };
            // `<prefix>/bin/<program>` -> `<prefix>`
            if let Some(prefix) = target.parent().filter(|b| b.ends_with("bin")).and_then(Path::parent) {
                if deeper(prefix) && !prefix.starts_with(&dir) && !out.iter().any(|o| prefix.starts_with(o)) {
                    out.push(prefix.to_path_buf());
                }
            }
        }
        out.push(dir);
    }
    out
}

fn sb_quote(p: &Path) -> String {
    format!("\"{}\"", p.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\""))
}

fn re_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if !c.is_alphanumeric() && c != '/' && c != '_' && c != '-' && c != ' ' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The rules for `sandbox-exec`. Later rules win over earlier ones.
pub(crate) fn sandbox_profile(user_home: &Path, roots: &[PathBuf], tools: &[PathBuf], tmp: &[PathBuf], data_dir: &Path) -> String {
    let mut p = String::from("(version 1)\n(allow default)\n");
    // Writing: only the folders and temp folders.
    p.push_str("(deny file-write* (subpath \"/\"))\n(allow file-write* (subpath \"/dev\"))\n");
    for t in tmp {
        p.push_str(&format!("(allow file-write* (subpath {}))\n", sb_quote(t)));
    }
    // Reading: nothing in the home folder (Documents, Library, hidden logins...) but the toolchains,
    // and no other disks.
    p.push_str(&format!("(deny file-read* (regex #\"^{}/\"))\n", re_escape(&user_home.to_string_lossy())));
    p.push_str("(deny file-read* (subpath \"/Volumes\"))\n");
    let opened = TOOL_DOTS.iter().map(|d| (user_home.join(d), "file-read*")).chain(tools.iter().map(|t| (t.clone(), "file-read*")));
    for (dir, rights) in opened.chain(roots.iter().map(|r| (r.clone(), "file-read* file-write*"))) {
        p.push_str(&format!("(allow {rights} (subpath {}))\n", sb_quote(&dir)));
        // Programs look at each folder above the one they use (finding their real path, git
        // looking for a repository).
        for a in dir.ancestors().skip(1).filter(|a| a.starts_with(user_home) && *a != user_home || a.starts_with("/Volumes")) {
            p.push_str(&format!("(allow file-read-metadata (literal {}))\n", sb_quote(a)));
        }
    }
    // After the folders, so none of them opens these again.
    for d in PRIVATE_DOTS {
        p.push_str(&format!("(deny file-read* file-write* (subpath {}))\n", sb_quote(&user_home.join(d))));
    }
    // No starting programs outside the sandbox: `open` and Apple events would hand the work to
    // an app that isn't in it. (launchd already refuses jobs from sandboxed programs.)
    p.push_str("(deny appleevent-send)\n");
    p.push_str("(deny mach-lookup (global-name \"com.apple.coreservices.launchservicesd\") (global-name \"com.apple.coreservices.appleevents\") (global-name-prefix \"com.apple.lsd.\"))\n");
    // oBot's own settings (tokens, the Vault) stay closed whatever the folders are.
    p.push_str(&format!("(deny file-read* file-write* (subpath {}))\n", sb_quote(data_dir)));
    p
}

/// Temp folders commands may write to.
pub(crate) fn temp_dirs() -> Vec<PathBuf> {
    let mut v = vec![PathBuf::from("/private/tmp")];
    if let Ok(t) = std::env::temp_dir().canonicalize() {
        if !v.contains(&t) {
            v.push(t);
        }
    }
    v
}

/// A hint when the sandbox is the likely reason a command failed.
pub(crate) fn sandbox_hint(output: &str) -> &'static str {
    if has_sandbox() && (output.contains("Operation not permitted") || output.contains("operation not permitted")) {
        "\n[oBot: Commands on this computer can write only in the folders the user opened to Bots and in temp folders, \
         and can't read the user's other folders or keys. \"Operation not permitted\" usually means the command reached outside them. \
         To work in another folder, run the command again with that folder as cwd: oBot asks the user to open it to you.]"
    } else {
        ""
    }
}

/// The command in the user's shell, in `cwd`, inside the macOS sandbox where available.
pub(crate) fn shell_command(command: &str, cwd: &Path, home: &Path, roots: &[PathBuf], data_dir: &Path) -> Command {
    let mut c;
    #[cfg(target_os = "macos")]
    {
        let sh = std::env::var("SHELL").ok().filter(|s| s.ends_with("/zsh") || s.ends_with("/bash")).unwrap_or_else(|| "/bin/zsh".into());
        if has_sandbox() {
            let user_home = dirs::home_dir().unwrap_or_default();
            let user_home = user_home.canonicalize().unwrap_or(user_home);
            let data = data_dir.canonicalize().unwrap_or_else(|_| data_dir.to_path_buf());
            c = Command::new("/usr/bin/sandbox-exec");
            c.args(["-p", &sandbox_profile(&user_home, roots, &tool_dirs(&user_home), &temp_dirs(), &data), &sh, "-c", command]);
        } else {
            c = Command::new(sh);
            c.args(["-c", command]);
        }
        // Downloads that tools keep for next time go in the Bots' folder: they can't write to the usual places.
        let cache = home.join(".cache");
        for (k, sub) in [("XDG_CACHE_HOME", ""), ("npm_config_cache", "npm"), ("PIP_CACHE_DIR", "pip"), ("UV_CACHE_DIR", "uv"), ("YARN_CACHE_FOLDER", "yarn"), ("BUN_INSTALL_CACHE_DIR", "bun"), ("GOCACHE", "go-build"), ("GOMODCACHE", "go-mod")] {
            c.env(k, cache.join(sub));
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (home, roots, data_dir);
        c = crate::jobs::local_shell(command);
    }
    c.current_dir(cwd).stdin(Stdio::null()).kill_on_drop(true).env("OBOT", "1");
    #[cfg(unix)]
    c.process_group(0);
    hide_console(&mut c);
    c
}

// ---------------------------------------------------------------- folder jail & safe file access

/// A Bot's name as a folder name: "Life Admin" stays, "../x" becomes "x".
pub fn safe_folder_name(bot: &str) -> String {
    let s: String = bot.chars().map(|c| if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') { c } else { ' ' }).collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = s.trim_matches(|c: char| c == '.' || c == ' ').to_string();
    if s.is_empty() { "Bot".into() } else { truncate_chars(&s, 60).trim_end_matches('…').to_string() }
}

#[derive(Debug)]
pub(crate) struct Roots {
    pub home: PathBuf,
    pub all: Vec<PathBuf>,
}

pub(crate) fn roots(home_str: &str, folders: &[String]) -> Result<Roots, String> {
    let home = PathBuf::from(home_str.trim());
    if !home.is_absolute() { return Err("The Bots' folder on this computer isn't set.".into()); }
    std::fs::create_dir_all(&home).map_err(|e| format!("Couldn't make the Bots' folder {}: {e}", home.display()))?;
    let real = |p: &Path| p.canonicalize().ok().filter(|c| c == p && c.is_dir());
    let home = real(&home).ok_or_else(|| format!("The Bots' folder {} was changed into a link. Pick it again in Settings › Computer.", home.display()))?;
    let mut all = vec![home.clone()];
    for p in folders.iter().filter_map(|f| real(Path::new(f.trim()))) {
        if !all.contains(&p) { all.push(p); }
    }
    Ok(Roots { home, all })
}

pub(crate) fn inside(roots: &[PathBuf], p: &Path) -> bool {
    roots.iter().any(|r| p.starts_with(r))
}

/// Verify `path` resolves inside at least one allowed root using `util::resolve_in_workdir`.
pub(crate) fn verify_path_inside_roots(r: &Roots, path: &Path) -> Result<PathBuf, String> {
    let p_str = path.to_string_lossy();
    for root in &r.all {
        if let Ok(real) = resolve_in_workdir(root, &p_str) { return Ok(real); }
    }
    Err(format!("{} leads outside the folders the user opened to Bots. Nothing was done.", path.display()))
}

/// Can this folder be opened to Bots? Returns its real path.
pub fn check_folder(path: &str, data_dir: &Path) -> Result<PathBuf, String> {
    let p = PathBuf::from(path.trim());
    if !p.is_absolute() { return Err("Give the folder's full path.".into()); }
    let real = p.canonicalize().map_err(|_| format!("There is no folder {}.", p.display()))?;
    if !real.is_dir() { return Err(format!("{} is a file, not a folder.", p.display())); }
    let data = data_dir.canonicalize().unwrap_or_else(|_| data_dir.to_path_buf());
    if data.starts_with(&real) || real.starts_with(&data) {
        return Err(format!("{} holds oBot's own settings, so it can't be opened to Bots. Pick a folder inside it instead.", p.display()));
    }
    Ok(real)
}

pub(crate) fn folder_to_add(path: &str, data_dir: &Path) -> Result<String, String> {
    let p = PathBuf::from(path.trim());
    if !p.is_absolute() { return Err("Give the folder's full path.".into()); }
    if p.is_file() { return Ok(p.parent().unwrap_or(&p).to_string_lossy().into_owned()); }
    if !p.exists() {
        let missing = || format!("There is no folder {}.", p.display());
        let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else { return Err(missing()) };
        let new = parent.canonicalize().map_err(|_| missing())?.join(name);
        let data = data_dir.canonicalize().unwrap_or_else(|_| data_dir.to_path_buf());
        if new.starts_with(&data) {
            return Err(format!("{} holds oBot's own settings, so it can't be opened to Bots.", p.display()));
        }
        std::fs::create_dir(&new).map_err(|e| format!("Couldn't make {}: {e}", p.display()))?;
    }
    Ok(p.to_string_lossy().into_owned())
}

pub(crate) fn bot_folder(r: &Roots, bot: &str) -> Result<PathBuf, String> {
    let dir = r.home.join(safe_folder_name(bot));
    std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't make {}: {e}", dir.display()))?;
    Ok(dir)
}

pub(crate) fn resolve(r: &Roots, bot: &str, path: &str) -> Result<PathBuf, String> {
    let path = path.trim();
    if path.is_empty() { return Err("Give a path.".into()); }
    let user_home = dirs::home_dir().unwrap_or_default();
    let start = if path == "~" {
        user_home
    } else if let Some(rest) = path.strip_prefix("~/") {
        user_home.join(rest)
    } else if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        bot_folder(r, bot)?.join(path)
    };
    let mut cur = start;
    let mut rest: Vec<std::ffi::OsString> = vec![];
    let real = loop {
        match cur.canonicalize() {
            Ok(c) => break c,
            Err(_) => {
                if cur.symlink_metadata().is_ok() { return Err(format!("{} is a link that leads nowhere.", cur.display())); }
                let (Some(name), Some(parent)) = (cur.file_name(), cur.parent()) else { return Err(format!("{path} isn't a usable path.")) };
                rest.push(name.to_os_string());
                cur = parent.to_path_buf();
            }
        }
    };
    let mut out = real;
    for name in rest.iter().rev() {
        if !matches!(Path::new(name).components().next(), Some(Component::Normal(_))) {
            return Err(format!("{path} isn't a usable path."));
        }
        out.push(name);
    }
    if !inside(&r.all, &out) {
        return Err(format!(
            "{} is outside the folders the user opened to Bots on this computer ({}). Nothing was done. \
             Use one of those folders, or give the folder's full path (as cwd for a command): oBot then asks the user to open it to you.",
            out.display(), r.all.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
        ));
    }
    Ok(out)
}

/// Open a plain file inside `r.all`, rejecting symlinks (including mid-flight swaps on all OSes).
pub(crate) fn open_inside(r: &Roots, path: &Path, write: bool) -> Result<std::fs::File, String> {
    let mut o = std::fs::OpenOptions::new();
    o.read(!write).write(write).create(write);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut o, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let f = o.open(path).map_err(|e| format!("Couldn't open {}: {e}", path.display()))?;
    if !f.metadata().is_ok_and(|m| m.is_file()) {
        return Err(format!("{} isn't a plain file.", path.display()));
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::{ffi::OsStrExt, io::AsRawFd};
        let mut buf = vec![0u8; libc::PATH_MAX as usize];
        if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } == -1 {
            return Err(format!("Couldn't check {}: {}", path.display(), std::io::Error::last_os_error()));
        }
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        let real = Path::new(std::ffi::OsStr::from_bytes(&buf[..end]));
        if !inside(&r.all, real) {
            return Err(format!("{} leads outside the folders the user opened to Bots ({}). Nothing was done.", path.display(), real.display()));
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        let real = std::fs::read_link(format!("/proc/self/fd/{}", f.as_raw_fd()))
            .ok().or_else(|| verify_path_inside_roots(r, path).ok())
            .ok_or_else(|| format!("Couldn't check {}.", path.display()))?;
        if !inside(&r.all, &real) {
            return Err(format!("{} leads outside the folders the user opened to Bots ({}). Nothing was done.", path.display(), real.display()));
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        if path.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!("{} is a link. Nothing was done.", path.display()));
        }
        verify_path_inside_roots(r, path)?;
    }
    if write { f.set_len(0).map_err(|e| format!("Couldn't write {}: {e}", path.display()))?; }
    Ok(f)
}

/// Rename `part` onto `dest` only after re-verifying neither parent nor target became a symlink escaping `r.all`.
pub(crate) fn safe_rename_inside(r: &Roots, part: &Path, dest: &Path) -> Result<PathBuf, String> {
    if part.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("temporary file became a symlink".into());
    }
    let Some(parent) = dest.parent() else { return Err("destination has no folder".into()) };
    let Some(fname) = dest.file_name() else { return Err("destination has no filename".into()) };
    let real_parent = verify_path_inside_roots(r, parent)?;
    let real_dest = real_parent.join(fname);
    if let Ok(meta) = real_dest.symlink_metadata() {
        if meta.file_type().is_symlink() { return Err(format!("{} is a symlink; refusing to overwrite", real_dest.display())); }
        if meta.is_dir() { return Err(format!("{} is a folder", real_dest.display())); }
    }
    std::fs::rename(part, &real_dest).map_err(|e| e.to_string())?;
    Ok(real_dest)
}

const MAX_WRITE_BYTES: usize = 5 * 1024 * 1024;
const READ_LINES: usize = 2000;
const READ_BYTES: usize = 100_000;

/// Read a file or list a directory inside `r.all`.
pub(crate) fn read_in_jail(r: &Roots, bot: &str, host: &str, path_arg: &str, offset: Option<u64>, limit: Option<u64>, max_file_bytes: u64) -> Result<String, String> {
    let path = resolve(r, bot, path_arg)?;
    if path.is_dir() {
        let mut rows: Vec<String> = std::fs::read_dir(&path)
            .map_err(|e| format!("Couldn't open {}: {e}", path.display()))?
            .flatten()
            .map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                match e.metadata() {
                    Ok(m) if m.is_dir() => format!("{name}/"),
                    Ok(m) => format!("{name}  ({} bytes)", m.len()),
                    Err(_) => name,
                }
            })
            .collect();
        rows.sort();
        let more = rows.len().saturating_sub(500);
        rows.truncate(500);
        let list = if rows.is_empty() { "(empty)".to_string() } else { rows.join("\n") };
        return Ok(format!("{} on {host}:\n{list}{}", path.display(), if more > 0 { format!("\n… and {more} more") } else { String::new() }));
    }
    if !path.exists() { return Err(format!("There is no file {} on {host}.", path.display())); }
    let file = open_inside(r, &path, false)?;
    let mut bytes = vec![];
    std::io::Read::read_to_end(&mut std::io::Read::take(file, max_file_bytes + 1), &mut bytes).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
    if bytes.len() as u64 > max_file_bytes { return Err(format!("{} is too big to read.", path.display())); }
    if bytes.iter().take(8000).any(|b| *b == 0) {
        return Err(format!("{} isn't a text file ({} bytes). Copy it to your own folder with my_computer_copy to work with it.", path.display(), bytes.len()));
    }
    let text = String::from_utf8_lossy(&bytes);
    let offset = offset.unwrap_or(1).max(1) as usize;
    let limit = (limit.unwrap_or(READ_LINES as u64) as usize).clamp(1, READ_LINES);
    let total = text.lines().count();
    let mut out = String::new();
    let mut last = offset - 1;
    for (i, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
        if out.len() > READ_BYTES { break; }
        out.push_str(&format!("{:>6}\t{}\n", i + 1, truncate_chars(line, 2000)));
        last = i + 1;
    }
    if total == 0 { return Ok(format!("{} is empty.", path.display())); }
    if last < total { out.push_str(&format!("[lines {offset} to {last} of {total}; read more with offset: {}]\n", last + 1)); }
    Ok(out)
}

/// Write a text file inside `r.all`.
pub(crate) fn write_in_jail(r: &Roots, bot: &str, host: &str, path_arg: &str, content: &str) -> Result<String, String> {
    if content.len() > MAX_WRITE_BYTES {
        return Err("That is too much text for one file write. Copy the file with my_computer_copy instead.".into());
    }
    let path = resolve(r, bot, path_arg)?;
    if path.is_dir() { return Err(format!("{} is a folder.", path.display())); }
    if let Some(dir) = path.parent() { std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't make {}: {e}", dir.display()))?; }
    let mut file = open_inside(r, &path, true)?;
    std::io::Write::write_all(&mut file, content.as_bytes()).map_err(|e| format!("Couldn't write {}: {e}", path.display()))?;
    Ok(format!("Wrote {} ({} bytes) on {host}.", path.display(), content.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_rules_close_the_home_folder_and_open_the_folders() {
        let home = Path::new("/Users/sam");
        let roots = [PathBuf::from("/Users/sam/oBot"), PathBuf::from("/Users/sam/Code/site")];
        let p = sandbox_profile(
            home,
            &roots,
            &[PathBuf::from("/Users/sam/.hermes/node")],
            &[PathBuf::from("/private/tmp")],
            Path::new("/Users/sam/Library/Application Support/oBot"),
        );
        let at = |s: &str| p.find(s).unwrap_or_else(|| panic!("missing: {s}"));
        let closed = at("(deny file-read* (regex #\"^/Users/sam/\"))");
        assert!(at("(deny file-write* (subpath \"/\"))") < at("(allow file-read* file-write* (subpath \"/Users/sam/oBot\"))"));
        assert!(closed < at("(allow file-read* file-write* (subpath \"/Users/sam/Code/site\"))"));
        assert!(closed < at(&format!("(allow file-read* (subpath {}))", sb_quote(&home.join(".cargo")))));
        assert!(closed < at("(allow file-read* (subpath \"/Users/sam/.hermes/node\"))"));
        assert!(at("(allow file-read* file-write* (subpath \"/Users/sam/Code/site\"))") < at(&format!("(deny file-read* file-write* (subpath {}))", sb_quote(&home.join(".ssh")))));
        assert!(p.contains(&format!("(deny file-read* file-write* (subpath {}))", sb_quote(&home.join(".cargo/credentials.toml")))));
        assert!(p.contains("(deny appleevent-send)") && p.contains("com.apple.coreservices.launchservicesd"));
        assert!(p.contains("(allow file-read-metadata (literal \"/Users/sam/Code\"))"));
        assert!(p.trim_end().ends_with("(deny file-read* file-write* (subpath \"/Users/sam/Library/Application Support/oBot\"))"));
    }

    /// The real sandbox on this Mac: what must fail fails, and the user's tools still work.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_sandbox_keeps_commands_in() {
        if !has_sandbox() {
            return;
        }
        let d = std::env::temp_dir().join(format!("obot-sandbox-test-{}", crate::util::new_id()));
        let (root, data) = (d.join("oBot"), d.join("data"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let d = d.canonicalize().unwrap();
        let (root, data) = (d.join("oBot"), d.join("data"));
        let home = dirs::home_dir().unwrap().canonicalize().unwrap();
        let profile = sandbox_profile(&home, std::slice::from_ref(&root), &tool_dirs(&home), &temp_dirs(), &data);
        let run = |cmd: &str| std::process::Command::new("/usr/bin/sandbox-exec").args(["-p", &profile, "/bin/zsh", "-c", cmd]).current_dir(&root).output().unwrap();
        let ok = |cmd: &str| run(cmd).status.success();
        assert!(!ok("open -g -j -a Calculator"), "open started an app");
        assert!(!ok("perl -e 'alarm 5; exec @ARGV' osascript -e 'tell application \"Finder\" to get name'"), "osascript sent an Apple event");
        assert!(!ok("touch ~/Library/Caches/obot-sandbox-test"));
        for p in [".ssh", ".aws", ".netrc", ".config", ".zsh_history", ".claude.json", "Documents", "Desktop"] {
            if home.join(p).exists() {
                assert!(!ok(&format!("ls -a ~/{p}")), "~/{p} could be read");
            }
        }
        if home.join(".zsh_history").exists() {
            assert!(!ok("ln ~/.zsh_history h"), "a hard link to a closed file was made");
        }
        assert!(ok("echo hi > a.txt && cat a.txt && git --version"));
        for tool in ["node -v", "npm -v", "cargo --version", "python3 -c 1", "uv --version"] {
            if which::which(tool.split(' ').next().unwrap()).is_ok() {
                let out = run(tool);
                assert!(out.status.success(), "{tool} failed in the sandbox: {}", String::from_utf8_lossy(&out.stderr));
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("obot-sb-{name}-{}", crate::util::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    #[test]
    fn paths_stay_inside_the_folders() {
        let d = scratch("paths");
        let (home, extra, secret) = (d.join("oBot"), d.join("project"), d.join("secret"));
        for p in [&home, &extra, &secret] { std::fs::create_dir_all(p).unwrap(); }
        std::fs::write(secret.join("key.txt"), "x").unwrap();
        let r = roots(&home.to_string_lossy(), &[extra.to_string_lossy().into()]).unwrap();
        assert_eq!(resolve(&r, "Life Admin", "notes/a.md").unwrap(), home.join("Life Admin/notes/a.md"));
        assert_eq!(resolve(&r, "Life Admin", &extra.join("new/x.txt").to_string_lossy()).unwrap(), extra.join("new/x.txt"));
        assert!(resolve(&r, "Life Admin", &secret.join("key.txt").to_string_lossy()).is_err());
        assert!(resolve(&r, "Life Admin", "../../secret/key.txt").is_err());
        assert!(resolve(&r, "Life Admin", &extra.join("nope/../../secret/key.txt").to_string_lossy()).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secret, extra.join("link")).unwrap();
            assert!(resolve(&r, "Life Admin", &extra.join("link/key.txt").to_string_lossy()).is_err());
            assert!(resolve(&r, "Life Admin", &extra.join("link/new.txt").to_string_lossy()).is_err());
        }
        assert_eq!(resolve(&r, "../../secret", "a").unwrap(), home.join("secret/a"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn bot_names_and_folder_checks() {
        assert_eq!(safe_folder_name("Life Admin"), "Life Admin");
        assert_eq!(safe_folder_name("../x/y"), "x y");
        assert_eq!(safe_folder_name("  .hidden "), "hidden");
        assert_eq!(safe_folder_name("///"), "Bot");
        let d = scratch("check");
        let data = d.join("home/Library/oBot");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(d.join("home/Code/x")).unwrap();
        assert!(check_folder(&d.join("home/Code/x").to_string_lossy(), &data).is_ok());
        assert!(check_folder(&d.join("home").to_string_lossy(), &data).is_err());
        assert!(check_folder(&data.to_string_lossy(), &data).is_err());
        assert!(check_folder("relative/path", &data).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn open_inside_and_safe_rename_block_symlinks() {
        use std::os::unix::fs::symlink;
        let d = scratch("open");
        let (home, secret) = (d.join("oBot"), d.join("secret"));
        std::fs::create_dir_all(home.join("B/dir")).unwrap();
        std::fs::create_dir_all(&secret).unwrap();
        std::fs::write(secret.join("key.txt"), "KEY").unwrap();
        let r = roots(&home.to_string_lossy(), &[]).unwrap();
        symlink(secret.join("key.txt"), home.join("B/last")).unwrap();
        assert!(open_inside(&r, &home.join("B/last"), false).is_err());
        let part = home.join("B/.part");
        std::fs::write(&part, b"data").unwrap();
        assert!(safe_rename_inside(&r, &part, &home.join("B/last")).is_err());
        assert_eq!(std::fs::read_to_string(secret.join("key.txt")).unwrap(), "KEY");
        let planned = resolve(&r, "B", "dir/key.txt").unwrap();
        std::fs::remove_dir(home.join("B/dir")).unwrap();
        symlink(&secret, home.join("B/dir")).unwrap();
        assert!(open_inside(&r, &planned, false).is_err());
        assert!(open_inside(&r, &planned, true).is_err());
        assert!(safe_rename_inside(&r, &part, &planned).is_err());
        assert_eq!(std::fs::read_to_string(secret.join("key.txt")).unwrap(), "KEY");
        write_in_jail(&r, "B", "mac", "a.txt", "hello").unwrap();
        assert!(read_in_jail(&r, "B", "mac", "a.txt", None, None, 1024 * 1024).unwrap().contains("hello"));
        assert!(std::process::Command::new("mkfifo").arg(home.join("B/pipe")).status().unwrap().success());
        assert!(read_in_jail(&r, "B", "mac", "pipe", None, None, 1024 * 1024).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
