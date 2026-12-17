//! The part of the Matrix client-server API the bridge uses, and the
//! credentials it keeps.

use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::Config;
use crate::error::{Error, log_err};
use crate::{events, format};

const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'.')
    .remove(b'-')
    .remove(b'~');
const TIMEOUT: Duration = Duration::from_secs(60);

/// A part of a path or a query, quoted.
pub fn q(text: &str) -> String {
    utf8_percent_encode(text, UNRESERVED).to_string()
}

#[derive(Clone, Copy)]
enum Body<'a> {
    None,
    Json(&'a Value),
    Raw(&'a [u8], &'a str),
}

/// How often a request the server says to wait for is made again.
const WAITS: u32 = 5;

/// How long a server that answers 429 says to wait: at most a minute.
fn retry_after(headers: &reqwest::header::HeaderMap, body: &Value) -> Duration {
    let ms = body
        .get("retry_after_ms")
        .and_then(Value::as_f64)
        .or_else(|| {
            let seconds = headers
                .get("retry-after")?
                .to_str()
                .ok()?
                .trim()
                .parse::<f64>()
                .ok()?;
            Some(seconds * 1000.0)
        });
    Duration::from_millis(ms.unwrap_or(1000.0).clamp(100.0, 60_000.0) as u64)
}

async fn request(
    url: &str,
    method: Method,
    path: &str,
    body: Body<'_>,
    token: Option<&str>,
    timeout: Duration,
) -> Result<reqwest::Response, Error> {
    static HTTP: std::sync::LazyLock<reqwest::Client> =
        std::sync::LazyLock::new(reqwest::Client::new);
    let mut waits = 0;
    loop {
        let mut req = HTTP
            .request(method.clone(), format!("{url}{path}"))
            .timeout(timeout);
        req = match body {
            Body::None => req,
            Body::Json(value) => req.json(value),
            Body::Raw(data, ctype) => req.header("Content-Type", ctype).body(data.to_vec()),
        };
        if let Some(token) = token {
            req = req.bearer_auth(token);
        }
        let response = req.send().await?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        // What an error says is small: one that is not is not read.
        let body = body_of(response, MAX_BODY.load(Ordering::Relaxed).min(1024 * 1024))
            .await
            .unwrap_or_default();
        let body = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
        if status == 429 && waits < WAITS {
            // The server says when to ask again: it is asked then, not sooner.
            waits += 1;
            tokio::time::sleep(retry_after(&headers, &body)).await;
            continue;
        }
        return Err(Error::Matrix { status, body });
    }
}

/// The most bytes of an answer of the homeserver that is taken in, media
/// apart: `homeserver.max_body`. One program has one homeserver.
static MAX_BODY: AtomicU64 = AtomicU64::new(u64::MAX);

/// The last sync that was too long was so with one event a room.
static TOO_LONG_AT_ONE: AtomicBool = AtomicBool::new(false);

pub fn set_max_body(bytes: u64) {
    MAX_BODY.store(bytes, Ordering::Relaxed);
}

/// The body of an answer, if it is of at most `max` bytes: no more of it is
/// taken in than that, whatever the server says its size is.
async fn body_of(mut response: reqwest::Response, max: u64) -> Result<Vec<u8>, Error> {
    let too_big = || Error::Other(format!("it is larger than {max} bytes"));
    if response.content_length().is_some_and(|size| size > max) {
        return Err(too_big());
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if (data.len() + chunk.len()) as u64 > max {
            return Err(too_big());
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

async fn as_json(response: reqwest::Response) -> Result<Value, Error> {
    let body = body_of(response, MAX_BODY.load(Ordering::Relaxed))
        .await
        .map_err(|e| Error::Other(format!("the server's answer: {e}")))?;
    if body.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&body)
        .map_err(|e| Error::Other(format!("the server's answer is not JSON: {e}")))
}

fn field(value: &Value, key: &str) -> Result<String, Error> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or_else(|| Error::Other(format!("the server's answer has no {key}")))
}

// --- Credentials ------------------------------------------------------------

#[derive(Serialize, Deserialize)]
pub struct Creds {
    pub user_id: String,
    pub access_token: String,
    pub device_id: Option<String>,
    pub password: Option<String>,
}

pub fn creds_path(cfg: &Config, name: &str) -> PathBuf {
    cfg.credentials.join(format!("{name}.json"))
}

pub fn load_creds(cfg: &Config, name: &str) -> Result<Creds, Error> {
    let path = creds_path(cfg, name);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
    serde_json::from_str(&text).map_err(|e| Error::Other(format!("{}: {e}", path.display())))
}

/// Writes a file only its owner can read, in a directory likewise, all at once.
pub fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(text.as_bytes())?;
    drop(file);
    std::fs::rename(&tmp, path)
}

