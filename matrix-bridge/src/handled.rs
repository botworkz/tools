//! Which messages the bridge has dealt with, room by room, so that one a
//! sync passed over can be told from one it gave.
//!
//! A homeserver has been seen to answer a sync with a `next_batch` that is
//! past a message, and without the message. Whoever only syncs never gets it.
//! So the bridge also reads each room's own history now and then, and compares.
//!
//! For each room it keeps the event up to which the room is `checked` (all
//! before it has been dealt with) and the ids it dealt with of late. A message
//! found in the history after `checked` that was not dealt with may only be
//! on its way: it is kept `waiting`, and counts as passed over once a sync
//! that was asked for after it was found has been taken in without it.

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::{Map, Value, json};

use crate::events::Event;

/// How many ids of messages dealt with are kept for a room. A look at a
/// room's history reads no more than this (see `bridge::recovery::PAGES`):
/// one that read more could find a message whose id was let go, and take it
/// for one a sync passed over.
pub(crate) const RECENT: usize = 200;

#[derive(Default)]
struct Room {
    /// All of the room up to this event has been dealt with.
    checked: Option<String>,
    recent: VecDeque<String>,
    known: HashSet<String>,
    waiting: Vec<Waiting>,
}

struct Waiting {
    event: Event,
    /// How many syncs had been taken in when it was found.
    found_at: u64,
}

/// What a room's history says came after the event it is checked up to.
pub struct Found {
    /// The events after `checked`, oldest first: each with whether it is a
    /// message that should have been given.
    pub events: Vec<(Event, bool)>,
    /// Whether the history was read back as far as `checked`. If not, what
    /// lies between can't be known, and the room is taken as it is now.
    pub reached: bool,
}

#[derive(Default)]
pub struct Handled {
    rooms: HashMap<String, Room>,
    /// Syncs from a place that have come.
    syncs: u64,
    /// Whether something is to be written that has not been.
    pub changed: bool,
}

impl Room {
    fn mark(&mut self, id: &str) -> bool {
        self.waiting
            .retain(|w| w.event.event_id.as_deref() != Some(id));
        if !self.known.insert(id.to_string()) {
            return false;
        }
        self.recent.push_back(id.to_string());
        if self.recent.len() > RECENT
            && let Some(old) = self.recent.pop_front()
        {
            self.known.remove(&old);
        }
        true
    }
}

impl Handled {
    /// A message has been dealt with: pushed, kept for the digest, or passed
    /// over for a reason.
    pub fn mark(&mut self, room_id: &str, id: &str) {
        self.changed |= self.rooms.entry(room_id.to_string()).or_default().mark(id);
    }

    pub fn is_handled(&self, room_id: &str, id: &str) -> bool {
        self.rooms
            .get(room_id)
            .is_some_and(|r| r.known.contains(id))
    }

    /// The room is taken as dealt with up to this event, whatever its history
    /// has before it: after a timeline that was `limited`, or in a room the
    /// account has just come into, the older messages are left out knowingly.
    pub fn taken_up_to(&mut self, room_id: &str, id: &str) {
        let room = self.rooms.entry(room_id.to_string()).or_default();
        room.checked = Some(id.to_string());
        room.waiting.clear();
        self.changed = true;
    }

    /// A sync left the older messages of a room out knowingly: what was found
    /// in its history and waits is not what a sync passed over.
    pub fn left_out(&mut self, room_id: &str) {
        if let Some(room) = self.rooms.get_mut(room_id)
            && !room.waiting.is_empty()
        {
            room.waiting.clear();
            self.changed = true;
        }
    }

    /// A sync gave this event of a room that was never looked at: the room
    /// is known from there on.
    pub fn known_from(&mut self, room_id: &str, id: &str) {
        let room = self.rooms.entry(room_id.to_string()).or_default();
        if room.checked.is_none() {
            room.checked = Some(id.to_string());
            self.changed = true;
        }
    }

    pub fn checked(&self, room_id: &str) -> Option<&str> {
        self.rooms.get(room_id)?.checked.as_deref()
    }

