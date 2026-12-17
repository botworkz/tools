//! What a sync gives, and the events in it that the bridge reads.
//!
//! A sync is read in two steps. First its frame (rooms, lists of events),
//! of which a part that isn't what it should be counts as empty. Each event in
//! it is then read by itself, so that one which isn't made as it should be, or
//! which the reader of JSON refuses, costs nothing but itself.

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::error::log_err;

/// A piece of JSON as it was written, not read yet.
pub type Raw = Box<RawValue>;

#[derive(Default)]
pub struct Sync {
    pub next_batch: String,
    pub account_data: Events,
    pub rooms: Rooms,
}

#[derive(Default)]
pub struct Events {
    pub events: Vec<Raw>,
    /// The server left older events out of these.
    pub limited: bool,
}

#[derive(Default)]
pub struct Rooms {
    pub invite: IndexMap<String, Invited>,
    pub join: IndexMap<String, Joined>,
    pub leave: Vec<String>,
}

#[derive(Default)]
pub struct Invited {
    pub invite_state: Events,
}

#[derive(Default)]
pub struct Joined {
    pub state: Events,
    pub timeline: Events,
}

/// The members of an object, each as it was written. Anything else is an
/// object with none; `what` is said of one that is there and can't be read.
fn object(raw: Option<&Raw>, what: &str) -> IndexMap<String, Raw> {
    let Some(raw) = raw.filter(|r| r.get() != "null") else {
        return IndexMap::new();
    };
    serde_json::from_str(raw.get()).unwrap_or_else(|e| {
        log_err(format!(
            "a sync's {what} can't be read, and is passed over: {e}"
        ));
        IndexMap::new()
    })
}

/// The `events` of an object, each as it was written, and whether it says
/// that it is `limited`.
fn events(raw: Option<&Raw>, what: &str) -> Events {
    let members = object(raw, what);
    let events = match members.get("events").filter(|r| r.get() != "null") {
        Some(list) => serde_json::from_str(list.get()).unwrap_or_else(|e| {
            log_err(format!(
                "the events of a sync's {what} can't be read, and are passed over: {e}"
            ));
            Vec::new()
        }),
        None => Vec::new(),
    };
    let limited = members.get("limited").is_some_and(|l| l.get() == "true");
    Events { events, limited }
}

impl Sync {
    /// Reads the frame of a sync's answer. Only what it can't do without is
    /// an error: that it is JSON, an object, and says where it got to. The
    /// reader goes over each event without looking into it, so what is in one
    /// (however deep, whatever numbers and letters) is no matter here.
    pub fn read(body: &[u8]) -> Result<Sync, String> {
        let text = String::from_utf8_lossy(body);
        let top: IndexMap<String, Raw> = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let next_batch = top
            .get("next_batch")
            .and_then(|raw| serde_json::from_str::<String>(raw.get()).ok())
            .ok_or("it doesn't say where it got to")?;
        let rooms = object(top.get("rooms"), "rooms");
        let invite = object(rooms.get("invite"), "invitations")
            .iter()
            .map(|(room_id, room)| {
                let invite_state = events(
                    object(Some(room), "invitation").get("invite_state"),
                    "invitation",
                );
                (room_id.clone(), Invited { invite_state })
            })
            .collect();
        let join = object(rooms.get("join"), "rooms")
            .iter()
            .map(|(room_id, room)| {
                let room = object(Some(room), "room");
                let joined = Joined {
                    state: events(room.get("state"), "room"),
                    timeline: events(room.get("timeline"), "room"),
                };
                (room_id.clone(), joined)
            })
            .collect();
        Ok(Sync {
            next_batch,
            account_data: events(top.get("account_data"), "account data"),
            rooms: Rooms {
                invite,
                join,
                leave: object(rooms.get("leave"), "rooms left")
                    .into_keys()
                    .collect(),
            },
        })
    }
}