pub fn save_creds(cfg: &Config, name: &str, creds: &Creds) -> Result<(), Error> {
    let text = serde_json::to_string(creds).expect("credentials are text");
    Ok(write_private(&creds_path(cfg, name), &text)?)
}

/// A password of `bytes` random bytes, in letters safe in a URL.
pub fn password(bytes: usize) -> Result<String, Error> {
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut random = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
    let mut out = String::new();
    for chunk in random.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, b| (n << 8) | *b as u32) << (8 * (3 - chunk.len()));
        for i in 0..=chunk.len() {
            out.push(LETTERS[(n >> (18 - 6 * i)) as usize & 63] as char);
        }
    }
    Ok(out)
}

pub fn first_token(cfg: &Config) -> Result<String, Error> {
    let path = &cfg.registration_tokens;
    let text =
        std::fs::read_to_string(path).map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
    Ok(text.lines().next().unwrap_or("").trim().to_string())
}

pub async fn register(
    cfg: &Config,
    name: &str,
    password: &str,
    token: &str,
) -> Result<Value, Error> {
    cfg.need_server()?;
    let mut body = json!({"username": name, "password": password, "inhibit_login": false,
                          "initial_device_display_name": format!("{} {name}", crate::config::APP)});
    let mut session = Value::Null;
    for _ in 0..4 {
        let asked = match request(
            &cfg.url,
            Method::POST,
            "/_matrix/client/v3/register",
            Body::Json(&body),
            None,
            TIMEOUT,
        )
        .await
        {
            Ok(response) => return as_json(response).await,
            Err(Error::Matrix { status: 401, body }) if body.get("flows").is_some() => body,
            Err(e) => return Err(e),
        };
        if let Some(s) = asked.get("session") {
            session = s.clone();
        }
        // The next stage of the first way in which isn't done yet.
        let done: Vec<&str> = asked["completed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let stage = asked["flows"][0]["stages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|s| !done.contains(s))
            .ok_or_else(|| {
                Error::Other("the server asks for no stage of registration that is left".into())
            })?;
        let mut auth = json!({"type": stage, "session": session});
        if stage == "m.login.registration_token" {
            auth["token"] = json!(token);
        }
        body["auth"] = auth;
    }
    Err(Error::Other("registration did not complete".into()))
}

pub async fn login(cfg: &Config, name: &str, password: &str) -> Result<Value, Error> {
    cfg.need_server()?;
    let body = json!({
        "type": "m.login.password",
        "identifier": {"type": "m.id.user", "user": name},
        "password": password,
        "initial_device_display_name": format!("{} {name}", crate::config::APP),
    });
    as_json(
        request(
            &cfg.url,
            Method::POST,
            "/_matrix/client/v3/login",
            Body::Json(&body),
            None,
            TIMEOUT,
        )
        .await?,
    )
    .await
}

pub fn creds_from(answer: &Value, password: &str) -> Result<Creds, Error> {
    Ok(Creds {
        user_id: field(answer, "user_id")?,
        access_token: field(answer, "access_token")?,
        device_id: answer
            .get("device_id")
            .and_then(Value::as_str)
            .map(String::from),
        password: Some(password.to_string()),
    })
}

/// The saved credentials of an account, which is made first if it may be and
/// there are none.
pub async fn creds_for(cfg: &Config, name: &str, auto_register: bool) -> Result<Creds, Error> {
    if !auto_register || creds_path(cfg, name).exists() {
        return load_creds(cfg, name);
    }
    let token = first_token(cfg)?;
    let password = password(18)?;
    let creds = creds_from(&register(cfg, name, &password, &token).await?, &password)?;
    save_creds(cfg, name, &creds)?;
    Ok(creds)
}

