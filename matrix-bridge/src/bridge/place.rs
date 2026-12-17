//! Where the bridge had got to, kept for the next one of the same account,
//! and what it had dealt with up to there.
//!
//! What has been dealt with is kept in a file of its own beside the place.
//! Another program may read and write the place's file, and would write it
//! without anything it doesn't know of. The file says which place it is of:
//! if the place's file has another by the next start, some other bridge went
//! on from there, and this one's record is of no use.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::config::Config;
use crate::handled::Handled;
use crate::matrix;

pub struct Place {
    since: PathBuf,
    handled: PathBuf,
}

impl Place {
    pub fn new(cfg: &Config) -> Place {
        Place {
            since: cfg.state.join(format!("{}.json", cfg.nick)),
            handled: cfg.state.join(format!("{}.handled.json", cfg.nick)),
        }
    }

    /// The place the account `me` had got to.
    pub fn since(&self, me: &str) -> Option<String> {
        let text = std::fs::read_to_string(&self.since).ok()?;
        let state: Value = serde_json::from_str(&text).ok()?;
        if state.get("user_id")?.as_str()? != me {
            return None;
        }
        state.get("since")?.as_str().map(String::from)
    }

    pub fn save_since(&self, me: &str, since: &str) -> std::io::Result<()> {
        let text = json!({"user_id": me, "since": since}).to_string();
        matrix::write_private(&self.since, &text)
    }

    /// What the account `me` had dealt with up to the place `since`.
    pub fn handled(&self, me: &str, since: &str) -> Option<Handled> {
        let text = std::fs::read_to_string(&self.handled).ok()?;
        Handled::load(&serde_json::from_str(&text).ok()?, me, since)
    }

    pub fn save_handled(&self, handled: &Handled, me: &str, since: &str) -> std::io::Result<()> {
        matrix::write_private(&self.handled, &handled.save(me, since).to_string())
    }
}

/// Whether a sync can carry on from a saved token, given the one for now.
/// Some servers' tokens are counts, and such a server takes anything else for
/// the very start. After its database is made anew, a saved one is ahead of
/// it, and a sync from there would wait for the count to catch up.
pub fn usable(since: &str, now: &str) -> bool {
    let count = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    if !count(now) {
        return true; // another kind of token: the server will say if it doesn't know it
    }
    let number = |t: &str| {
        let t = t.trim_start_matches('0').to_string();
        (t.len(), t)
    };
    count(since) && number(since) <= number(now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A place in a directory of its own, which is removed afterwards.
    struct Scratch(PathBuf, Place);

    impl Scratch {
        fn new() -> Scratch {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "claude-matrix-place-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let place = Place {
                since: dir.join("me.json"),
                handled: dir.join("me.handled.json"),
            };
            Scratch(dir, place)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn carrying_on() {
        assert!(usable("5", "5"));
        assert!(usable("5", "10"));
        assert!(usable("0005", "10"));
        assert!(!usable("11", "10"));
        assert!(!usable("999999999999999999999999999999999999999999", "10"));
        assert!(!usable("nonsense", "10"));
        assert!(!usable("", "10"));
        assert!(usable("s1_2", "s3_4"));
    }

    #[test]
    fn the_place_of_an_account() {
        let s = Scratch::new();
        assert_eq!(s.1.since("@me:s"), None);
        s.1.save_since("@me:s", "s42").unwrap();
        assert_eq!(s.1.since("@me:s").as_deref(), Some("s42"));
        // Another account's place is not this one's.
        assert_eq!(s.1.since("@other:s"), None);
        // Nor is a file that is not one.
        std::fs::write(&s.1.since, "not json").unwrap();
        assert_eq!(s.1.since("@me:s"), None);
    }

    #[test]
    fn what_was_dealt_with_up_to_a_place() {
        let s = Scratch::new();
        let mut handled = Handled::default();
        handled.mark("!a", "$1");
        handled.taken_up_to("!a", "$1");
        s.1.save_handled(&handled, "@me:s", "s42").unwrap();
        let again = s.1.handled("@me:s", "s42").unwrap();
        assert_eq!(again.checked("!a"), Some("$1"));
        // Of another place, or another account, it is of no use.
        assert!(s.1.handled("@me:s", "s43").is_none());
        assert!(s.1.handled("@other:s", "s42").is_none());
    }
}
