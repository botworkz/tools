//! When rooms' histories are compared with what the syncs gave, to find what
//! a sync passed over: the rooms a sync said something of, right after it and
//! once more a little later; the ones where something went on lately, when a
//! sync said nothing and yet moved the place; and every room every so often.
//! That it can't be done is tried again later and later.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::backoff;

/// For how long after a sync said something of a room it counts as one where
/// something is going on.
const LATELY: Duration = Duration::from_secs(300);
/// How many of those are looked at, at most: the latest.
const LATEST: usize = 5;
/// How long after a sync moved the place the rooms that had something lately
/// are looked at once more.
const AGAIN: Duration = Duration::from_secs(2);
/// How long a sync waits at most for something to say.
const SYNC_WAIT: Duration = Duration::from_secs(30);

pub struct Recheck {
    /// How often every room is looked at; none, for never.
    every: Option<Duration>,
    /// When every room is next looked at, or a failed look is tried again.
    at: Option<Instant>,
    /// How often in a row a history could not be read.
    failures: u32,
    /// When each room last had something in a sync.
    active_at: HashMap<String, Instant>,
    /// When the rooms that had something lately are looked at once more.
    again: Option<Instant>,
}

impl Recheck {
    /// Every room every `every` seconds; nought or less for never, and then
    /// no room at all.
    pub fn new(every: i64) -> Recheck {
        Recheck {
            every: (every > 0).then(|| Duration::from_secs(every as u64)),
            at: None,
            failures: 0,
            active_at: HashMap::new(),
            again: None,
        }
    }

    /// A sync said something of the room.
    pub fn active(&mut self, room_id: &str, now: Instant) {
        self.active_at.insert(room_id.to_string(), now);
    }

    /// How long the next sync may wait: not past when the rooms are to be
    /// looked at once more.
    pub fn sync_wait(&self, now: Instant) -> Duration {
        self.again.map_or(SYNC_WAIT, |at| {
            at.saturating_duration_since(now).min(SYNC_WAIT)
        })
    }

    /// The rooms to look at after a sync that said something of `said`, and
    /// `moved` the place or didn't. If it said nothing and yet the place
    /// moved, the ones where something went on lately: that is how a message
    /// is passed over. A message that a sync passed over may not be in the
    /// room's history yet either when the sync comes: so they are looked at
    /// again a little later.
    pub fn after_sync(&mut self, now: Instant, mut said: Vec<String>, moved: bool) -> Vec<String> {
        let due = self.again.is_some_and(|at| now >= at);
        if due {
            self.again = None;
        }
        if (said.is_empty() && moved) || due {
            let mut lately: Vec<(&String, &Instant)> = self
                .active_at
                .iter()
                .filter(|(_, at)| now.saturating_duration_since(**at) < LATELY)
                .collect();
            lately.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
            for (room_id, _) in lately.into_iter().take(LATEST) {
                if !said.contains(room_id) {
                    said.push(room_id.clone());
                }
            }
        }
        if moved && self.every.is_some() {
            self.again = Some(now + AGAIN);
        }
        said
    }

    /// Which rooms to look at now, of `rooms`, or every joined one when that
    /// is due; none at all while a failure is waited out.
    pub fn rooms(
        &self,
        now: Instant,
        rooms: Vec<String>,
        joined: impl FnOnce() -> Vec<String>,
    ) -> Option<Vec<String>> {
        self.every?;
        match self.at {
            // Not before it is due again after a failure.
            Some(at) if now < at && self.failures > 0 => None,
            Some(at) if now < at => Some(rooms),
            _ => {
                let mut all = joined();
                all.sort();
                Some(all)
            }
        }
    }

