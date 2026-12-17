//! The MCP server Claude Code starts: JSON-RPC on stdin and stdout, a line
//! each. It is written out here because it is small, and because what it
//! pushes (`notifications/claude/channel`) must be known to have been written.

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use serde_json::value::RawValue;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;

use crate::bridge::{Bridge, emit_line, guarded};
use crate::config::Config;
use crate::error::log_err;
use crate::events::truthy;

fn tools(cfg: &Config) -> Value {
    let described = |tool: &str, default: &str| {
        let given = cfg.tools.get(tool).and_then(|t| t.description.clone());
        given.unwrap_or_else(|| default.to_string())
    };
    let param = |tool: &str, name: &str, kind: &str, default: Option<&str>| {
        let given = cfg
            .tools
            .get(tool)
            .and_then(|t| t.params.get(name).cloned());
        match given.or(default.map(String::from)) {
            Some(text) => json!({"type": kind, "description": text}),
            None => json!({"type": kind}),
        }
    };
    json!([
        {"name": "reply",
         "description": described("reply", "Post a message to a room you're in or to a person directly. \
                                            Markdown code blocks and `code` render."),
         "inputSchema": {"type": "object", "properties": {
             "chat_id": param("reply", "chat_id", "string", Some("From the event")),
             "text": param("reply", "text", "string", None)}, "required": ["chat_id", "text"]}},
        {"name": "post_image",
         "description": described("post_image", "Post an image (PNG, JPEG, GIF, WebP, SVG) or other file \
                                                 to a room or to a person directly."),
         "inputSchema": {"type": "object", "properties": {
             "chat_id": param("post_image", "chat_id", "string", None),
             "path": param("post_image", "path", "string", Some("Absolute path to the file")),
             "caption": param("post_image", "caption", "string", None)}, "required": ["chat_id", "path"]}},
        {"name": "room_history",
         "description": described("room_history", "Recent messages you've seen, oldest first, optionally \
                                                   for one chat. Also clears the pending digest."),
         "inputSchema": {"type": "object", "properties": {
             "chat_id": param("room_history", "chat_id", "string", None),
             "limit": param("room_history", "limit", "integer", None)}}},
        {"name": "rooms",
         "description": described("rooms", "The rooms and direct chats you're in."),
         "inputSchema": {"type": "object", "properties": {}}},
    ])
}

