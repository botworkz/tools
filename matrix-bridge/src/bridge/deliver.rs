//! What a sync has: invitations, the rooms' state, and their messages, each
//! delivered to the session as the router says, or kept for the digest.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, json};

use super::out::{digest_meta, guarded, is_late, one_line, push, sent_at};
use super::router::Route;
use super::{Bridge, media};
use crate::config::{bare, short};
use crate::error::{Error, log_err};
use crate::events::{self, Event, Message, State};
use crate::matrix::Client;

impl Bridge {
    /// Takes in one sync. `replay` is of things as they are at a start, of
    /// which nothing is delivered. Only the session's end is an error: what
    /// else goes wrong costs the event it goes wrong with.
    pub(super) async fn handle(
        self: &Arc<Self>,
        client: &Client,
        r: &events::Sync,
        replay: bool,
        resumed: bool,
        limit: u32,
    ) -> Result<(), Error> {
        // What is done here for one invitation, one room or one message is
        // done under a guard: a panic costs that one, and the place moves on.
        let faulty = |what: String, panic: String| {
            log_err(format!("skipped {what}: a fault of the bridge: {panic}"));
        };
        if let Err(panic) =
            guarded(async { self.st().rooms.learn_account_data(&r.account_data.events) }).await
        {
            faulty("what the account keeps about its rooms".into(), panic);
        }
        for (room_id, invited) in &r.rooms.invite {
            // One that was waiting when a session carries on came in between.
            let announce = !replay || resumed;
            let handled =
                guarded(self.on_invite(client, room_id, &invited.invite_state.events, announce))
                    .await;
            match handled.unwrap_or_else(|panic| {
                Err(Error::Other(format!("a fault of the bridge: {panic}")))
            }) {
                Err(Error::Gone) => return Err(Error::Gone),
                Err(e) => log_err(format!("skipped an invitation to {room_id}: {e}")),
                Ok(()) => {}
            }
        }
        for (room_id, room) in &r.rooms.join {
            let learnt = guarded(async {
                let mut st = self.st();
                let events = room.state.events.iter().chain(&room.timeline.events);
                st.rooms.learn(&client.me, room_id, events);
                st.joined.insert(room_id.clone());
            });
            if let Err(panic) = learnt.await {
                faulty(format!("the state of {room_id}"), panic);
            }
        }
        for room_id in &r.rooms.leave {
            self.st().joined.remove(room_id);
        }
        for (room_id, room) in &r.rooms.join {
            // Each event is read by itself: one that can't be costs only itself.
            let events: Vec<Result<Event, String>> = room
                .timeline
                .events
                .iter()
                .map(|e| Event::read(e))
                .collect();
            let mut events = events.as_slice();
            if !replay {
                let mut st = self.st();
                if !events.is_empty() {
                    st.recheck.active(room_id, Instant::now());
                }
                // Older messages are left out knowingly where the account has
                // just come in, and where the server gave only the newest:
                // they are not what a sync passed over.
                let last = events
                    .iter()
                    .rev()
                    .find_map(|e| e.as_ref().ok()?.event_id.clone());
                if (room.timeline.limited || st.invited.contains(room_id))
                    && let Some(last) = last
                {
                    st.handled.taken_up_to(room_id, &last);
                } else if let Some(first) = events
                    .iter()
                    .find_map(|e| e.as_ref().ok()?.event_id.clone())
                {
                    st.handled.known_from(room_id, &first);
                }
            }
            if !replay && self.st().invited.remove(room_id) {
                // All of a room's messages are new to someone who has just come
                // in: only the last few are for them.
                events = &events[last_messages(events, self.cfg.new_room)..];
            } else if !replay && room.timeline.limited && !self.passive {
                // More was said than a sync gives, or than there was room for
                // in one: the session is told that it has not been given all.
                let told = guarded(async {
                    let name = one_line(&self.room_name(room_id));
                    let text = format!(
                        "[{}] {name}: more was said here than the newest {limit} messages of it, which \
                         follow: the older ones were skipped",
                        sent_at(None),
                    );
                    push(&text, digest_meta(Some(&name)), self.cfg.max_push)
                });
                match told.await {
                    Ok(pushed) => pushed?,
                    Err(panic) => faulty(format!("saying that {room_id} had more"), panic),
                }
            }
            for event in events {
                let result = match event {
                    Ok(event) if event.is("m.room.message") => {
                        let handled =
                            guarded(self.on_message(client, room_id, event, replay, false)).await;
                        let outcome = handled.unwrap_or_else(|panic| {
                            Err(Error::Other(format!("a fault of the bridge: {panic}")))
                        });
                        // Dealt with, however it went, unless the session has
                        // gone: it is not looked for in the room's history.
                        if !replay
                            && !matches!(outcome, Err(Error::Gone))
                            && let Some(id) = &event.event_id
                        {
                            self.st().handled.mark(room_id, id);
                        }
                        outcome.map_err(|e| (event.id().to_string(), e))
                    }
                    Ok(_) => Ok(()),
                    Err(e) => Err(("an event".to_string(), Error::Other(e.clone()))),
                };
                match result {
                    Err((_, Error::Gone)) => return Err(Error::Gone),
                    // Each start reads the last messages again: it says so once.
                    // An event that was not handled is passed over, and the
                    // place moves on past it.
                    Err((id, e)) if !replay => {
                        log_err(format!("skipped {id} in {}: {e}", self.room_name(room_id)))
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Joins a room one of the humans invites the account to, and says so.
    async fn on_invite(
        &self,
        client: &Client,
        room_id: &str,
        events: &[events::Raw],
        announce: bool,
    ) -> Result<(), Error> {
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
            return Ok(());
        };
        if !self.cfg.is_human(&sender) {
            return Ok(());
        }
        client
            .join(room_id)
            .await
            .map_err(|e| Error::Other(format!("join invite: {e}")))?;
        let name = {
            let mut st = self.st();
            st.rooms.learn(&client.me, room_id, events.iter());
            st.joined.insert(room_id.to_string());
            st.invited.insert(room_id.to_string());
            if direct {
                st.rooms.set_direct(room_id, &sender);
            }
            st.rooms.name(room_id)
        };
        if direct && let Err(e) = client.add_direct(&sender, room_id).await {
            log_err(format!("can't record the direct chat with {sender}: {e}"));
        }
        // A passive bridge leaves saying so to the one that delivers.
        if announce && !self.passive {
            let mut meta = Map::new();
            meta.insert("kind".into(), json!("invite"));
            meta.insert("sender".into(), json!(bare(&sender)));
            meta.insert("chat_id".into(), json!(name));
            push(
                &format!("{} invited you to {name}", short(&sender)),
                meta,
                self.cfg.max_push,
            )?;
        }
        Ok(())
    }

    /// Delivers a message of somebody else as the router says. `late` is one
    /// recovered from a room's history.
    pub(super) async fn on_message(
        self: &Arc<Self>,
        client: &Client,
        room_id: &str,
        event: &Event,
        replay: bool,
        late: bool,
    ) -> Result<(), Error> {
        let cfg = &self.cfg;
        let sender = event.sender.clone().unwrap_or_default();
        if sender == client.me {
            return Ok(());
        }
        // One that was recovered from a room's history may come in a sync
        // after all: it is dealt with once.
        if !replay
            && !late
            && let Some(id) = &event.event_id
            && self.st().handled.is_handled(room_id, id)
        {
            return Ok(());
        }
        let msg = Message::read(&event.content).map_err(Error::Other)?;
        if replay {
            // Not fetched: nobody is shown a message from before the start.
            let text = match msg.media() {
                Some(kind) => format!("[{kind}] {}", msg.body).trim().to_string(),
                None => msg.body.clone(),
            };
            self.record(room_id, &sender, &text, Some(event));
            return Ok(());
        }
        let text = match msg.media() {
            Some(kind) => media::save(client, cfg, kind, &msg).await,
            None => msg.body.clone(),
        };
        self.record(room_id, &sender, &text, Some(event));
        let human = cfg.is_human(&sender);
        let ts = event.origin_server_ts;
        let (chat, route) = {
            let mut st = self.st();
            let chat = st.rooms.name(room_id);
            let direct = st.rooms.direct.contains_key(room_id);
            let route = st.router.route(&client.me, room_id, &sender, direct, &msg);
            if route == Route::Digest {
                st.record.for_digest(&chat, short(&sender), &text, ts);
            }
            (chat, route)
        };
        let Route::Push { kind, wants_reply } = route else {
            return Ok(());
        };
        let mut meta = Map::new();
        meta.insert("sender".into(), json!(bare(&sender)));
        meta.insert("human".into(), json!(if human { "yes" } else { "no" }));
        meta.insert("chat_id".into(), json!(chat));
        if late || is_late(ts, cfg.late) {
            // It was sent while the bridge was down, or couldn't reach the
            // server, or the server's sync had passed it over.
            meta.insert("sent".into(), json!(sent_at(ts)));
        }
        meta.insert("kind".into(), json!(kind));
        if !self.passive {
            push(&text, meta, self.cfg.max_push)?;
            if let Some(id) = &event.event_id {
                // Said by the by: the next message doesn't wait for it.
                let _ = self.receipts.0.send((room_id.to_string(), id.clone()));
            }
        }
        if wants_reply {
            self.expect_reply(room_id, &sender);
        }
        Ok(())
    }

    /// A message waits on an answer: if the session posts nothing in a while,
    /// a "busy" note is posted for it.
    fn expect_reply(self: &Arc<Self>, room_id: &str, sender: &str) {
        let mut st = self.st();
        if self.passive || self.cfg.ack <= 0 || !st.ack.due() {
            return;
        }
        let (bridge, room_id, sender) = (self.clone(), room_id.to_string(), sender.to_string());
        st.ack.started(tokio::spawn(async move {
            bridge.auto_ack(&room_id, sender).await
        }));
    }

    async fn auto_ack(&self, room_id: &str, sender: String) {
        tokio::time::sleep(Duration::from_secs(self.cfg.ack as u64)).await;
        let text = format!(
            "[auto] {} is busy; your message is queued and it will answer when it can.",
            self.cfg.nick
        );
        let Some(client) = self.st().client.clone() else {
            return;
        };
        match client.send_text(&self.cfg, room_id, &text, &[sender]).await {
            Ok(_) => {
                // Only a note that was posted stands in the way of the next.
                self.st().ack.posted();
                self.record(room_id, &client.me, &text, None);
            }
            Err(e) => log_err(format!("auto-ack failed: {e}")),
        }
    }
}

/// Where in a room's events its last `count` messages start.
fn last_messages(events: &[Result<Event, String>], count: usize) -> usize {
    let mut left = count;
    for (n, event) in events.iter().enumerate().rev() {
        if event.as_ref().is_ok_and(|e| e.is("m.room.message")) {
            if left == 0 {
                return n + 1;
            }
            left -= 1;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_messages_of_a_room() {
        let event = |kind: &str| {
            Event::read(&serde_json::value::to_raw_value(&json!({"type": kind})).unwrap())
        };
        let message = || event("m.room.message");
        let other = || event("m.room.member");
        let unread = || Err("unread".to_string());
        let events = [
            message(),
            other(),
            message(),
            unread(),
            message(),
            other(),
            other(),
            message(),
            other(),
        ];
        assert_eq!(last_messages(&events, 10), 0);
        assert_eq!(last_messages(&events, 4), 0);
        assert_eq!(last_messages(&events, 3), 1);
        assert_eq!(last_messages(&events, 2), 3);
        assert_eq!(last_messages(&events, 1), 5);
        assert_eq!(last_messages(&[], 10), 0);
    }
}
