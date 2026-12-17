//! The commands besides `mcp`: accounts, rooms, posting from a shell, and
//! the log of every room.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use reqwest::Method;
use serde_json::{Value, json};

use crate::bridge::usable;
use crate::config::{APP, Config, bare};
use crate::error::Error;
use crate::events::{Event, State, Sync};
use crate::matrix::{self, Client, creds_from, creds_path, load_creds, save_creds};
use crate::rooms::Rooms;

fn usage(text: &str) -> Result<i32, Error> {
    eprintln!("{text}");
    Ok(2)
}

pub async fn adduser(cfg: &Config, args: &[String]) -> Result<i32, Error> {
    let Some(name) = args.first().filter(|a| !a.starts_with('-')) else {
        return usage(&format!("usage: {APP} adduser NAME [--token T]"));
    };
    let token = match args.iter().position(|a| a == "--token") {
        Some(n) => match args.get(n + 1) {
            Some(token) => token.clone(),
            None => return usage(&format!("{APP} adduser: --token needs a value")),
        },
        None => matrix::first_token(cfg)?,
    };
    let password = matrix::password(15)?;
    let made = matrix::register(cfg, name, &password, &token).await?;
    println!(
        "user: {}\npassword: {password}",
        made["user_id"].as_str().unwrap_or("")
    );
    Ok(0)
}

pub async fn login(cfg: &Config, args: &[String]) -> Result<i32, Error> {
    let [name, password] = args else {
        return usage(&format!("usage: {APP} login NAME PASSWORD"));
    };
    let answer = matrix::login(cfg, name, password).await?;
    save_creds(cfg, name, &creds_from(&answer, password)?)?;
    println!("saved {}", creds_path(cfg, name).display());
    Ok(0)
}

/// Makes the rooms of the config that aren't there yet.
pub async fn setup(cfg: &Config, args: &[String]) -> Result<i32, Error> {
    let Some(name) = args.first().or(cfg.user.as_ref()) else {
        return usage(&format!(
            "usage: {APP} setup NAME (or set people.user in the config)"
        ));
    };
    let client = Client::new(cfg, load_creds(cfg, name)?)?;
    for room in &cfg.rooms {
        let alias = room.alias.trim_start_matches('#');
        if let Ok(room_id) = client.resolve(&cfg.full_alias(alias)).await {
            println!("#{alias}: exists ({room_id})");
            continue;
        }
        let made = client
            .send_json(Method::POST, "/_matrix/client/v3/createRoom", &json!({
                "room_alias_name": alias, "name": room.name.as_deref().unwrap_or(alias), "topic": room.topic,
                "preset": if room.invite_only { "private_chat" } else { "public_chat" },
                "visibility": if room.invite_only { "private" } else { "public" },
            }))
            .await?;
        println!(
            "#{alias}: created ({})",
            made["room_id"].as_str().unwrap_or("")
        );
    }
    Ok(0)
}

/// Asks the running bridge of this name to post, if there is one.
fn say_through_bridge(cfg: &Config, request: &Value) -> Option<String> {
    let path = cfg.socket();
    if cfg.nick.is_empty() || !path.exists() {
        return None;
    }
    let mut stream = UnixStream::connect(path).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(60)))
        .ok()?;
    stream.write_all(request.to_string().as_bytes()).ok()?;
    stream.shutdown(std::net::Shutdown::Write).ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    Some(answer.trim().to_string())
}

pub async fn say(cfg: &Config, mut args: &[String]) -> Result<i32, Error> {
    let mut target = cfg.default_room.clone();
    let mut file = None;
    while let Some(flag) = args.first().filter(|a| *a == "-t" || *a == "-f") {
        let Some(value) = args.get(1) else {
            return usage(&format!("{APP} say: {flag} needs a value"));
        };
        if flag == "-t" {
            target = value.clone();
        } else {
            file = Some(std::path::absolute(value)?);
        }
        args = &args[2..];
    }
    let text = if !args.is_empty() || file.is_some() {
        args.join(" ")
    } else {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        text
    };
    if file.is_none() && text.trim().is_empty() {
        return usage(&format!("{APP} say: nothing to say"));
    }
    let request = json!({"target": target, "text": text, "file": file});
    if let Some(answer) = say_through_bridge(cfg, &request) {
        println!("{answer}");
        return Ok(if answer.starts_with("ok") { 0 } else { 1 });
    }
    let name = if cfg.nick.is_empty() {
        cfg.account.as_deref().unwrap_or("")
    } else {
        &cfg.nick
    };
    if name.is_empty() {
        eprintln!("{APP} say: no account (set CLAUDE_MATRIX_ACCOUNT)");
        return Ok(1);
    }
    let client = Client::new(cfg, load_creds(cfg, name)?)?;
    let room = if target.starts_with('#') {
        client.resolve(&cfg.full_alias(&target)).await?
    } else if target.starts_with('!') {
        target.clone()
    } else {
        let peer = cfg.user_id(&target);
        if !cfg.is_human(&peer) {
            eprintln!(
                "{APP} say: direct messages only go to {}",
                cfg.human_names().join(" or ")
            );
            return Ok(1);
        }
        client.dm_room(&peer).await?
    };
    match &file {
        Some(file) => client.send_image(&room, file, text.trim()).await?,
        None => {
            client
                .send_text(cfg, &room, text.trim_end_matches('\n'), &[])
                .await?
        }
    };
    println!("ok: sent to {target}");
    Ok(0)
}