async fn answer(bridge: &Bridge, msg: &Value) -> Option<Value> {
    // What has no id asks for no answer.
    let id = msg.get("id").filter(|id| !id.is_null())?;
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params");
    let result = match method {
        "initialize" => {
            let version = params.and_then(|p| p.get("protocolVersion")).cloned();
            json!({"protocolVersion": version.unwrap_or(json!("2025-06-18")),
                   "capabilities": {"experimental": {"claude/channel": {}}, "tools": {}},
                   "serverInfo": {"name": bridge.cfg.mcp_name, "version": "1"},
                   "instructions": bridge.cfg.instructions})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools(&bridge.cfg)}),
        "tools/call" => {
            let name = params
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let none = json!({});
            let args = params
                .and_then(|p| p.get("arguments"))
                .filter(|a| truthy(a))
                .unwrap_or(&none);
            match bridge.call_tool(name, args).await {
                Ok(text) => json!({"content": [{"type": "text", "text": text}]}),
                Err(e) => {
                    json!({"content": [{"type": "text", "text": format!("error: {e}")}], "isError": true})
                }
            }
        }
        _ => {
            return Some(json!({"jsonrpc": "2.0", "id": id,
                               "error": {"code": -32601, "message": format!("method not found: {method}")}}));
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// Posts for `say` in a shell, through the running bridge.
async fn say_socket(bridge: Arc<Bridge>) {
    let path = bridge.cfg.socket();
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(e) => return log_err(format!("{}: {e}", path.display())),
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    loop {
        match listener.accept().await {
            Ok((stream, _)) => drop(tokio::spawn(said(bridge.clone(), stream))),
            Err(e) => {
                log_err(format!("{}: {e}", path.display()));
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn said(bridge: Arc<Bridge>, mut stream: UnixStream) {
    // Under a guard: a fault here is said to who asked, as any other error.
    let outcome = guarded(async {
        let mut data = Vec::new();
        let mut asked = (&mut stream).take(1 << 22);
        let read = asked.read_to_end(&mut data);
        tokio::time::timeout(Duration::from_secs(15), read)
            .await
            .map_err(|_| "nothing was asked")?
            .map_err(|e| e.to_string())?;
        let req: Value = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
        let text = req.get("text").cloned().unwrap_or(json!(""));
        let file = req.get("file").filter(|f| truthy(f));
        let (tool, args) = match file {
            Some(file) => (
                "post_image",
                json!({"chat_id": req["target"], "path": file, "caption": text}),
            ),
            None => ("reply", json!({"chat_id": req["target"], "text": text})),
        };
        bridge
            .call_tool(tool, &args)
            .await
            .map_err(|e| e.to_string())
    })
    .await;
    let outcome: Result<String, String> =
        outcome.unwrap_or_else(|panic| Err(format!("a fault of the bridge: {panic}")));
    let line = match outcome {
        Ok(result) => format!("ok: {result}\n"),
        Err(e) => format!("error: {e}\n"),
    };
    let _ = stream.write_all(line.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// The answer to a request that could not be carried out for a fault here.
fn failed(id: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id,
           "error": {"code": -32603, "message": "internal error: the bridge failed on this request"}})
}

/// Runs a part of the bridge it can't do without: if that part panics, the
/// whole bridge ends, and the session is told by its end that it has none.
fn vital(what: &'static str, part: impl Future<Output = ()> + Send + 'static) {
    watched(part, move |e| {
        log_err(format!("{what} ended badly: {e}: stopping"));
        std::process::exit(1);
    });
}

/// Runs `part` as a task, and `then` if it ends in a panic.
fn watched(
    part: impl Future<Output = ()> + Send + 'static,
    then: impl FnOnce(tokio::task::JoinError) + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    let part = tokio::spawn(part);
    tokio::spawn(async move {
        if let Err(e) = part.await {
            then(e);
        }
    })
}

/// Carries out a request in a task of its own, so that the one who asked is
/// answered even if it panics.
async fn answer_always(bridge: Arc<Bridge>, msg: Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    carried_out(
        id,
        tokio::spawn(async move { answer(&bridge, &msg).await }).await,
    )
}

fn carried_out(
    id: Option<Value>,
    answered: Result<Option<Value>, tokio::task::JoinError>,
) -> Option<Value> {
    answered.unwrap_or_else(|e| {
        log_err(format!("a request ended badly: {e}"));
        id.map(failed)
    })
}

/// An `id` as the one who asked wrote it. A number can be longer than any
/// that is reckoned with here, and is given back digit for digit.
type Id = Box<RawValue>;

/// The `id` in this text, if it is one: a string or a number.
fn id_of(text: &[u8]) -> Option<Id> {
    let id: Value = serde_json::from_slice(text).ok()?;
    (id.is_string() || id.is_number()).then(|| serde_json::from_slice(text).ok())?
}

/// The `id` of a request that could be read, as it was written.
fn id_as_written(line: &[u8]) -> Option<Id> {
    #[derive(serde::Deserialize)]
    struct Asked<'a> {
        #[serde(borrow)]
        id: Option<&'a RawValue>,
    }
    let asked: Asked = serde_json::from_slice(line).ok()?;
    id_of(asked.id?.get().as_bytes())
}

/// An answer as the line it is sent as, under the `id` as it was written.
fn answer_line(answer: &Value, id: Option<&RawValue>) -> String {
    struct Under<'a>(&'a serde_json::Map<String, Value>, &'a RawValue);
    impl serde::Serialize for Under<'_> {
        fn serialize<S: serde::Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeMap;
            let mut map = to.serialize_map(Some(self.0.len()))?;
            for (key, value) in self.0 {
                match key.as_str() {
                    "id" => map.serialize_entry(key, self.1)?,
                    _ => map.serialize_entry(key, value)?,
                }
            }
            map.end()
        }
    }
    match (answer, id) {
        (Value::Object(members), Some(id))
            if members
                .get("id")
                .is_some_and(|id| id.is_number() || id.is_string()) =>
        {
            serde_json::to_string(&Under(members, id)).unwrap_or_else(|_| answer.to_string())
        }
        _ => answer.to_string(),
    }
}

/// The `id` of a request of which only the start is there, if it is in that
/// start: a member of the outermost object, a string or a number.
fn request_id(start: &[u8]) -> Option<Id> {
    let mut at = start.iter().position(|b| !b.is_ascii_whitespace())?;
    if start[at] != b'{' {
        return None;
    }
    at += 1;
    // The end of the string that starts at `from`, which is its first quote.
    let string_end = |from: usize| {
        let mut n = from + 1;
        while n < start.len() {
            match start[n] {
                b'\\' => n += 2,
                b'"' => return Some(n + 1),
                _ => n += 1,
            }
        }
        None
    };
    let skip_space = |mut n: usize| {
        while start.get(n).is_some_and(|b| b.is_ascii_whitespace()) {
            n += 1;
        }
        n
    };
    loop {
        at = skip_space(at);
        if start.get(at) != Some(&b'"') {
            return None;
        }
        let key_end = string_end(at)?;
        let key = &start[at..key_end];
        at = skip_space(key_end);
        if start.get(at) != Some(&b':') {
            return None;
        }
        at = skip_space(at + 1);
        // The value: to the comma or brace that ends it, outside of strings
        // and of what is nested in it.
        let (from, mut depth) = (at, 0usize);
        loop {
            match *start.get(at)? {
                b'"' => {
                    at = string_end(at)?;
                    continue;
                }
                b'{' | b'[' => depth += 1,
                b'}' | b']' if depth > 0 => depth -= 1,
                b',' | b'}' if depth == 0 => break,
                _ => {}
            }
            at += 1;
        }
        if key == b"\"id\"" {
            return id_of(&start[from..at]);
        }
        if start[at] == b'}' {
            return None;
        }
        at += 1;
    }
}

/// How much of the end of a line that is too long is kept.
const TAIL: usize = 512;

/// The `id` of a request of which only the end is there, if it is the last
/// member of the outermost object: the line ends in `,"id":` and a number or
/// a string, and the brace that closes it. In a line that is JSON these
/// bytes can't be the inside of a string: its quotes would be escaped, and
/// the line would go on to close the string. Nor can they be of an object
/// inside: another brace would follow.
fn request_id_at_end(end: &[u8]) -> Option<Id> {
    let rest = end.trim_ascii_end().strip_suffix(b"}")?.trim_ascii_end();
    let from = if rest.ends_with(b"\"") {
        // The quote that opens the string: the nearest before its last that
        // no odd number of backslashes escapes.
        let mut at = rest.len() - 1;
        loop {
            at = rest[..at].iter().rposition(|b| *b == b'"')?;
            let slashes = rest[..at].iter().rev().take_while(|b| **b == b'\\').count();
            if slashes == at {
                return None; // they go back past what is kept
            }
            if slashes % 2 == 0 {
                break at;
            }
        }
    } else {
        let digits = rest
            .iter()
            .rev()
            .take_while(|b| b.is_ascii_digit() || b"+-.eE".contains(b))
            .count();
        rest.len() - digits
    };
    let id = id_of(&rest[from..])?;
    let before = rest[..from].trim_ascii_end().strip_suffix(b":")?;
    let before = before.trim_ascii_end().strip_suffix(b"\"id\"")?;
    before.trim_ascii_end().strip_suffix(b",")?;
    Some(id)
}

enum Line {
    Read,
    /// The line had so many bytes; only its start is kept, and this, its end.
    TooLong(usize, Vec<u8>),
    End,
}

/// Reads one line into `line`, of which no more than `max` bytes are kept in
/// memory: of a longer one, which is read to its end, its first `max` bytes
/// and its last few.
async fn read_line<R: tokio::io::AsyncBufRead + Unpin>(
    from: &mut R,
    line: &mut Vec<u8>,
    max: usize,
) -> Line {
    line.clear();
    let mut seen = 0;
    // The last bytes of it, should it be too long: no more than TAIL.
    let mut tail: Vec<u8> = Vec::new();
    loop {
        let (used, ended) = match from.fill_buf().await {
            Ok([]) | Err(_) => break,
            Ok(buffer) => {
                let end = buffer.iter().position(|b| *b == b'\n');
                let used = end.map_or(buffer.len(), |n| n + 1);
                // As much of it as there is room for, however it comes.
                let room = max.saturating_sub(line.len()).min(used);
                line.extend_from_slice(&buffer[..room]);
                let piece = &buffer[..used];
                tail.extend_from_slice(&piece[piece.len().saturating_sub(TAIL)..]);
                let over = tail.len().saturating_sub(TAIL);
                tail.drain(..over);
                (used, end.is_some())
            }
        };
        from.consume(used);
        seen += used;
        if ended {
            break;
        }
    }
    match seen {
        0 => Line::End,
        // What there was room for is its start, in which who asked may be read.
        n if n > max => Line::TooLong(n, tail),
        _ => Line::Read,
    }
}

pub async fn serve(cfg: Arc<Config>) {
    // Background agents and sessions start their own copy of this server.
    // Only the first per name delivers messages and sends "busy" notes;
    // the rest still sync, so their tools work.
    let mut passive = false;
    let mut _lock = None;
    if !cfg.nick.is_empty() {
        match std::fs::File::create(cfg.lock()) {
            Ok(file) => {
                if file.try_lock().is_err() {
                    passive = true;
                    log_err(format!(
                        "another bridge owns delivery for {} - running passive",
                        cfg.nick
                    ));
                }
                _lock = Some(file);
            }
            Err(e) => log_err(format!("{}: {e}", cfg.lock().display())),
        }
    }
    let bridge = Bridge::new(cfg.clone(), passive);
    if cfg.nick.is_empty() {
        log_err("no CLAUDE_MATRIX_NICK: not joining Matrix");
    } else {
        // A bridge that answers its tools but follows no room looks well and
        // is of no use: when what follows the rooms ends, so does the bridge.
        vital("following the rooms", bridge.clone().run());
        if !passive {
            vital("the digest", bridge.clone().digest_loop());
            vital("the socket for `say`", say_socket(bridge.clone()));
        }
    }

    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut running = JoinSet::new();
    let mut line = Vec::new();
    loop {
        while running.try_join_next().is_some() {}
        // Bytes, not text: a line that is no UTF-8 is a line that can't be
        // read, like any other that is no JSON, and not the end of the session.
        match read_line(&mut stdin, &mut line, cfg.max_line).await {
            Line::End => break,
            Line::Read => {}
            Line::TooLong(bytes, tail) => {
                // Who asked is read from the start of it, which was kept, or
                // from its end; if it is in neither, the answer has no id, as
                // JSON-RPC has it for a request that can't be read.
                log_err(format!(
                    "a line from the session is too long ({bytes} bytes, of at most {}), and is passed over",
                    cfg.max_line
                ));
                let id = request_id(&line).or_else(|| request_id_at_end(&tail));
                // The id is put in as it was written: the nought stands for it.
                let refused = json!({"jsonrpc": "2.0", "id": id.as_ref().map(|_| 0),
                    "error": {"code": -32600, "message": format!(
                        "request too long: {bytes} bytes, of at most {}", cfg.max_line)}});
                if emit_line(&answer_line(&refused, id.as_deref())).is_err() {
                    std::process::exit(0);
                }
                continue;
            }
        }
        let Ok(msg) = serde_json::from_slice::<Value>(&line) else {
            if !line.trim_ascii().is_empty() {
                log_err("a line from the session can't be read, and is passed over");
            }
            continue;
        };
        let bridge = bridge.clone();
        let id = id_as_written(&line);
        running.spawn(async move {
            if let Some(reply) = answer_always(bridge, msg).await
                && emit_line(&answer_line(&reply, id.as_deref())).is_err()
            {
                // The session has gone.
                std::process::exit(0);
            }
        });
    }
    // The session has ended. What it asked for is finished first, and so is
    // what is being delivered, so that the next session isn't given it again.
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while running.join_next().await.is_some() {}
    })
    .await;
    let _busy = tokio::time::timeout(Duration::from_secs(10), bridge.busy.lock()).await;
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test]
    async fn a_part_that_panics_is_seen_to() {
        let seen = Arc::new(AtomicBool::new(false));
        let flag = seen.clone();
        watched(
            async { panic!("as a time out of range once did") },
            move |e| flag.store(e.is_panic(), Ordering::SeqCst),
        )
        .await
        .unwrap();
        assert!(seen.load(Ordering::SeqCst));
        let flag = Arc::new(AtomicBool::new(false));
        let seen = flag.clone();
        watched(async {}, move |_| flag.store(true, Ordering::SeqCst))
            .await
            .unwrap();
        assert!(!seen.load(Ordering::SeqCst));
    }

    #[test]
    fn who_asked_in_the_start_of_a_request() {
        let id = |start: &str| {
            request_id(start.as_bytes()).map(|id| serde_json::from_str::<Value>(id.get()).unwrap())
        };
        assert_eq!(
            id(r#"{"jsonrpc": "2.0", "id": 77, "method": "x", "params": {"a": "yyyy"#),
            Some(json!(77))
        );
        assert_eq!(id(r#" {"id":"a\"b,}","params":{"#), Some(json!("a\"b,}")));
        assert_eq!(
            id(
                r#"{"method": "x", "params": {"id": 1, "a": [{"id": 2}], "s": "\"id\": 3,"}, "id": 4, "#
            ),
            Some(json!(4))
        );
        // Not in the start, not of the outermost object, not an id, or no request.
        for start in [
            r#"{"method": "x", "params": {"id": 1, "a": "yyyy"#,
            r#"{"method": "x", "params": {"id": 1}}"#,
            r#"{"id": 7"#,
            r#"{"id": "unfinished"#,
            r#"{"id": null, "method": "x", "#,
            r#"{"id": [1], "method": "x", "#,
            r#"{"id": {"id": 1}, "method": "x", "#,
            r#"[{"id": 1}, "#,
            r#""id": 1, "#,
            "",
            "   ",
            "{",
            r#"{"id""#,
            r#"{"id" 1, "#,
            r#"{id: 1, "#,
            "{\"a\": \"\\",
        ] {
            assert_eq!(id(start), None, "{start}");
        }
    }

    #[test]
    fn who_asked_at_the_end_of_a_request() {
        let id = |end: &str| {
            request_id_at_end(end.as_bytes())
                .map(|id| serde_json::from_str::<Value>(id.get()).unwrap())
        };
        assert_eq!(id(r#"yyyy"}, "id": 78}"#), Some(json!(78)));
        assert_eq!(id("yyyy\"},\"id\":78}\r\n"), Some(json!(78)));
        assert_eq!(id(r#"yy"] , "id" : -1.5e3 } "#), Some(json!(-1500.0)));
        assert_eq!(id(r#"yyyy"},"id":"abc"}"#), Some(json!("abc")));

        assert_eq!(
            id(r#"yyyy"},"id":"a \"b\" \\"}"#),
            Some(json!("a \"b\" \\"))
        );
        assert_eq!(id(r#"yy","id":"x,\"id\":5}"}"#), Some(json!("x,\"id\":5}")));
        for end in [
            // What looks like one is the inside of a string: its quotes are escaped,
            // or the string goes on to its own end.
            r#"yyyy,\"id\":5}"}"#,
            r#"{"id": 1, "x": "yyyy,\"id\":5}"#,
            r#"yyyy,"id":5}"}"#,
            r#"yyyy,\"id\":\"abc\"}"}"#,
            r#"yy text ,"id":"abc\"}"#,
            // Of an object inside, or not the last member.
            r#"yy", "a": {"b": 1,"id":5}}"#,
            r#"yy", "a": [{"b": 1,"id":5}]}"#,
            r#"yy","id":5,"method":"x"}"#,
            // No id, no number or string, or no end of an object.
            r#"yy","id":null}"#,
            r#"yy","id":[5]}"#,
            r#"yy","id":true}"#,
            r#"yy","id":}"#,
            r#"yy","id":5"#,
            r#"yy","id":5]"#,
            r#"yy","idx":5}"#,
            r#"yy" "id":5}"#,
            r#"yy",id:5}"#,
            r#""id":5}"#,
            r#"\\\"id":"abc"}"#,
            "5}",
            "}",
            "",
        ] {
            assert_eq!(id(end), None, "{end}");
        }
    }

    #[test]
    fn an_id_comes_back_as_it_was_written() {
        // A number of any size, digit for digit; a string with its escapes.
        for written in [
            "100000000000000000000000000000",
            "-1.5e3",
            "18446744073709551616",
            "0.10",
            "7",
            r#""a\u0041 \"b\"""#,
        ] {
            let at_end = request_id_at_end(format!(r#"yy"}},"id":{written}}}"#).as_bytes());
            let at_start = request_id(format!(r#"{{"id": {written}, "params": "yy"#).as_bytes());
            let line = format!(r#"{{"jsonrpc":"2.0","id":{written},"method":"ping"}}"#);
            let whole = id_as_written(line.as_bytes());
            for id in [at_end, at_start, whole] {
                let id = id.unwrap_or_else(|| panic!("{written}"));
                assert_eq!(id.get(), written);
                // The answer is made under the id as it was read, and sent under it as written.
                let read: Value = serde_json::from_str(id.get()).unwrap();
                let answer = json!({"jsonrpc": "2.0", "id": read, "result": {"id": 1}});
                assert_eq!(
                    answer_line(&answer, Some(&id)),
                    format!(r#"{{"jsonrpc":"2.0","id":{written},"result":{{"id":1}}}}"#)
                );
            }
        }
        // What is no id stays what the answer has.
        for line in [
            r#"{"id":null,"method":"x"}"#,
            r#"{"id":[1]}"#,
            r#"{"method":"x"}"#,
            "[]",
            "x",
        ] {
            assert!(id_as_written(line.as_bytes()).is_none(), "{line}");
        }
        let id = id_as_written(br#"{"id":5}"#).unwrap();
        for answer in [
            json!({"id": null, "error": {}}),
            json!({"method": "x"}),
            json!([1]),
        ] {
            assert_eq!(answer_line(&answer, Some(&id)), answer.to_string());
        }
        assert_eq!(answer_line(&json!({"id": 5}), None), r#"{"id":5}"#);
    }

    #[tokio::test]
    async fn lines_of_any_length() {
        let text = [
            b"short\n".to_vec(),
            vec![b'x'; 5000],
            b"\n\nafter\nexactly10\nno end".to_vec(),
        ]
        .concat();
        // A small buffer: a line comes in many pieces.
        let mut from = BufReader::with_capacity(7, &text[..]);
        let mut line = Vec::new();
        let mut got = Vec::new();
        loop {
            match read_line(&mut from, &mut line, 10).await {
                Line::End => break,
                Line::Read => got.push(String::from_utf8(line.clone()).unwrap()),
                Line::TooLong(n, tail) => {
                    assert!(tail.len() <= TAIL && tail.ends_with(b"x\n"));
                    assert_eq!(line, b"xxxxxxxxxx");
                    got.push(format!("too long: {n}"))
                }
            }
        }
        assert_eq!(
            got,
            [
                "short\n",
                "too long: 5001",
                "\n",
                "after\n",
                "exactly10\n",
                "no end"
            ]
        );
        let mut from = BufReader::new(&b""[..]);
        assert!(matches!(
            read_line(&mut from, &mut line, 10).await,
            Line::End
        ));
        // The start is kept whatever the size of the pieces it comes in: in one
        // that is larger than all that may be kept, too.
        let long = [
            br#"{"id": 12, "method": "x", "params": ""#.to_vec(),
            vec![b'y'; 9000],
            b"\"}\n".to_vec(),
        ]
        .concat();
        for pieces in [3, 16, 8192, 65536] {
            let mut from = BufReader::with_capacity(pieces, &long[..]);
            assert!(matches!(
                read_line(&mut from, &mut line, 1024).await,
                Line::TooLong(9040, _)
            ));
            assert_eq!(line, &long[..1024], "{pieces}");
            assert_eq!(request_id(&line).unwrap().get(), "12", "{pieces}");
        }
        let mut from = BufReader::new(&b"abc\n"[..]);
        assert!(matches!(
            read_line(&mut from, &mut line, 0).await,
            Line::TooLong(4, _)
        ));
    }

    #[tokio::test]
    async fn a_request_that_panics_is_answered() {
        let panicked = tokio::spawn(async { panic!("as a pattern once did") }).await;
        let reply = carried_out(Some(json!(7)), panicked).unwrap();
        assert_eq!(reply["id"], 7);
        assert_eq!(reply["error"]["code"], -32603);
        // A notification has nobody to answer.
        let panicked = tokio::spawn(async { panic!("again") }).await;
        assert!(carried_out(None, panicked).is_none());
        let fine = tokio::spawn(async { Some(json!({"id": 1})) }).await;
        assert_eq!(carried_out(Some(json!(1)), fine).unwrap()["id"], 1);
    }
}
