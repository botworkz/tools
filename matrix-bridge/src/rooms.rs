//! What each joined room is called and whether it's a direct chat.

use indexmap::IndexMap;
use serde_json::Value;

use crate::config::short;
use crate::events::{Event, Raw, State};

#[derive(Default)]
pub struct Rooms {
    /// room id -> "#room", "@name" or "#" and the room's name
    label: IndexMap<String, String>,
    /// room id -> the peer's user id
    pub direct: IndexMap<String, String>,
}

impl Rooms {
    /// Reads a room's state events, for `me`. One that isn't made as it
    /// should be says nothing.
    pub fn learn<'a>(&mut self, me: &str, room_id: &str, events: impl Iterator<Item = &'a Raw>) {
        for event in events.filter_map(|e| Event::read(e).ok()) {
            match event.state() {
                Some(State::Alias(alias)) => {
                    self.label
                        .insert(room_id.to_string(), short(&alias).to_string());
                }
                Some(State::Name(name)) if !self.label.contains_key(room_id) => {
                    self.label.insert(room_id.to_string(), format!("#{name}"));
                }
                Some(State::Member(member)) if member.direct && member.user == me => {
                    if let Some(sender) = event.sender.filter(|s| s != me) {
                        self.direct.insert(room_id.to_string(), sender);
                    }
                }
                _ => {}
            }
        }
        if let Some(peer) = self.direct.get(room_id) {
            self.label
                .insert(room_id.to_string(), short(peer).to_string());
        }
    }

    /// Reads the account's `m.direct`: its direct chats by peer.
    pub fn learn_account_data(&mut self, events: &[Raw]) {
        for event in events.iter().filter_map(|e| Event::read(e).ok()) {
            if !event.is("m.direct") {
                continue;
            }
            for (peer, ids) in event.content.as_object().into_iter().flatten() {
                for room_id in ids
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    self.set_direct(room_id, peer);
                }
            }
        }
    }

    pub fn set_direct(&mut self, room_id: &str, peer: &str) {
        self.direct.insert(room_id.to_string(), peer.to_string());
        self.label
            .insert(room_id.to_string(), short(peer).to_string());
    }

    pub fn name(&self, room_id: &str) -> String {
        self.label
            .get(room_id)
            .cloned()
            .unwrap_or_else(|| room_id.to_string())
    }

    /// The room that is called this, whatever the case of its letters.
    pub fn by_label(&self, chat_id: &str) -> Option<&str> {
        let wanted = chat_id.to_lowercase();
        self.label
            .iter()
            .find(|(_, label)| label.to_lowercase() == wanted)
            .map(|(room_id, _)| room_id.as_str())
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
    fn names() {
        let mut rooms = Rooms::default();
        let events = [
            raw(json!({"type": "m.room.name", "content": {"name": "a room"}})),
            raw(json!(5)),
            raw(json!({"type": "m.room.canonical_alias", "content": {"alias": 5}})),
            raw(json!({"type": "m.room.canonical_alias", "content": {"alias": "#Room:server"}})),
            raw(json!({"type": "m.room.name", "content": {"name": "another name"}})),
        ];
        rooms.learn("@me:server", "!a", events.iter());
        assert_eq!(rooms.name("!a"), "#Room");
        assert_eq!(rooms.by_label("#room"), Some("!a"));
        assert_eq!(rooms.name("!b"), "!b");
    }

    #[test]
    fn direct_chats() {
        let mut rooms = Rooms::default();
        let invite = [raw(
            json!({"type": "m.room.member", "state_key": "@me:server", "sender": "@peer:server",
                             "content": {"membership": "invite", "is_direct": true}}),
        )];
        rooms.learn("@me:server", "!a", invite.iter());
        assert_eq!(rooms.name("!a"), "@peer");
        rooms.learn_account_data(&[raw(
            json!({"type": "m.direct", "content": {"@other:server": ["!b", 5]}}),
        )]);
        assert_eq!(
            rooms.direct.get("!b").map(String::as_str),
            Some("@other:server")
        );
    }
}