// --- A logged-in account ------------------------------------------------------

pub struct Client {
    url: String,
    token: String,
    /// The account's full user id.
    pub me: String,
    txn: AtomicU64,
}

impl Client {
    pub fn new(cfg: &Config, creds: Creds) -> Result<Client, Error> {
        cfg.need_server()?;
        Ok(Client {
            url: cfg.url.clone(),
            token: creds.access_token,
            me: creds.user_id,
            txn: AtomicU64::new(0),
        })
    }

    pub async fn get(&self, path: &str) -> Result<Value, Error> {
        as_json(
            request(
                &self.url,
                Method::GET,
                path,
                Body::None,
                Some(&self.token),
                TIMEOUT,
            )
            .await?,
        )
        .await
    }

    pub async fn send_json(
        &self,
        method: Method,
        path: &str,
        body: &Value,
    ) -> Result<Value, Error> {
        as_json(
            request(
                &self.url,
                method,
                path,
                Body::Json(body),
                Some(&self.token),
                TIMEOUT,
            )
            .await?,
        )
        .await
    }

    /// One sync: of everything as it is now, or of what came after `since`,
    /// for which it waits `wait_ms`. `limit` is how many messages of a room
    /// it gives at most: the newest.
    pub async fn sync(
        &self,
        limit: Option<u32>,
        since: Option<&str>,
        wait_ms: Option<u32>,
    ) -> Result<events::Sync, Error> {
        let mut query = Vec::new();
        if let Some(limit) = limit {
            let filter = json!({"room": {"timeline": {"limit": limit}}});
            query.push(format!("filter={}", q(&filter.to_string())));
        }
        if let Some(wait) = wait_ms {
            query.push(format!("timeout={wait}"));
        }
        if let Some(since) = since {
            query.push(format!("since={}", q(since)));
        }
        let path = format!("/_matrix/client/v3/sync?{}", query.join("&"));
        let response = request(
            &self.url,
            Method::GET,
            &path,
            Body::None,
            Some(&self.token),
            Duration::from_secs(90),
        )
        .await?;
        // One that is too long is given up as soon as it is known to be, and
        // not kept: whoever asked can ask for less.
        let body = match body_of(response, MAX_BODY.load(Ordering::Relaxed)).await {
            Err(Error::Other(e)) => return Err(Error::TooLong(e)),
            other => other?,
        };
        events::Sync::read(&body).map_err(Error::Unreadable)
    }

    /// A sync whose answer is of a size to be taken in. One that is too long
    /// is asked for again from the same place with half as much of each room's
    /// timeline, down to one event: what is left out makes the timeline
    /// `limited`, which the session is told. With it comes the limit it took.
    /// If one event a room is too much as well, it can't be read at all.
    pub async fn sync_fitting(
        &self,
        backlog: u32,
        since: Option<&str>,
        wait_ms: Option<u32>,
    ) -> Result<(events::Sync, u32), Error> {
        // After a sync that was too long with one event a room, it is first
        // asked whether that is still so, before all the steps down to one
        // are gone through again: two requests a try, where it was seven.
        if TOO_LONG_AT_ONE.load(Ordering::Relaxed) && backlog > 1 {
            match self.sync(Some(backlog), since, wait_ms).await {
                Err(Error::TooLong(_)) => {}
                other => {
                    TOO_LONG_AT_ONE.store(false, Ordering::Relaxed);
                    return other.map(|r| (r, backlog));
                }
            }
            match self.sync(Some(1), since, wait_ms).await {
                Err(Error::TooLong(e)) => {
                    return Err(Error::Unreadable(format!(
                        "with the last message of each room, {e}"
                    )));
                }
                Err(e) => return Err(e),
                // It fits again: how much of it does is found as at first.
                Ok(_) => TOO_LONG_AT_ONE.store(false, Ordering::Relaxed),
            }
        }
        let mut limit = backlog;
        loop {
            match self.sync(Some(limit), since, wait_ms).await {
                Err(Error::TooLong(e)) if limit > 1 => {
                    log_err(format!(
                        "a sync with the last {limit} messages of each room is too long ({e}): \
                         asking for half as many"
                    ));
                    limit /= 2;
                }
                Err(Error::TooLong(e)) => {
                    TOO_LONG_AT_ONE.store(true, Ordering::Relaxed);
                    return Err(Error::Unreadable(format!(
                        "with the last {limit} messages of each room, {e}"
                    )));
                }
                other => return other.map(|r| (r, limit)),
            }
        }
    }

