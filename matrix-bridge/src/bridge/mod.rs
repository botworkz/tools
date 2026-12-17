//! The bridge: it follows the account's rooms and posts for the session. It
//! orchestrates; what is decided and kept is the components':
//!
//! - `router`: who is heard, and how;
//! - `record`: what was said, for `room_history` and the digest;
//! - `ack`: the automatic "busy" note;
//! - `recheck`: when rooms' histories are compared with what the syncs gave;
//! - `place`: where the bridge had got to, for the next one;
//! - `media`: images and files others post;
//! - `out`: what goes to the session.
//!
//! The bridge itself follows the rooms here, delivers what a sync has in
//! `deliver`, finds what a sync passed over in `recovery`, and answers the
//! session's tools in `tools`.

mod ack;
mod deliver;
mod health;
mod media;
mod out;
mod place;
mod recheck;
mod record;
mod recovery;
mod router;
mod tools;

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::config::{APP, Config, short};
use crate::error::{Error, log_err};
use crate::events::Event;
use crate::handled::Handled;
use crate::matrix::{self, Client};
use crate::rooms::Rooms;

use ack::Ack;
use out::{digest_meta, push, sent_at};
use place::Place;
use recheck::Recheck;
use record::Record;
use router::Router;

pub use health::backoff;
use health::{Following, Health, Next};
pub use out::{emit_line, guarded, local_time, one_line};
pub use place::usable;

struct State_ {
    client: Option<Arc<Client>>,
    rooms: Rooms,
    joined: HashSet<String>,
    /// Rooms joined by invitation, until their first messages.
    invited: HashSet<String>,
    router: Router,
    record: Record,
    ack: Ack,
    /// What has been dealt with, to find what a sync passed over.
    handled: Handled,
    /// What a bridge before this one had dealt with has been read.
    handled_loaded: bool,
    recheck: Recheck,
}

/// A message that was read: its room and its id.
type Read = (String, String);

pub struct Bridge {
    pub cfg: Arc<Config>,
    /// Another bridge for this name owns delivery.
    pub passive: bool,
    /// Held from a sync's first message until the place after it is saved.
    pub busy: tokio::sync::Mutex<()>,
    ready: tokio::sync::watch::Sender<bool>,
    /// The messages that are to be said to have been read: (room, event).
    receipts: (
        tokio::sync::mpsc::UnboundedSender<Read>,
        Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<Read>>>,
    ),
    place: Place,
    st: Mutex<State_>,
}

impl Bridge {
    pub fn new(cfg: Arc<Config>, passive: bool) -> Arc<Bridge> {
        let (receipts, due) = tokio::sync::mpsc::unbounded_channel();
        // A passive bridge delivers nothing, so it looks for nothing that was
        // passed over.
        let recheck = Recheck::new(if passive { 0 } else { cfg.recheck });
        Arc::new(Bridge {
            passive,
            busy: tokio::sync::Mutex::new(()),
            ready: tokio::sync::watch::channel(false).0,
            receipts: (receipts, Mutex::new(Some(due))),
            place: Place::new(&cfg),
            st: Mutex::new(State_ {
                client: None,
                rooms: Rooms::default(),
                joined: HashSet::new(),
                invited: HashSet::new(),
                router: Router::new(cfg.clone()),
                record: Record::default(),
                ack: Ack::default(),
                handled: Handled::default(),
                handled_loaded: false,
                recheck,
            }),
            cfg,
        })
    }