    /// Whether a message waits to be told from one that is on its way: the
    /// next sync then says which it is, and should not be waited for long.
    pub fn any_waiting(&self) -> bool {
        self.rooms.values().any(|r| !r.waiting.is_empty())
    }

    /// Takes in what a room's history says. `checked` moves on over what has
    /// been dealt with, and messages that have not been are kept waiting.
    pub fn found(&mut self, room_id: &str, found: Found) {
        let syncs = self.syncs;
        let room = self.rooms.entry(room_id.to_string()).or_default();
        let before = room.checked.clone();
        if room.checked.is_none() || !found.reached {
            // Nothing to compare with: the room as it is now is the start.
            if let Some(last) = found.events.last().and_then(|(e, _)| e.event_id.clone()) {
                room.checked = Some(last);
            }
            room.waiting.clear();
        } else {
            let mut all_before = true;
            for (event, due) in found.events {
                let Some(id) = event.event_id.clone() else {
                    continue;
                };
                if !due || room.known.contains(&id) {
                    if all_before {
                        room.checked = Some(id);
                    }
                    continue;
                }
                all_before = false;
                if !room
                    .waiting
                    .iter()
                    .any(|w| w.event.event_id.as_deref() == Some(&id))
                {
                    room.waiting.push(Waiting {
                        event,
                        found_at: syncs,
                    });
                }
            }
        }
        self.changed |= room.checked != before;
    }

    /// A sync from a place has come, with these messages in it. Gives the
    /// messages it passed over: found in a room's history before it was asked
    /// for, and not in it. Oldest first, by room. They wait no longer: whoever
    /// takes them deals with them, before what the sync has, which is newer.
    pub fn passed_over(&mut self, given: &HashSet<String>) -> Vec<(String, Vec<Event>)> {
        let syncs = self.syncs;
        self.syncs += 1;
        let mut rooms = Vec::new();
        for (room_id, room) in &mut self.rooms {
            room.waiting.retain(|w| {
                !w.event
                    .event_id
                    .as_ref()
                    .is_some_and(|id| given.contains(id))
            });
            let (over, still): (Vec<Waiting>, Vec<Waiting>) = std::mem::take(&mut room.waiting)
                .into_iter()
                .partition(|w| w.found_at <= syncs);
            room.waiting = still;
            if !over.is_empty() {
                rooms.push((room_id.clone(), over.into_iter().map(|w| w.event).collect()));
            }
        }
        rooms.sort_by(|a, b| a.0.cmp(&b.0));
        rooms
    }

    /// What is kept beside the place, for the next bridge of this account.
    /// `since` is the place it belongs to: if the place is another by then,
    /// some other bridge has followed the rooms meanwhile, and this is old.
    pub fn save(&self, me: &str, since: &str) -> Value {
        let rooms: Map<String, Value> = self
            .rooms
            .iter()
            .filter(|(_, room)| room.checked.is_some())
            .map(|(id, room)| {
                (
                    id.clone(),
                    json!({"checked": room.checked, "recent": room.recent}),
                )
            })
            .collect();
        json!({"user_id": me, "since": since, "rooms": rooms})
    }

    /// What a bridge before this one kept, if it is of this account and of
    /// this place and made as it should be. Anything else is nothing.
    pub fn load(saved: &Value, me: &str, since: &str) -> Option<Handled> {
        if saved.get("user_id")?.as_str()? != me || saved.get("since")?.as_str()? != since {
            return None;
        }
        let mut handled = Handled::default();
        for (room_id, kept) in saved.get("rooms")?.as_object()? {
            let mut room = Room {
                checked: Some(kept.get("checked")?.as_str()?.to_string()),
                ..Room::default()
            };
            for id in kept
                .get("recent")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(id) = id.as_str() {
                    room.mark(id);
                }
            }
            handled.rooms.insert(room_id.clone(), room);
        }
        Some(handled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: &str) -> Event {
        let raw =
            serde_json::value::to_raw_value(&json!({"type": "m.room.message", "event_id": id}))
                .unwrap();
        Event::read(&raw).unwrap()
    }

