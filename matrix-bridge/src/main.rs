#![forbid(unsafe_code)]
//! A bridge between a Matrix homeserver and a Claude Code session, with the
//! commands to set its accounts and rooms up and to post from a shell.

mod bridge;
mod cli;
mod config;
mod error;
mod events;
mod format;
mod handled;
mod matrix;
mod mcp;
mod rooms;

use std::sync::Arc;

use config::{APP, Config};

fn usage() -> String {
    format!(
        "Matrix for a Claude Code session: accounts, the session's channel
bridge, posting from a shell, and a log of every room.

Usage:
  {APP} adduser NAME [--token T]   register NAME, print its password
  {APP} login NAME PASSWORD        save credentials for NAME
  {APP} setup [NAME]               create the rooms of the config (as the user)
  {APP} mcp                        Claude Code channel server (stdio)
  {APP} say [-t TARGET] [-f FILE] [TEXT...]
                                           post text (or stdin), or an image
  {APP} log                        follow every room, append to a log

The homeserver, the rooms and the people are in the config:
$CLAUDE_MATRIX_CONFIG, ~/.config/{APP}/config.toml or /etc/{APP}/config.toml.
Credentials live in ~/.config/{APP}/NAME.json. The account of a session is
$CLAUDE_MATRIX_NICK (or the deprecated $CLAUDE_IRC_NICK), and there `say`
posts through the running bridge."
    )
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().filter(|a| *a != "-h" && *a != "--help") else {
        println!("{}", usage());
        return;
    };
    if !["mcp", "adduser", "login", "setup", "say", "log"].contains(&command.as_str()) {
        eprintln!("{}", usage());
        std::process::exit(2);
    }
    let cfg = match Config::load() {
        Ok(cfg) => Arc::new(cfg),
        Err(e) => {
            eprintln!("{APP}: {e}");
            std::process::exit(1);
        }
    };
    matrix::set_max_body(cfg.max_body);
    let rest = &args[1..];
    let done = match command.as_str() {
        "mcp" => {
            mcp::serve(cfg).await;
            Ok(0)
        }
        "adduser" => cli::adduser(&cfg, rest).await,
        "login" => cli::login(&cfg, rest).await,
        "setup" => cli::setup(&cfg, rest).await,
        "say" => cli::say(&cfg, rest).await,
        _ => cli::log(&cfg, rest).await,
    };
    match done {
        Ok(status) => std::process::exit(status),
        Err(e) => {
            eprintln!("{APP} {command}: {e}");
            std::process::exit(1);
        }
    }
}
