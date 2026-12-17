//! Finding what a sync passed over: rooms' histories are read back to where
//! they were checked up to, as the recheck says, and what they have that no
//! sync gave is delivered, late.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use super::Bridge;
use super::out::{digest_meta, guarded, one_line, push, sent_at};
use crate::error::{Error, log_err};
use crate::events::{self, Event};
use crate::handled::{Found, Handled};
use crate::matrix::Client;

/// The pages a room's history is read in: mostly the event it is checked up
/// to is among the last few, so a small page first.
const PAGES: [u32; 4] = [10, 50, 50, 50];

// A look reads no more events than a room keeps the ids of: what it reads
// beyond those could be a message that was dealt with long ago, whose id was
// let go, and it would be delivered again as passed over.
const _: () = assert!(
    PAGES[0] + PAGES[1] + PAGES[2] + PAGES[3] <= crate::handled::RECENT as u32,
    "a look at a room's history reads more than the ids a room keeps"
);

impl Bridge {
    /// Reads a room's history back to the event it is checked up to, and
    /// takes in what it says: at most so many pages of so many events.
    async fn look(&self, client: &Client, room_id: &str) -> Result<(), Error> {
        let checked = self.st().handled.checked(room_id).map(String::from);
        let mut newest_first: Vec<Event> = Vec::new();
        let (mut from, mut reached) = (None, false);
        for page in PAGES {
            // A room that was never looked at: only where it ends is wanted.
            let limit = if checked.is_none() { 1 } else { page };
            let (chunk, end) = client.messages(room_id, from.as_deref(), limit).await?;
            let count = chunk.len();
            for raw in &chunk {
                let Ok(event) = Event::read(raw) else {
                    continue;
                };
                if checked.is_some() && event.event_id == checked {
                    reached = true;
                    break;
                }
                newest_first.push(event);
            }
            if reached || checked.is_none() || count == 0 || end.is_none() {
                break;
            }
            from = end;
        }
        if checked.is_some() && !reached {
            log_err(format!(
                "the history of {} doesn't go back to where it was checked up to: taking it as it is now",
                self.room_name(room_id)
            ));
        }
        let events = newest_first
            .into_iter()
            .rev()
            .map(|event| {
                // What should have been given: a message of somebody else that
                // has not been taken back.
                let due = event.is("m.room.message")
                    && event.sender.as_deref() != Some(&client.me)
                    && event.content.as_object().is_some_and(|c| !c.is_empty());
                (event, due)
            })
            .collect();
        self.st().handled.found(room_id, Found { events, reached });
        Ok(())
    }

    /// Compares rooms' histories with what the syncs gave: `rooms` now, and
    /// every joined room when that is due, as the recheck says. That it can't
    /// be done is said, and is tried again later and later; it is never the
    /// end of the following.
    pub(super) async fn recheck(&self, client: &Client, rooms: Vec<String>) {
        let now = Instant::now();
        let rooms = {
            let st = self.st();
            st.recheck
                .rooms(now, rooms, || st.joined.iter().cloned().collect())
        };
        let Some(rooms) = rooms else {
            return;
        };
        let mut failed = None;
        for room_id in &rooms {
            if let Err(e) = self.look(client, room_id).await {
                failed = Some(format!("{}: {e}", self.room_name(room_id)));
                break;
            }
        }
        let wait = self.st().recheck.looked(now, failed.is_some());
        if let Some(e) = failed {
            log_err(format!(
                "can't compare a room's history with what was given: {e}: trying again in {} s",
                wait.as_secs()
            ));
        }
    }

    /// Deals now with the messages a sync passed over, and says that it does.
    pub(super) async fn recover(
        self: &Arc<Self>,
        client: &Client,
        r: &events::Sync,
    ) -> Result<(), Error> {
        if self.passive || !self.st().handled.any_waiting() {
            return Ok(());
        }
        let passed_over = {
            let st = &mut *self.st();
            passed_over(&mut st.handled, &st.invited, r)
        };
        for (room_id, events) in passed_over {
            let name = one_line(&self.room_name(room_id.as_str()));
            log_err(format!(
                "the homeserver's sync passed over {} message(s) in {name}, which are in the room's \
                 history: delivering them now ({})",
                events.len(),
                events.iter().map(|e| e.id()).collect::<Vec<_>>().join(" ")
            ));
            let text = format!(
                "[{}] {name}: the homeserver's sync had skipped {} message(s) here, which were recovered \
                 from the room's history: they come now, late, with the time they were sent",
                sent_at(None),
                events.len()
            );
            push(&text, digest_meta(Some(&name)), self.cfg.max_push)?;
            for event in &events {
                let handled = guarded(self.on_message(client, &room_id, event, false, true)).await;
                if let Some(skipped) = delivered(handled)? {
                    log_err(format!("skipped {} in {name}: {skipped}", event.id()));
                }
                if let Some(id) = &event.event_id {
                    self.st().handled.mark(&room_id, id);
                }
            }
        }
        Ok(())
    }
}