/// Follows every room as one account and appends each message to the log.
/// It keeps the place it has got to, and carries on from there after an error
/// and at its next start, so that what was said in between is logged too.
pub async fn log(cfg: &Config, _args: &[String]) -> Result<i32, Error> {
    let Some(name) = cfg.account.as_ref().or(cfg.log_account.as_ref()) else {
        return usage(&format!(
            "{APP} log: no account (set CLAUDE_MATRIX_ACCOUNT)"
        ));
    };
    if let Some(dir) = cfg.log.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // A line has the time its message was sent (`at`, in milliseconds), or now.
    let write = |line: String, at: Option<f64>| {
        let at = at.and_then(crate::bridge::local_time);
        let at = at
            .unwrap_or_else(chrono::Local::now)
            .format("%Y-%m-%dT%H:%M:%S");
        let file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&cfg.log);
        if let Err(e) = file.and_then(|mut f| writeln!(f, "{at} {line}")) {
            eprintln!("{APP} log: {}: {e}", cfg.log.display());
        }
    };
    let place = cfg.state.join(format!("log-{name}.json"));
    let mut since = std::fs::read_to_string(&place)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|saved| saved.get("since")?.as_str().map(String::from));
    loop {
        let Err(e) = follow(cfg, name, &place, &mut since, &write).await;
        write(format!("-- disconnected: {e}"), None);
        // The server may not know the place, or what it has from there can't
        // be read, however little of it is asked for: go on from now. The
        // line above is in the log, where the gap is.
        if matches!(
            e,
            Error::Matrix {
                status: 400 | 404,
                ..
            } | Error::Unreadable(_)
        ) {
            since = None;
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

async fn follow(
    cfg: &Config,
    name: &str,
    place: &Path,
    since: &mut Option<String>,
    write: &impl Fn(String, Option<f64>),
) -> Result<std::convert::Infallible, Error> {
    let client = Client::new(cfg, load_creds(cfg, name)?)?;
    let mut rooms = Rooms::default();
    for room in cfg.rooms.iter().filter(|r| !r.invite_only) {
        match client.join(&cfg.full_alias(&room.alias)).await {
            Err(e @ Error::Matrix { .. }) => write(format!("-- join #{}: {e}", room.alias), None),
            other => drop(other?),
        }
    }
    write(format!("-- connected as {name}"), None);
    // The rooms as they are now, for their names: none of it is logged.
    let (mut r, _): (Sync, u32) = client.sync_fitting(cfg.backlog, None, None).await?;
    if since.as_ref().is_some_and(|s| !usable(s, &r.next_batch)) {
        *since = None;
    }
    let mut first = true;
    loop {
        if !first {
            (r, _) = client
                .sync_fitting(cfg.backlog, since.as_deref(), Some(30000))
                .await?;
        }
        rooms.learn_account_data(&r.account_data.events);
        for (room_id, invited) in &r.rooms.invite {
            let events = &invited.invite_state.events;
            let mine = events
                .iter()
                .filter_map(|e| Event::read(e).ok())
                .find_map(|e| match e.state() {
                    Some(State::Member(member)) if member.user == client.me => {
                        Some((e.sender, member.direct))
                    }
                    _ => None,
                });
            let Some((Some(sender), direct)) = mine else {
                continue;
            };
            if !cfg.is_human(&sender) {
                continue;
            }
            client.join(room_id).await?;
            rooms.learn(&client.me, room_id, events.iter());
            if direct {
                rooms.set_direct(room_id, &sender);
                client.add_direct(&sender, room_id).await?;
            }
            write(
                format!("-- joined {} (invited by {sender})", rooms.name(room_id)),
                None,
            );
        }
        for (room_id, room) in &r.rooms.join {
            rooms.learn(
                &client.me,
                room_id,
                room.state.events.iter().chain(&room.timeline.events),
            );
            if first {
                continue;
            }
            for event in room
                .timeline
                .events
                .iter()
                .filter_map(|e| Event::read(e).ok())
            {
                if !event.is("m.room.message") || event.sender.as_deref() == Some(&client.me) {
                    continue;
                }
                let body = event
                    .content
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let place = if rooms.direct.contains_key(room_id) {
                    "DM".to_string()
                } else {
                    rooms.name(room_id)
                };
                let sender = bare(event.sender.as_deref().unwrap_or("?"));
                // One line, whatever is in the room's name, the sender or the text.
                let line = crate::bridge::one_line(&format!("{place} <{sender}> {body}"));
                write(line, event.origin_server_ts);
            }
        }
        if first {
            first = false;
            since.get_or_insert_with(|| r.next_batch.clone());
            continue;
        }
        if since.as_deref() != Some(&r.next_batch) {
            *since = Some(r.next_batch.clone());
            let saved = json!({"since": r.next_batch}).to_string();
            if let Err(e) = matrix::write_private(place, &saved) {
                eprintln!("{APP} log: {}: {e}", place.display());
            }
        }
    }
}