/// A field which is left out when it isn't of the type it should have.
fn lenient<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    Ok(serde_json::from_value(Value::deserialize(d)?).ok())
}

/// The outside of an event. Its content is read for what its type says it is.
#[derive(Deserialize, Debug, Clone)]
pub struct Event {
    #[serde(rename = "type", default, deserialize_with = "lenient")]
    pub kind: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub event_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub sender: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub state_key: Option<String>,
    /// Milliseconds since 1970.
    #[serde(default, deserialize_with = "lenient")]
    pub origin_server_ts: Option<f64>,
    #[serde(default)]
    pub content: Value,
}

impl Event {
    /// Reads one event. That it can't be read is an error of this event alone.
    pub fn read(raw: &RawValue) -> Result<Event, String> {
        if !raw.get().trim_start().starts_with('{') {
            return Err("an event that is not an object".into());
        }
        serde_json::from_str(raw.get()).map_err(|e| e.to_string())
    }

    pub fn is(&self, kind: &str) -> bool {
        self.kind.as_deref() == Some(kind)
    }

    pub fn id(&self) -> &str {
        self.event_id.as_deref().unwrap_or("an event with no id")
    }

    /// What it says about a room, if it is a state event the bridge reads.
    pub fn state(&self) -> Option<State> {
        let text = |key: &str| {
            self.content
                .get(key)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .map(String::from)
        };
        match self.kind.as_deref()? {
            "m.room.canonical_alias" => text("alias").map(State::Alias),
            "m.room.name" => text("name").map(State::Name),
            "m.room.member" => Some(State::Member(Member {
                user: self.state_key.clone()?,
                direct: self.content.get("is_direct").is_some_and(truthy),
            })),
            _ => None,
        }
    }
}

pub enum State {
    Alias(String),
    Name(String),
    Member(Member),
}

pub struct Member {
    /// Whose membership it is.
    pub user: String,
    pub direct: bool,
}

pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// The content of an `m.room.message`: of an edit, what it was changed to.
#[derive(Debug)]
pub struct Message {
    pub msgtype: Option<String>,
    /// Empty if there is none, or it isn't text.
    pub body: String,
    pub filename: Option<String>,
    /// Whatever is there, if anything is: it need not be an address.
    pub url: Option<Value>,
    mentions: Option<Value>,
}

pub struct Mentions {
    pub user_ids: Vec<String>,
    pub room: bool,
}

impl Message {
    pub fn read(content: &Value) -> Result<Message, String> {
        let outer = content.as_object().ok_or("its content is not an object")?;
        let inner: &Map<String, Value> = match outer.get("m.new_content") {
            Some(new) => new
                .as_object()
                .ok_or("its m.new_content is not an object")?,
            None => outer,
        };
        let text = |key: &str| inner.get(key).and_then(Value::as_str).map(String::from);
        Ok(Message {
            msgtype: text("msgtype"),
            body: text("body").unwrap_or_default(),
            filename: text("filename"),
            url: inner.get("url").cloned(),
            // Who an edit mentions is said outside what it was changed to.
            mentions: outer.get("m.mentions").cloned(),
        })
    }

    /// "image" or "file", for a message that carries one.
    pub fn media(&self) -> Option<&str> {
        match self.msgtype.as_deref() {
            Some("m.image") if self.url.is_some() => Some("image"),
            Some("m.file") if self.url.is_some() => Some("file"),
            _ => None,
        }
    }