    pub async fn resolve(&self, alias: &str) -> Result<String, Error> {
        field(
            &self
                .get(&format!("/_matrix/client/v3/directory/room/{}", q(alias)))
                .await?,
            "room_id",
        )
    }

    pub async fn join(&self, room: &str) -> Result<String, Error> {
        let path = format!("/_matrix/client/v3/join/{}", q(room));
        field(
            &self.send_json(Method::POST, &path, &json!({})).await?,
            "room_id",
        )
    }

    pub async fn send(&self, room_id: &str, content: &Value) -> Result<String, Error> {
        let n = self.txn.fetch_add(1, Ordering::Relaxed) + 1;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let path = format!(
            "/_matrix/client/v3/rooms/{}/send/m.room.message/{}-{n}",
            q(room_id),
            now.as_millis()
        );
        field(
            &self.send_json(Method::PUT, &path, content).await?,
            "event_id",
        )
    }

    /// Posts markdown. Who it names with `@name` is mentioned, and so is
    /// everyone in `mentions`.
    pub async fn send_text(
        &self,
        cfg: &Config,
        room_id: &str,
        text: &str,
        mentions: &[String],
    ) -> Result<String, Error> {
        let mut user_ids: std::collections::BTreeSet<String> = format::at_names(text)
            .iter()
            .map(|n| format!("@{n}:{}", cfg.server_name))
            .collect();
        user_ids.extend(mentions.iter().cloned());
        let content = json!({
            "msgtype": "m.text", "body": format::plain(text),
            "format": "org.matrix.custom.html", "formatted_body": format::to_html(text),
            "m.mentions": {"user_ids": user_ids},
        });
        self.send(room_id, &content).await
    }

    /// Posts a file: as an image if it is one.
    pub async fn send_image(
        &self,
        room_id: &str,
        path: &Path,
        caption: &str,
    ) -> Result<String, Error> {
        let data =
            std::fs::read(path).map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
        let size = data.len();
        let mime = mime_guess::from_path(path)
            .first_raw()
            .unwrap_or("application/octet-stream");
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let upload = format!("/_matrix/media/v3/upload?filename={}", q(&name));
        let response = request(
            &self.url,
            Method::POST,
            &upload,
            Body::Raw(&data, mime),
            Some(&self.token),
            TIMEOUT,
        )
        .await?;
        let mxc = field(&as_json(response).await?, "content_uri")?;
        let content = json!({
            "msgtype": if mime.starts_with("image/") { "m.image" } else { "m.file" },
            "body": if caption.is_empty() { &name } else { caption },
            "filename": name, "url": mxc,
            "info": {"mimetype": mime, "size": size},
        });
        self.send(room_id, &content).await
    }

    /// A page of a room's history, from its end or from `from`, the newest
    /// first: its events as they were written, and where the next page
    /// starts, if there is one.
    pub async fn messages(
        &self,
        room_id: &str,
        from: Option<&str>,
        limit: u32,
    ) -> Result<(Vec<events::Raw>, Option<String>), Error> {
        let mut path = format!(
            "/_matrix/client/v3/rooms/{}/messages?dir=b&limit={limit}",
            q(room_id)
        );
        if let Some(from) = from {
            path.push_str(&format!("&from={}", q(from)));
        }
        let page = self.get(&path).await?;
        let chunk = match page.get("chunk") {
            Some(chunk @ Value::Array(_)) => {
                serde_json::from_value(chunk.clone()).map_err(|e| Error::Other(e.to_string()))?
            }
            _ => Vec::new(),
        };
        let end = page.get("end").and_then(Value::as_str).map(String::from);
        Ok((chunk, end))
    }

