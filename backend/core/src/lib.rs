//! obot-core: everything that runs on the bot's "computer".
//!
//! - `api`      HTTP + WebSocket server the UI talks to
//! - `runner`   runs Claude Code (`claude -p ...`) for each bot and turns its output into chat messages
//! - `mcp`      tiny MCP server that Claude Code calls to ask the user for permission
//! - `db`       SQLite storage for bots, messages and usage
//! - `config`   settings file (token, auth mode, permissions, vault, ...)
//! - `security` device pairing, per-device tokens, Origin/Host checks, failed-login limits

pub mod accounts;
pub mod api;
pub mod backup;
pub mod bots;
pub mod calendar;
mod calendar_google;
mod calendar_outlook;
pub mod computer;
pub mod config;
pub mod db;
pub mod discover;
pub mod drive;
pub mod email;
pub mod group;
pub mod hooks;
pub mod jobs;
pub mod logins;
pub mod markdown;
pub mod media;
pub mod memory_tidy;
pub mod mcp;
pub mod migrate;
pub mod github;
pub mod pages;
pub mod persona;
pub mod push;
pub mod reactions;
pub mod relay;
pub mod review;
pub mod routine_run;
pub mod routines;
pub mod runner;
pub mod runner_sandbox;
pub mod runner_status;
pub mod runner_turn;
pub mod sandbox;
pub mod screen;
pub mod secure_form;
pub mod security;
pub mod skills;
pub mod state;
pub mod this_computer;
pub mod tools;
pub mod update;
pub mod user_computers;
pub mod util;
pub mod vault;

pub use api::{start, ServeOptions, StartedServer};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