    /// Whom it says it mentions. If it says so wrongly (`m.mentions` is no
    /// object, or its `user_ids` no list) it says nothing, and the message is
    /// read for its text alone.
    pub fn mentions(&self) -> Mentions {
        let none = Mentions {
            user_ids: Vec::new(),
            room: false,
        };
        let Some(Value::Object(mentions)) = &self.mentions else {
            return none;
        };
        let user_ids = match mentions.get("user_ids") {
            None => Vec::new(),
            Some(Value::Array(ids)) => ids
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect(),
            Some(_) => return none,
        };
        Mentions {
            user_ids,
            room: mentions.get("room").is_some_and(truthy),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn raw(value: Value) -> Raw {
        serde_json::value::to_raw_value(&value).unwrap()
    }

    #[test]
    fn a_message_that_is_not_made_as_it_should_be() {
        assert!(Message::read(&json!(5)).is_err());
        assert!(Message::read(&json!({"body": "x", "m.new_content": 5})).is_err());
        let m = Message::read(&json!({"body": ["x"], "msgtype": "m.image", "url": 5,
                                      "filename": ["x"], "m.mentions": 5}))
        .unwrap();
        assert_eq!(m.body, "");
        assert_eq!(m.filename, None);
        assert_eq!(m.media(), Some("image"));
    }

    #[test]
    fn mentions_that_are_said_wrongly_are_none() {
        let of = |mentions: Value| {
            let m = Message::read(&json!({"body": "x", "m.mentions": mentions}))
                .unwrap()
                .mentions();
            (m.user_ids, m.room)
        };
        let none = (Vec::<String>::new(), false);
        for wrong in [
            json!(null),
            json!(5),
            json!("@a:b"),
            json!(["@a:b"]),
            json!({"user_ids": "@a:b"}),
            json!({"user_ids": 5, "room": true}),
            json!({"user_ids": {"@a:b": 1}}),
            json!({"user_ids": null, "room": true}),
        ] {
            assert_eq!(of(wrong.clone()), none, "{wrong}");
        }
        assert_eq!(of(json!({})), none);
        assert_eq!(of(json!({"room": 1})), (vec![], true));
        assert_eq!(
            of(json!({"user_ids": ["@a:b", 5, null, ["@c:d"]]})),
            (vec!["@a:b".to_string()], false)
        );
        let absent = Message::read(&json!({"body": "x"})).unwrap().mentions();
        assert!(absent.user_ids.is_empty() && !absent.room);
    }

    #[test]
    fn an_edit() {
        let m = Message::read(&json!({
            "body": "* new", "m.mentions": {"user_ids": ["@a:b"], "room": true},
            "m.new_content": {"body": "new", "msgtype": "m.text", "m.mentions": 5}}))
        .unwrap();
        assert_eq!(m.body, "new");
        let mentions = m.mentions();
        assert_eq!(mentions.user_ids, ["@a:b"]);
        assert!(mentions.room);
    }

    #[test]
    fn an_event_with_fields_of_the_wrong_type() {
        let e = Event::read(&raw(json!({"type": "m.room.message", "sender": 5,
                                        "origin_server_ts": "then"})))
        .unwrap();
        assert!(e.is("m.room.message"));
        assert_eq!(e.sender, None);
        assert_eq!(e.origin_server_ts, None);
        for no_event in ["[1]", "5", "null", "\"text\"", "true"] {
            assert!(
                Event::read(&RawValue::from_string(no_event.into()).unwrap()).is_err(),
                "{no_event}"
            );
        }
    }

    fn deep(depth: usize) -> String {
        format!(
            r#"{{"type": "m.room.message", "content": {{"body": "deep", "deep": {}{}}}}}"#,
            "[".repeat(depth),
            "]".repeat(depth)
        )
    }

    /// One room's timeline with these events, as the texts they are.
    fn sync_of(events: &[&str]) -> Sync {
        let body = format!(
            r#"{{"rooms": {{"join": {{"!a": {{"timeline": {{"limited": true, "events": [{}]}}}}}}}}, "next_batch": "7"}}"#,
            events.join(",")
        );
        Sync::read(body.as_bytes()).unwrap()
    }

    #[test]
    fn an_event_the_reader_refuses_costs_only_itself() {
        let good = r#"{"type": "m.room.message", "content": {"body": "good"}}"#;
        let surrogate =
            r#"{"type": "m.room.message", "sender": "@a:b", "content": {"body": "half: \ud800"}}"#;
        let number = r#"{"type": "m.room.message", "content": {"body": "x", "n": 1e400}}"#;
        let (deep_120, deep_200) = (deep(120), deep(200));
        let sync = sync_of(&[surrogate, number, &deep_200, "5", &deep_120, good]);
        assert_eq!(sync.next_batch, "7");
        let timeline = &sync.rooms.join["!a"].timeline;
        assert!(timeline.limited);
        let read: Vec<Option<String>> = timeline
            .events
            .iter()
            .map(|e| {
                Event::read(e)
                    .ok()
                    .map(|e| e.content["body"].as_str().unwrap().to_string())
            })
            .collect();
        let (deep, good) = (Some("deep".to_string()), Some("good".to_string()));
        assert_eq!(read, [None, None, None, None, deep, good]);
    }

    #[test]
    fn a_frame_with_parts_that_are_not_what_they_should_be() {
        let read = |body: &str| Sync::read(body.as_bytes());
        for body in [
            r#"{"next_batch": "7"}"#,
            r#"{"next_batch": "7", "rooms": null, "account_data": null}"#,
            r#"{"next_batch": "7", "rooms": 5, "account_data": [1]}"#,
            r#"{"next_batch": "7", "rooms": {"join": null, "invite": [], "leave": "x"}}"#,
            r#"{"next_batch": "7", "rooms": {"join": {"\ud800": {}}}}"#,
            r#"{"next_batch": "7", "account_data": {"events": {"a": 1}}}"#,
        ] {
            let sync = read(body).unwrap_or_else(|e| panic!("{body}: {e}"));
            assert_eq!(sync.next_batch, "7");
            assert!(
                sync.rooms.join.is_empty()
                    && sync.rooms.invite.is_empty()
                    && sync.rooms.leave.is_empty()
            );
            assert!(sync.account_data.events.is_empty());
        }
        // A room that is not what it should be is a room in which nothing happened.
        let sync = read(
            r#"{"next_batch": "7", "rooms": {"leave": {"!gone": {}}, "invite": {"!i": {"invite_state": null}, "!j": 5},
                "join": {"!a": {"timeline": null, "state": 5}, "!b": 7, "!c": {"timeline": {"events": 5, "limited": 1}},
                         "!d": {"timeline": {"events": [{"type": "x"}, 5]}, "state": {"events": [null]}}}}}"#,
        )
        .unwrap();
        let counts: Vec<(&str, usize, usize, bool)> = sync
            .rooms
            .join
            .iter()
            .map(|(id, r)| {
                (
                    id.as_str(),
                    r.state.events.len(),
                    r.timeline.events.len(),
                    r.timeline.limited,
                )
            })
            .collect();
        assert_eq!(
            counts,
            [
                ("!a", 0, 0, false),
                ("!b", 0, 0, false),
                ("!c", 0, 0, false),
                ("!d", 1, 2, false)
            ]
        );
        assert_eq!(sync.rooms.leave, ["!gone"]);
        assert_eq!(sync.rooms.invite.len(), 2);
        assert!(
            sync.rooms
                .invite
                .values()
                .all(|i| i.invite_state.events.is_empty())
        );
    }

    #[test]
    fn a_sync_that_is_of_no_use() {
        for body in [
            &b""[..],
            b"{",
            b"[]",
            b"5",
            b"{\"rooms\": {}}",
            b"{\"next_batch\": 5}",
            b"{\"next_batch\": null}",
            b"{\"next_batch\": \"7\", \"rooms\": {\"join\"",
        ] {
            assert!(
                Sync::read(body).is_err(),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
        // Bytes that are no text don't make it so.
        assert_eq!(
            Sync::read(b"{\"next_batch\": \"7\", \"x\": \"\xff\"}")
                .unwrap()
                .next_batch,
            "7"
        );
    }
}