/// What a sync passed over, room by room in the order they were found, oldest
/// first: what a room's history had that the sync has not. Where the sync gives
/// only the newest (`limited`), or the account was invited and has just come
/// in, the older messages are left out knowingly: what waits there was not
/// passed over, and is not delivered.
fn passed_over(
    handled: &mut Handled,
    invited: &HashSet<String>,
    r: &events::Sync,
) -> Vec<(String, Vec<Event>)> {
    let given: HashSet<String> = r
        .rooms
        .join
        .values()
        .flat_map(|room| &room.timeline.events)
        .filter_map(|raw| Event::read(raw).ok()?.event_id)
        .collect();
    for (room_id, room) in &r.rooms.join {
        if room.timeline.limited || invited.contains(room_id) {
            handled.left_out(room_id);
        }
    }
    handled.passed_over(&given)
}

/// How the delivery of a message that was passed over went: what to say of one
/// that is skipped, or the end of all of them when the session has gone. A
/// fault of the bridge costs only that message.
fn delivered(outcome: Result<Result<(), Error>, String>) -> Result<Option<String>, Error> {
    match outcome {
        Ok(Ok(())) => Ok(None),
        Ok(Err(Error::Gone)) => Err(Error::Gone),
        Ok(Err(e)) => Ok(Some(e.to_string())),
        Err(panic) => Ok(Some(format!("a fault of the bridge: {panic}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{Joined, Sync};
    use serde_json::json;

    fn raw(id: &str) -> crate::events::Raw {
        serde_json::value::to_raw_value(&json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": "@a:x",
            "content": {"msgtype": "m.text", "body": id},
        }))
        .unwrap()
    }

    /// A room's history as it was looked at: checked up to `$0`, then these.
    fn looked(handled: &mut Handled, room_id: &str, ids: &[&str]) {
        let event = |id: &str| Event::read(&raw(id)).unwrap();
        handled.found(
            room_id,
            Found {
                events: vec![(event("$0"), true)],
                reached: true,
            },
        );
        let events = ids.iter().map(|id| (event(id), true)).collect();
        handled.found(
            room_id,
            Found {
                events,
                reached: true,
            },
        );
    }

    fn sync(rooms: &[(&str, bool, &[&str])]) -> Sync {
        let mut r = Sync::default();
        for (room_id, limited, ids) in rooms {
            let mut room = Joined::default();
            room.timeline.limited = *limited;
            room.timeline.events = ids.iter().map(|id| raw(id)).collect();
            r.rooms.join.insert(room_id.to_string(), room);
        }
        r
    }

    fn ids(found: Vec<(String, Vec<Event>)>) -> Vec<String> {
        found
            .into_iter()
            .flat_map(|(room, events)| {
                events
                    .into_iter()
                    .map(move |e| format!("{room} {}", e.event_id.unwrap()))
            })
            .collect()
    }

    #[test]
    fn what_a_sync_passed_over() {
        let mut h = Handled::default();
        looked(&mut h, "!a", &["$1", "$2", "$3"]);
        looked(&mut h, "!b", &["$4"]);
        // The sync has $3 and nothing of !b: the older ones of !a and all of
        // !b were passed over, oldest first, room by room.
        let r = sync(&[("!a", false, &["$3"])]);
        assert_eq!(
            ids(passed_over(&mut h, &HashSet::new(), &r)),
            ["!a $1", "!a $2", "!b $4"]
        );
    }

    #[test]
    fn what_a_sync_left_out_knowingly_is_not_delivered() {
        let mut h = Handled::default();
        looked(&mut h, "!a", &["$1", "$2", "$3"]);
        looked(&mut h, "!b", &["$4", "$5"]);
        looked(&mut h, "!c", &["$6"]);
        // !a only its newest; !b just joined by invitation; !c not in it.
        let r = sync(&[("!a", true, &["$3"]), ("!b", false, &["$5"])]);
        let invited = HashSet::from(["!b".to_string()]);
        assert_eq!(ids(passed_over(&mut h, &invited, &r)), ["!c $6"]);
        assert!(!h.any_waiting());
    }

    #[test]
    fn how_a_late_delivery_went() {
        assert_eq!(delivered(Ok(Ok(()))).unwrap(), None);
        assert!(matches!(delivered(Ok(Err(Error::Gone))), Err(Error::Gone)));
        assert_eq!(
            delivered(Ok(Err(Error::Other("no".into()))))
                .unwrap()
                .as_deref(),
            Some("no")
        );
        assert_eq!(
            delivered(Err("boom".into())).unwrap().as_deref(),
            Some("a fault of the bridge: boom")
        );
    }
}