    fn st(&self) -> MutexGuard<'_, State_> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn room_name(&self, room_id: &str) -> String {
        self.st().rooms.name(room_id)
    }

    /// Keeps a message for `room_history`.
    fn record(&self, room_id: &str, sender: &str, text: &str, event: Option<&Event>) {
        let mut st = self.st();
        let chat = st.rooms.name(room_id);
        let id = event.and_then(|e| e.event_id.as_deref());
        let ts = event.and_then(|e| e.origin_server_ts);
        st.record.add(&chat, short(sender), text, id, ts);
    }

    /// Says that messages were read, one room after the other and in the
    /// order they came in, apart from the following of the rooms: a server
    /// that is slow to take it holds nothing up. Of what has gathered for a
    /// room meanwhile only the last is said. It doesn't matter much if it
    /// can't be said, but it is not kept quiet.
    /// While the server doesn't take them, that is said once, and again
    /// when it takes one.
    async fn say_read(self: Arc<Self>, mut due: tokio::sync::mpsc::UnboundedReceiver<Read>) {
        let mut failing = false;
        while let Some(first) = due.recv().await {
            let mut last = vec![first];
            while let Ok((room_id, id)) = due.try_recv() {
                last.retain(|(room, _)| *room != room_id);
                last.push((room_id, id));
            }
            let Some(client) = self.st().client.clone() else {
                continue;
            };
            for (room_id, id) in last {
                match client.receipt(&room_id, &id).await {
                    Err(e) if !failing => {
                        failing = true;
                        log_err(format!(
                            "can't say that {id} in {} was read: {e} (and no more of this until it can)",
                            self.room_name(&room_id)
                        ));
                    }
                    Err(_) => {}
                    Ok(()) if failing => {
                        failing = false;
                        log_err("it can be said again that messages were read");
                    }
                    Ok(()) => {}
                }
            }
        }
    }

    /// Follows the rooms for as long as the session is there. When the server
    /// can't be reached it tries again, from the place it had got to: soon at
    /// first, then less and less often.
    pub async fn run(self: Arc<Self>) {
        let due = self
            .receipts
            .1
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(due) = due {
            tokio::spawn(self.clone().say_read(due));
        }
        let mut since = None;
        let mut health = Health::default();
        loop {
            let outcome = self.session(&mut since, &mut health).await;
            let outcome = match outcome {
                Err(e) if health.session_failed(&e) => self
                    .tell(&format!(
                        "the bridge is not following the rooms, and nothing is delivered until \
                         it is again: {e}. It keeps trying, and will say when it is back"
                    ))
                    .and(Err(e)),
                Err(e) if e.is_unknown_token() => {
                    let said = self.tell(&format!(
                        "the bridge has stopped, and nothing is delivered any more: the homeserver \
                         doesn't take the saved token of {} ({e})",
                        self.cfg.nick
                    ));
                    said.and(Err(e))
                }
                other => other,
            };
            match outcome {
                Err(Error::Gone) => {
                    // The place is not saved: the next start is given again
                    // what couldn't be delivered.
                    log_err("the session has gone: stopping");
                    std::process::exit(0);
                }
                Err(e) if e.is_unknown_token() => {
                    // Asking again will not make the server know it.
                    log_err(format!(
                        "matrix: {e}: the homeserver doesn't take the saved token of {} any more: \
                         log in again with `{APP} login {} PASSWORD`. Stopping.",
                        self.cfg.nick, self.cfg.nick
                    ));
                    std::process::exit(1);
                }
                Err(e) => log_err(format!("matrix: {e}")),
                Ok(()) => {}
            }
            self.ready.send_replace(false);
            tokio::time::sleep(health.retry()).await;
        }
    }

    /// Pushes the session a line about the bridge itself: of the kind of a
    /// digest, in no room. A passive bridge delivers nothing, and says nothing.
    fn tell(&self, text: &str) -> Result<(), Error> {
        if self.passive {
            return Ok(());
        }
        let text = one_line(&format!("[{}] {text}", sent_at(None)));
        push(&text, digest_meta(None), self.cfg.max_push)
    }

    /// Keeps the place for the next bridge of the account, with what was
    /// dealt with up to there. A passive bridge delivers nothing, so it
    /// neither reads nor writes it.
    fn save_since(&self, me: &str, since: &str) {
        if self.passive {
            return;
        }
        if let Err(e) = self.place.save_since(me, since) {
            log_err(format!("can't save where the bridge is: {e}"));
        }
        self.save_handled(me, since, true);
    }

    /// Keeps what was dealt with up to the place: `always`, or if it changed.
    fn save_handled(&self, me: &str, since: &str, always: bool) {
        if self.passive || self.cfg.recheck <= 0 {
            return;
        }
        let saved = {
            let mut st = self.st();
            if !always && !st.handled.changed {
                return;
            }
            st.handled.changed = false;
            self.place.save_handled(&st.handled, me, since)
        };
        if let Err(e) = saved {
            log_err(format!("can't save what the bridge has dealt with: {e}"));
        }
    }

    /// Goes on from now, as the rooms are now: where the place it was at is
    /// given up. Whether the session is told of the gap is `tell`. The new
    /// place is saved and returned.
    async fn from_now(self: &Arc<Self>, client: &Arc<Client>, tell: bool) -> Result<String, Error> {
        let (fresh, _) = client.sync_fitting(self.cfg.backlog, None, None).await?;
        self.handle(client, &fresh, true, false, self.cfg.backlog)
            .await?;
        self.save_since(&client.me, &fresh.next_batch);
        // The session is told, as nothing else will tell it.
        if tell {
            self.tell(
                "the homeserver's answers can't be read: messages sent since they couldn't may \
                 have been missed, in any room, and may be until they can again. room_history \
                 has the last of each room",
            )?;
        }
        Ok(fresh.next_batch)
    }

    /// After a sync from `at` was dealt with: the rooms' histories are looked
    /// at as the recheck says, and the place is moved on and saved.
    async fn after_sync(&self, client: &Client, r: &crate::events::Sync, at: &mut String) {
        // Then the rooms' histories are looked at, as the recheck says.
        let moved = r.next_batch != *at;
        let said: Vec<String> = r
            .rooms
            .join
            .iter()
            .filter(|(_, room)| !room.timeline.events.is_empty())
            .map(|(room_id, _)| room_id.clone())
            .collect();
        let rooms = self.st().recheck.after_sync(Instant::now(), said, moved);
        self.recheck(client, rooms).await;
        if moved {
            *at = r.next_batch.clone();
            self.save_since(&client.me, at);
        } else {
            self.save_handled(&client.me, at, false);
        }
    }

    async fn session(
        self: &Arc<Self>,
        since: &mut Option<String>,
        health: &mut Health,
    ) -> Result<(), Error> {
        let cfg = &self.cfg;
        let creds = matrix::creds_for(cfg, &cfg.nick, true).await?;
        let client = Arc::new(Client::new(cfg, creds)?);
        {
            let mut st = self.st();
            st.client = Some(client.clone());
            st.rooms = Rooms::default();
            st.joined.clear();
        }
        for room in cfg.rooms.iter().filter(|r| r.autojoin) {
            match client.join(&cfg.full_alias(&room.alias)).await {
                Err(e @ Error::Matrix { .. }) => log_err(format!("join #{}: {e}", room.alias)),
                other => drop(other?),
            }
        }
        // First everything as it is now: the rooms, their names, and their last
        // messages for room_history. None of that is delivered.
        let (now, _) = client.sync_fitting(cfg.backlog, None, None).await?;
        if !self.passive && since.is_none() {
            *since = self.place.since(&client.me);
        }
        if since.as_ref().is_some_and(|s| !usable(s, &now.next_batch)) {
            log_err("the server can't carry on from where the bridge was: starting from now");
            *since = None;
        }
        // Then it carries on from where the last session got to, so that what was
        // sent in between is delivered. The very first has nowhere to carry on from.
        let mut following = Following::new(since.is_some());
        self.handle(&client, &now, true, following.resumed(), cfg.backlog)
            .await?;
        let mut at = since.clone().unwrap_or_else(|| now.next_batch.clone());
        *since = Some(at.clone());
        // What the bridge before this one had dealt with, if it stopped at this
        // place: a message that a sync passed over just before is then found.
        if !self.passive
            && cfg.recheck > 0
            && !std::mem::replace(&mut self.st().handled_loaded, true)
            && following.resumed()
        {
            match self.place.handled(&client.me, &at) {
                Some(handled) => self.st().handled = handled,
                None => log_err(
                    "no record of what was dealt with up to the saved place: \
                     the rooms are taken as they are now",
                ),
            }
        }
        self.recheck(&client, Vec::new()).await;
        self.ready.send_replace(true);
        loop {
            // A message found in a room's history that no sync has given may be
            // on its way: the next sync says, and is not waited for.
            // And the rooms are looked at once more a little after the place
            // moved: no sync is waited for longer than until then.
            let wait = {
                let st = self.st();
                if st.handled.any_waiting() {
                    0
                } else {
                    st.recheck.sync_wait(Instant::now()).as_millis() as u32
                }
            };
            let (r, limit) = match client
                .sync_fitting(cfg.backlog, Some(&at), Some(wait))
                .await
            {
                Err(e) => match following.failed(&e, health) {
                    Next::FromNow => {
                        log_err(format!(
                            "the server doesn't know where the bridge was: starting from now: {e}"
                        ));
                        at = now.next_batch.clone();
                        *since = Some(at.clone());
                        continue;
                    }
                    Next::AskAgain(wait) => {
                        log_err(format!("a sync from {at} can't be read: {e}: asking again"));
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                    Next::GiveUp { wait, tell } => {
                        log_err(format!(
                            "a sync from {at} can't be read: {e}: giving that place up, and going \
                             on from now. What was said in between is not delivered."
                        ));
                        tokio::time::sleep(wait).await;
                        at = self.from_now(&client, tell).await?;
                        *since = Some(at.clone());
                        continue;
                    }
                    Next::End => return Err(e),
                },
                Ok(answer) => answer,
            };
            if let Some(said) = following.read(health) {
                self.tell(said)?;
            }
            // If the session ends in between, what it has just been given would be
            // given to the next one again: the end waits for this.
            let _busy = self.busy.lock().await;
            // What a room's history had and this sync, asked for after it was
            // read, has not: the sync passed it over. It is older than what
            // the sync has, and comes first.
            self.recover(&client, &r).await?;
            self.handle(&client, &r, false, false, limit).await?;
            self.after_sync(&client, &r, &mut at).await;
            *since = Some(at.clone());
        }
    }

    /// Every so often, pushes what was said to nobody in particular.
    pub async fn digest_loop(self: Arc<Self>) {
        if self.cfg.digest <= 0 {
            return;
        }
        loop {
            tokio::time::sleep(Duration::from_secs(self.cfg.digest as u64)).await;
            let Some(digest) = self.st().record.digest() else {
                continue;
            };
            if push(&digest, digest_meta(None), self.cfg.max_push).is_err() {
                std::process::exit(0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_state_is_still_to_be_had_after_a_panic_that_held_it() {
        let b = Bridge::new(router::tests::config(&[]), false);
        let held = b.clone();
        let _ = guarded(async move {
            let _st = held.st();
            panic!("while holding the state");
        })
        .await;
        assert!(!b.st().router.engaged("!a"));
    }
}