    fn found(ids: &[&str]) -> Found {
        Found {
            events: ids
                .iter()
                .map(|id| (event(id.trim_start_matches('-')), !id.starts_with('-')))
                .collect(),
            reached: true,
        }
    }

    /// What a sync with these messages in it passed over.
    fn sync(handled: &mut Handled, given: &[&str]) -> Vec<String> {
        for id in given {
            handled.mark("!a", id);
        }
        handled
            .passed_over(&given.iter().map(|id| id.to_string()).collect())
            .into_iter()
            .flat_map(|(room, events)| {
                events
                    .into_iter()
                    .map(move |e| format!("{room} {}", e.event_id.unwrap()))
            })
            .collect()
    }

    #[test]
    fn a_message_that_a_sync_passed_over() {
        let mut h = Handled::default();
        // The first look at a room: it is as it is.
        h.found("!a", found(&["$1", "$2"]));
        assert_eq!(h.checked("!a"), Some("$2"));
        assert!(!h.any_waiting());
        // $3 and $5 are given by a sync, $4 is not.
        assert!(sync(&mut h, &["$3", "$5"]).is_empty());
        h.found("!a", found(&["$3", "$4", "$5"]));
        assert_eq!(h.checked("!a"), Some("$3"));
        assert!(h.any_waiting());
        // Found again before a sync has come: it waits once.
        h.found("!a", found(&["$4", "$5"]));
        // The sync asked for after it was found has another, and not this one.
        assert_eq!(sync(&mut h, &["$6"]), ["!a $4"]);
        // Once: it waits no longer, and when it is dealt with the room is checked past it.
        assert!(!h.any_waiting() && sync(&mut h, &[]).is_empty());
        h.mark("!a", "$4");
        h.found("!a", found(&["$4", "$5", "$6"]));
        assert_eq!(h.checked("!a"), Some("$6"));
        assert!(h.is_handled("!a", "$4") && !h.is_handled("!b", "$4") && !h.is_handled("!a", "$9"));
    }

    #[test]
    fn what_a_sync_left_out_knowingly() {
        let mut h = Handled::default();
        h.found("!a", found(&["$1"]));
        h.found("!a", found(&["$2", "$3", "$4"]));
        assert!(h.any_waiting());
        // A sync that gives only the newest leaves the older ones out: they
        // are not delivered as passed over.
        h.left_out("!a");
        assert!(!h.any_waiting() && sync(&mut h, &["$4"]).is_empty());
        // A room with nothing waiting is not changed.
        h.left_out("!b");
        assert!(h.checked("!b").is_none());
    }

    #[test]
    fn a_message_that_was_only_on_its_way() {
        let mut h = Handled::default();
        h.found("!a", found(&["$1"]));
        h.found("!a", found(&["$2", "-$state", "$3"]));
        assert!(h.any_waiting());
        // The next sync gives them.
        assert!(sync(&mut h, &["$2", "$3"]).is_empty() && !h.any_waiting());
        h.found("!a", found(&["$2", "-$state", "$3"]));
        assert_eq!(h.checked("!a"), Some("$3"));
        // One that the sync has, though it is not dealt with yet, was not passed over.
        h.found("!a", found(&["$4"]));
        assert!(h.passed_over(&HashSet::from(["$4".to_string()])).is_empty() && !h.any_waiting());
    }

    #[test]
    fn what_is_no_message_for_the_account_is_passed() {
        let mut h = Handled::default();
        h.found("!a", found(&["$1"]));
        // Its own, a change of the room, one taken back: nothing is due.
        h.found("!a", found(&["-$mine", "-$state", "$2", "-$later"]));
        assert_eq!(h.checked("!a"), Some("$state"));
        assert_eq!(sync(&mut h, &[]), ["!a $2"]);
    }