    /// The rooms were looked at, as `rooms` said, and it `failed` or not.
    /// Says how long until it is tried again.
    pub fn looked(&mut self, now: Instant, failed: bool) -> Duration {
        let Some(every) = self.every else {
            return Duration::ZERO;
        };
        if failed {
            let wait = backoff(self.failures);
            self.failures = self.failures.saturating_add(1);
            self.at = Some(now + wait);
            return wait;
        }
        self.failures = 0;
        if self.at.is_none_or(|at| now >= at) {
            self.at = Some(now + every);
        }
        every
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(rooms: &[&str]) -> Vec<String> {
        rooms.iter().map(|r| r.to_string()).collect()
    }

    fn joined() -> Vec<String> {
        names(&["!c", "!a", "!b"])
    }

    #[test]
    fn every_room_and_then_the_ones_a_sync_names() {
        let now = Instant::now();
        let mut r = Recheck::new(60);
        // At the start every room is due.
        assert_eq!(
            r.rooms(now, names(&["!x"]), joined),
            Some(names(&["!a", "!b", "!c"]))
        );
        assert_eq!(r.looked(now, false), Duration::from_secs(60));
        // Until every room is due again, only those named.
        let soon = now + Duration::from_secs(10);
        assert_eq!(r.rooms(soon, names(&["!x"]), joined), Some(names(&["!x"])));
        assert_eq!(r.looked(soon, false), Duration::from_secs(60));
        let later = now + Duration::from_secs(61);
        assert_eq!(
            r.rooms(later, names(&["!x"]), joined),
            Some(joined_sorted())
        );
    }

    fn joined_sorted() -> Vec<String> {
        names(&["!a", "!b", "!c"])
    }

    #[test]
    fn a_failure_is_waited_out_longer_each_time() {
        let now = Instant::now();
        let mut r = Recheck::new(60);
        assert_eq!(r.looked(now, true), Duration::from_secs(2));
        // Nothing is looked at until then, not even what a sync names.
        assert_eq!(
            r.rooms(now + Duration::from_secs(1), names(&["!x"]), joined),
            None
        );
        let then = now + Duration::from_secs(2);
        assert_eq!(r.rooms(then, names(&["!x"]), joined), Some(joined_sorted()));
        assert_eq!(r.looked(then, true), Duration::from_secs(4));
        // One that goes through starts the count again.
        let after = then + Duration::from_secs(4);
        assert_eq!(r.looked(after, false), Duration::from_secs(60));
        assert_eq!(r.looked(after, true), Duration::from_secs(2));
    }

    #[test]
    fn never_at_nought() {
        let now = Instant::now();
        let mut r = Recheck::new(0);
        assert_eq!(r.rooms(now, names(&["!x"]), joined), None);
        assert_eq!(r.looked(now, true), Duration::ZERO);
        // Nor once more after a sync, which then waits as long as it likes.
        r.after_sync(now, names(&["!x"]), true);
        assert_eq!(r.sync_wait(now), SYNC_WAIT);
        assert_eq!(Recheck::new(-1).rooms(now, Vec::new(), joined), None);
    }

    #[test]
    fn once_more_a_little_after_the_place_moved() {
        let now = Instant::now();
        let mut r = Recheck::new(60);
        assert_eq!(r.sync_wait(now), SYNC_WAIT);
        r.active("!a", now);
        // A sync that said something of a room: that one.
        assert_eq!(r.after_sync(now, names(&["!a"]), true), names(&["!a"]));
        // The next sync doesn't wait past when they are looked at again.
        assert_eq!(r.sync_wait(now), AGAIN);
        assert_eq!(r.sync_wait(now + AGAIN * 2), Duration::ZERO);
        // Then the rooms of late are looked at once more.
        let then = now + AGAIN;
        assert_eq!(r.after_sync(then, Vec::new(), false), names(&["!a"]));
        assert_eq!(r.sync_wait(then), SYNC_WAIT);
        // A sync that neither said anything nor moved: nothing.
        assert!(r.after_sync(then, Vec::new(), false).is_empty());
    }

    #[test]
    fn the_rooms_of_late_when_a_sync_moved_on_saying_nothing() {
        let now = Instant::now();
        let mut r = Recheck::new(60);
        for (n, room) in ["!a", "!b", "!c", "!d", "!e", "!f"].iter().enumerate() {
            r.active(room, now + Duration::from_secs(n as u64));
        }
        r.active("!old", now);
        let then = now + Duration::from_secs(10);
        // Only the latest five, the latest first; and not one of long ago.
        let mut looked = r.after_sync(then, Vec::new(), true);
        assert_eq!(looked, names(&["!f", "!e", "!d", "!c", "!b"]));
        let long_after = now + LATELY + Duration::from_secs(6);
        looked = r.after_sync(long_after, Vec::new(), true);
        assert!(looked.is_empty(), "{looked:?}");
        // A sync that named a room: that, and the rest only when it is due.
        r.active("!g", long_after);
        let named = r.after_sync(long_after, names(&["!x"]), true);
        assert_eq!(named, names(&["!x"]));
    }
}
