<p align="center"><img src="frontend/assets/icon.png" width="140" alt="oBot icon"></p>

# oBot

Always-on AI Bots that chat with you and do real work on a computer: browse, sign in, run commands,
handle email and calendar. They run on **Claude Code** with your **Claude subscription** (or an
Anthropic API key). A Rust server and a small Tauri desktop app.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/architecture-dark.svg">
  <img src="docs/images/architecture-light.svg" alt="The oBot app on your Mac talks over Tailscale to obot-server on a PC that stays on. The server runs Claude Code, Bot screens, the Vault, memory and files, routines and background jobs, and Gmail and Outlook connections.">
</picture>

The diagram's source is [`docs/images/architecture.excalidraw`](docs/images/architecture.excalidraw) (open it at excalidraw.com).

## What Bots can do

* **Chat and remember.** Each Bot is one long Claude Code conversation with its own folder. It keeps a
  small always-loaded **profile** of facts about you and a searchable **log**, and tidies both weekly.
* **Use their own screen.** Each Bot gets its own 1280 × 800 browser screen (native headless Chrome on Mac,
  or a Linux desktop with Chrome in WSL on Windows). You can watch it live or choose **Use screen**.
* **Sign in for you.** Saved **Vault** logins are typed into the login page without the Bot seeing the
  password. If nothing is saved, the Bot shows a **secure form** in the chat.
* **Show you things.** Bots put pictures right in their replies when seeing helps: a product, a place, a
  chart, part of a web page. oBot saves each picture on the PC, so it loads on every device. Click one to
  see it full size.
* **Send pages from your own browser.** Some websites block Bots' browsers. Add the **Send to oBot** bookmark
  (Settings › Connections), open the page in your browser, tap the bookmark and pick a Bot: the page's link,
  text and pictures are attached to your message.
* **Work in the background.** Routines, check-ins and long commands wake the Bot up when it's time.
* **Work together.** A Bot tells you when another of your Bots fits a task better and passes it on when
  you say so; the other Bot picks it up in its own chat.
* **Reactions and replies.** React to any message with an emoji or reply to it with a quote; Bots see
  both, and can react to your messages too.
* **Group chats.** Put up to 6 Bots in one chat. oBot picks the one Bot whose job fits each message (or the
  Bots you name with @), so you don't get the same answer several times. Say "everyone" to hear from all of
  them. A Bot can bring in another with @Name.
* **Email, calendar and files.** Connected Gmail / Google Calendar / Google Drive and Outlook accounts.
  Bots use all your calendars, add repeating events with reminders and video links, find free time and
  answer invitations; invites show as an event card you send yourself. With Google Drive for desktop on
  your Mac, files a Bot puts in your Drive show up there.