    #[test]
    fn a_room_first_heard_of_in_a_sync() {
        let mut h = Handled::default();
        // Nothing was in it when it was looked at.
        h.found("!a", found(&[]));
        assert_eq!(h.checked("!a"), None);
        h.known_from("!a", "$1");
        assert!(sync(&mut h, &["$1"]).is_empty());
        // What came after the sync's message is compared from then on.
        h.found("!a", found(&["$2"]));
        assert_eq!(sync(&mut h, &[]), ["!a $2"]);
        h.known_from("!a", "$9");
        assert_eq!(h.checked("!a"), Some("$1"));
    }

    #[test]
    fn rooms_apart_and_in_order() {
        let mut h = Handled::default();
        h.found("!b", found(&["$1"]));
        h.found("!a", found(&["$1"]));
        h.found("!b", found(&["$2", "$3"]));
        h.found("!a", found(&["$4"]));
        assert_eq!(sync(&mut h, &[]), ["!a $4", "!b $2", "!b $3"]);
    }

    #[test]
    fn older_messages_left_out_knowingly() {
        let mut h = Handled::default();
        h.found("!a", found(&["$1"]));
        h.found("!a", found(&["$2", "$3"]));
        // The sync that has $4 says it left older ones out.
        h.taken_up_to("!a", "$4");
        assert!(sync(&mut h, &["$4"]).is_empty());
        assert_eq!(h.checked("!a"), Some("$4"));
        // A history that was not read back as far as the room was checked.
        h.found(
            "!a",
            Found {
                events: found(&["$7", "$8"]).events,
                reached: false,
            },
        );
        assert!(sync(&mut h, &[]).is_empty());
        assert_eq!(h.checked("!a"), Some("$8"));
    }

    #[test]
    fn only_so_many_are_kept() {
        let mut h = Handled::default();
        for n in 0..RECENT + 10 {
            h.mark("!a", &format!("${n}"));
        }
        assert!(!h.is_handled("!a", "$9") && h.is_handled("!a", "$10"));
        assert!(h.is_handled("!a", &format!("${}", RECENT + 9)));
        assert_eq!(h.rooms["!a"].recent.len(), RECENT);
        // Said twice, it is kept once.
        h.changed = false;
        h.mark("!a", "$10");
        assert!(!h.changed && h.rooms["!a"].recent.len() == RECENT);
    }

    #[test]
    fn kept_for_the_next_bridge() {
        let mut h = Handled::default();
        h.found("!a", found(&["$1"]));
        h.mark("!a", "$2");
        h.mark("!a", "$3");
        h.mark("!unchecked", "$9");
        let saved = h.save("@me:s", "77");
        assert_eq!(
            saved,
            json!({"user_id": "@me:s", "since": "77",
                   "rooms": {"!a": {"checked": "$1", "recent": ["$2", "$3"]}}})
        );
        let mut again = Handled::load(&saved, "@me:s", "77").unwrap();
        assert_eq!(again.checked("!a"), Some("$1"));
        assert!(again.is_handled("!a", "$2") && again.is_handled("!a", "$3"));
        // What was dealt with before the restart is not found again; what was not is.
        again.found("!a", found(&["$2", "$2b", "$3"]));
        assert_eq!(sync(&mut again, &[]), ["!a $2b"]);
        // Another account's, another place's (some other bridge went on from
        // there), or not made as it should be: nothing.
        assert!(Handled::load(&saved, "@other:s", "77").is_none());
        assert!(Handled::load(&saved, "@me:s", "78").is_none());
        for wrong in [
            json!(5),
            json!({}),
            json!({"user_id": "@me:s", "since": "77"}),
            json!({"user_id": "@me:s", "since": "77", "rooms": []}),
            json!({"user_id": "@me:s", "since": "77", "rooms": {"!a": {"recent": []}}}),
            json!({"user_id": "@me:s", "since": 77, "rooms": {}}),
        ] {
            assert!(Handled::load(&wrong, "@me:s", "77").is_none(), "{wrong}");
        }
        let odd = json!({"user_id": "@me:s", "since": "77", "rooms": {"!a": {"checked": "$1", "recent": [5, "$2", null]}}});
        assert!(
            Handled::load(&odd, "@me:s", "77")
                .unwrap()
                .is_handled("!a", "$2")
        );
    }
}