    /// Says a message was read.
    pub async fn receipt(&self, room_id: &str, event_id: &str) -> Result<(), Error> {
        let path = format!(
            "/_matrix/client/v3/rooms/{}/receipt/m.read/{}",
            q(room_id),
            q(event_id)
        );
        self.send_json(Method::POST, &path, &json!({})).await?;
        Ok(())
    }

    /// Fetches media from the homeserver, if it is of at most `max` bytes.
    /// `server` and `media_id` are the two parts of its address.
    pub async fn download(&self, server: &str, media_id: &str, max: u64) -> Result<Vec<u8>, Error> {
        let path = format!(
            "/_matrix/client/v1/media/download/{}/{}",
            q(server),
            q(media_id)
        );
        let response = request(
            &self.url,
            Method::GET,
            &path,
            Body::None,
            Some(&self.token),
            TIMEOUT,
        )
        .await?;
        body_of(response, max).await
    }

    async fn direct_rooms(&self) -> Value {
        let path = format!(
            "/_matrix/client/v3/user/{}/account_data/m.direct",
            q(&self.me)
        );
        match self.get(&path).await {
            Ok(direct) if direct.is_object() => direct,
            _ => json!({}),
        }
    }

    /// Records a direct chat in the account's `m.direct`.
    pub async fn add_direct(&self, peer: &str, room_id: &str) -> Result<(), Error> {
        let mut direct = self.direct_rooms().await;
        let rooms = &mut direct[peer];
        if !rooms.is_array() {
            *rooms = json!([]);
        }
        let list = rooms.as_array_mut().expect("it was made a list");
        if list.iter().any(|r| r == room_id) {
            return Ok(());
        }
        list.push(json!(room_id));
        let path = format!(
            "/_matrix/client/v3/user/{}/account_data/m.direct",
            q(&self.me)
        );
        self.send_json(Method::PUT, &path, &direct)
            .await
            .map(|_| ())
    }

    /// The direct room with peer, made if there's none.
    pub async fn dm_room(&self, peer: &str) -> Result<String, Error> {
        let direct = self.direct_rooms().await;
        let joined = self.get("/_matrix/client/v3/joined_rooms").await?;
        let joined: Vec<&str> = joined["joined_rooms"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        for room in direct[peer]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if joined.contains(&room) {
                return Ok(room.to_string());
            }
        }
        let made = self
            .send_json(
                Method::POST,
                "/_matrix/client/v3/createRoom",
                &json!({"is_direct": true, "invite": [peer], "preset": "trusted_private_chat"}),
            )
            .await?;
        let room_id = field(&made, "room_id")?;
        self.add_direct(peer, &room_id).await?;
        Ok(room_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_long_a_server_says_to_wait() {
        let mut headers = reqwest::header::HeaderMap::new();
        assert_eq!(
            retry_after(&headers, &json!({"retry_after_ms": 2500})).as_millis(),
            2500
        );
        assert_eq!(retry_after(&headers, &json!({})).as_millis(), 1000);
        assert_eq!(
            retry_after(&headers, &json!({"retry_after_ms": "soon"})).as_millis(),
            1000
        );
        assert_eq!(
            retry_after(&headers, &json!({"retry_after_ms": 1e12})).as_millis(),
            60_000
        );
        assert_eq!(
            retry_after(&headers, &json!({"retry_after_ms": -5})).as_millis(),
            100
        );
        headers.insert("retry-after", "3".parse().unwrap());
        assert_eq!(retry_after(&headers, &json!({})).as_millis(), 3000);
        assert_eq!(
            retry_after(&headers, &json!({"retry_after_ms": 200})).as_millis(),
            200
        );
    }

    #[test]
    fn quoting() {
        assert_eq!(q("#a:b.c/d e~_-"), "%23a%3Ab.c%2Fd%20e~_-");
    }

    #[test]
    fn passwords() {
        // As many letters as base64 without padding has.
        assert_eq!(password(18).unwrap().len(), 24);
        assert_eq!(password(15).unwrap().len(), 20);
        assert_eq!(password(16).unwrap().len(), 22);
        assert_ne!(password(18).unwrap(), password(18).unwrap());
    }
}