* **Work on your Mac.** Bots run on the PC, but a Bot knows which device you're writing from. On the Mac, turn on
  Settings › Computer › **Let Bots work on this Mac**: Bots can then run commands and read, write and copy files there,
  in their own folder (`~/oBot/<Bot name>`) and in project folders you add. It works while the oBot app is open on
  the Mac. See [Security](#security).
* **GitHub.** Connect GitHub in Settings › Connections (you type a short code on github.com once). Bots read
  your repos, files, issues and pull requests, including private ones, and can work on a copy of the code.
  Comments, new issues and pushes always ask you first.
* **Updates itself.** The Mac app and the always-on PC check GitHub for a new version every few hours
  and show **oBot X is available · Update**; one click installs it (Settings › Updates). The always-on PC also installs
  new versions by itself when no Bot is working (turn off with Settings › Updates › Update automatically). Updates are
  signed, and anything that doesn't match oBot's key is refused. See [docs/releasing.md](docs/releasing.md).
* **Recover from errors.** Temporary errors are retried by themselves. Otherwise you get **Try again**,
  **Edit and resend** or **Start a fresh chat**. Messages sent while a Bot is busy wait as
  **Queued** (tap **Send now** to interrupt it).

Bots use **Sonnet 5.5 at extra-high effort** unless you change it in Settings › General (or per Bot).
Bots get only the tools oBot gives them: your personal Claude Code plugins, MCP servers, skills and
settings on the PC are not loaded into Bots (add MCP servers in Settings › Computer › Plugins). Settings
files a Bot writes in its own folder are ignored too, so it can't give itself permissions. Bots save their
own **skills** (the steps for a task they'll repeat, so they don't work it out again) and fix them when a
step stops working; the chat says "Saved a skill: …". See and edit them in the Bot's panel under
**Skills**. To give a Bot one of your skills, add it there, or ask the Bot to copy it.

## Folders

| Path | What it is |
|---|---|
| `frontend/ui/` | The interface (HTML/CSS/JS, no build step), served by the server. |
| `frontend/desktop/` | The desktop app (Tauri window + built-in local server). |
| `frontend/assets/` | The app icon. |
| `backend/core/` | All server logic: API, Claude Code runner, Bot screens, Vault, storage, security. |
| `backend/server/` | The `obot-server` command. |
| `backend/install/windows/` | `install-host.ps1`: makes a Windows PC the always-on Bot computer. |
| `docs/` | Documentation, starting at [`docs/README.md`](docs/README.md). API: [`docs/API.md`](docs/API.md). |

## Setup

### Option 1: Run directly on your Mac (recommended)

Everything runs natively inside the Mac app — Bot screens (using Google Chrome), Vault logins, macOS command sandboxing, and optional iPhone access over Tailscale.

1. Install [Claude Code](https://claude.com/claude-code) (`curl -fsSL https://claude.ai/install.sh | bash`), run `claude` once in Terminal, and sign in. (Node.js 22+ and Google Chrome are used for Bot screens.)
2. Install the Mac app: download `oBot-mac-apple-silicon.dmg` from the [latest release](https://github.com/bayshores/oBot/releases/latest) (signed and notarized by Apple), or build it with `cargo tauri build` in `frontend/desktop`.
3. Open **oBot** — it starts its built-in server on `127.0.0.1:7777` and lives in your Dock and menu bar.
4. *(Optional)* In **Settings › Computer**:
   - Add project folders under **Project folders Bots may use** (commands stay sandboxed inside each Bot's folder and the folders you add).
   - Turn on **Start oBot when I log in** and **Keep this Mac awake while plugged in** (only prevents sleep on AC power; display still sleeps).
   - Install [Tailscale](https://tailscale.com/download), turn on **Reach from your phone (Tailscale)**, and scan the QR code under **Paired devices** on your iPhone (then tap Share › **Add to Home Screen**).
   - Already have Bots on a Windows PC? Use **Move Bots to this Mac** to bring over your Bots, chats, memories, routines, skills, and Vault in one click.
     For your safety, Vault passwords and connected accounts come along only with a pairing code made on the PC itself
     (run `obot-server pair` there): a code made from your phone or the Mac won't work.

Data on Mac lives in `~/Library/Application Support/oBot`, and Bot folders in `~/oBot`.

### Option 2: Always-on Windows PC (optional)

If you want Bots running 24/7 on a separate Windows PC while you chat from your Mac or iPhone:

1. **On both computers**, install [Tailscale](https://tailscale.com/download) and sign in to the same account.
2. **On the Windows PC**:
   1. Install [Claude Code](https://claude.com/claude-code) (`irm https://claude.ai/install.ps1 | iex`) and [Git for Windows](https://git-scm.com/download/win). Run `claude` once and log in.
   2. Get `obot-server.exe` from the [latest release](https://github.com/bayshores/oBot/releases/latest) (or build with `cargo build --release -p obot-server`).
   3. In **PowerShell as Administrator**:
      ```powershell
      Set-ExecutionPolicy -Scope Process Bypass
      .\backend\install\windows\install-host.ps1 -ServerExe <path to obot-server.exe> -KeepAwake
      ```
      It starts the server at boot, keeps the PC awake while plugged in, turns on Tailscale Serve, and prints an **address** and a **6-digit pairing code**.
   4. For Bot screens on Windows, install WSL with Ubuntu (`wsl --install -d Ubuntu`), then choose Settings › Computer › Bot screens › **Set up**.
3. **On your Mac**, open Settings › Computer › **Another computer** and enter the address and pairing code.

Data on Windows lives in `%APPDATA%\oBot` (settings, chats), and Bot folders in `%USERPROFILE%\oBot`.

## Security

* The server listens on `127.0.0.1` only. Tailscale Serve gives it a private HTTPS address that only
  your own devices can open. Never use `tailscale funnel` or forward port 7777.
* Each device pairs once with a code that works once, for 10 minutes. The PC stores only a hash of each
  device's key. Keys travel in request headers, never in web addresses, and the server's log file doesn't
  contain the sign-in link or pairing codes (run `obot-server token` or `obot-server pair` for those).
* Phone notifications are encrypted for the phone, so Apple's or Google's push service can't read them.
* Requests from other websites and unknown host names are refused, and repeated wrong
  tries (20 in a minute) lock that address out for 5 minutes.
* GitHub access is saved encrypted on the PC like the other connections, and only the Bots you pick can
  use it. Bots run `git` with the key passed in memory, so it's never written into a repository's settings.
* **Permissions:** Settings › Computer › **Running actions on this computer** is *Ask every time* (default), *Always allow* or
  *Never allow* (which also blocks sandboxed commands). With *Ask every time*, **Auto-Review** (Settings › Permissions) approves low-risk actions by itself. It
  judges how risky an action is, using your rules and your recent messages, and asks you about the risky ones (deleting
  outside the Bot's folder, logging in, passwords, payments, system changes) with an **Allow / Always allow / Deny** card. Sending
  email, inviting people, sharing Drive files and deleting always ask.
* **Let Bots work on this Mac** is off until you turn it on, and the switch and folder list are saved on the Mac: the
  PC can't change them. The Mac refuses files outside the folders you picked, and runs each command in the macOS
  sandbox, where it can change files only inside those folders and can't read your other folders (Documents,
  Desktop, other projects, `.ssh`). The PC never connects to the Mac: the Mac's app asks the PC for work. Risky
  actions show the same **Allow / Always allow / Deny** card, marked **On <Mac's name> (your Mac)**. On a Windows or
  Linux device there is no sandbox, so every command asks.
* **Sandbox commands** (Settings › Computer, on a Mac running the Bots): a Bot's shell commands can change files only in
  its folder and the folders you add, and can't read oBot's settings, Vault key, chats or other Bots' files (only its
  own skills, so their scripts run).
* **Vault** passwords, secrets and the API key are encrypted with a key the system keeps (Windows DPAPI,
  the macOS Keychain, or a private file on Linux). Saved values are shown as `••••` if they ever appear
  in a chat or memory. Each Vault item and connected account can be limited to the Bots you pick.
* Bot screens' VNC servers and browser debugging ports listen on 127.0.0.1 inside the PC only.

## Vault (Settings › Vault)

* **Logins**: up to 10 websites, a username, a password and hints. They fill only on `https://` pages
  of those websites and their subdomains. Passwords can't be shown again.
* **Contact info**: name, address, phones and emails. Bots can see it, to fill in forms.
* **Secrets**: environment variables for Bots' commands, like `$GITHUB_TOKEN`.
* **Import** logins from a CSV export of 1Password, Chrome, Edge, Safari / Apple Passwords, Firefox,
  Bitwarden or LastPass. Delete the export afterwards.

Setting up the Google and Microsoft sign-in apps for a build: [docs/connections-setup.md](docs/connections-setup.md).

## Commands on the PC

```powershell
obot-server pair         # new pairing code for another device
obot-server devices      # list paired devices (unpair <id> removes one)
obot-server token        # owner token, for an SSH tunnel instead of Tailscale
Get-Content "$env:LOCALAPPDATA\oBot\obot-server.log" -Tail 50
.\backend\install\windows\install-host.ps1 -Uninstall
```

## Development

```bash
OBOT_UI_DIR=$PWD/frontend/ui cargo run -p obot-server -- --local-only   # UI reloads from disk
cargo run -p obot                                                         # the desktop app
```

`.github/workflows/build.yml` builds the Windows server and the Mac `.dmg` on every push. Repo rules
are in [`CLAUDE.md`](CLAUDE.md).

## License

oBot is licensed under the [GNU Affero General Public License v3.0](LICENSE) (AGPL-3.0-only). You can use,
change and share it, but if you share a changed version, or run one as a service for other people, you must
publish its full source code under the same license. Third-party code in `frontend/ui/vendor/` keeps its own
license (see the license file in each folder).

---

oBot is an independent project, not affiliated with or endorsed by Anthropic.
