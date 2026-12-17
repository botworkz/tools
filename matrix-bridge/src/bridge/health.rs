//! How the following of the rooms is doing: what a failed sync or session
//! means, how long to wait before trying again, and what the session is told
//! of it. The bridge does what these say; they decide, and are tested here.

use std::time::Duration;

use crate::error::Error;

/// After how many failures in a row the session is told that nothing comes.
const DOWN: u32 = 2;

/// How often a sync from one place may be of no use before the place is given up.
const UNREADABLE: u32 = 3;

/// How long to wait before trying again, after so many failures in a row.
pub fn backoff(failures: u32) -> Duration {
    Duration::from_secs(2u64.saturating_pow(failures.min(5) + 1).min(60))
}

/// How the following of the rooms is doing, over its sessions.
#[derive(Default)]
pub(super) struct Health {
    /// Failures in a row, since a sync from a place was last read.
    failures: u32,
    /// The session has been told that nothing is delivered.
    told_down: bool,
    /// The session has been told of a gap in what it is given.
    told_gap: bool,
}

impl Health {
    /// A session has ended with `e`: whether the session is to be told now
    /// that nothing comes. It is told once, at the third failure in a row; it
    /// is never left to think that all is quiet. A session that has gone, or a
    /// token the server doesn't take, are said otherwise.
    pub fn session_failed(&mut self, e: &Error) -> bool {
        if matches!(e, Error::Gone) || e.is_unknown_token() || self.failures < DOWN {
            return false;
        }
        !std::mem::replace(&mut self.told_down, true)
    }

    /// How long to wait before the next session, which is one more failure:
    /// a server that fails is asked less and less often. It is nought again
    /// only once a sync from a place has been read.
    pub fn retry(&mut self) -> Duration {
        let wait = backoff(self.failures);
        self.failures = self.failures.saturating_add(1);
        wait
    }
}

/// What a session does after a sync that failed.
#[derive(Debug, PartialEq)]
pub(super) enum Next {
    /// The server doesn't know the place: it carries on from now.
    FromNow,
    /// The answer can't be read: asked for again from the same place, after
    /// this wait.
    AskAgain(Duration),
    /// Nor can the same place be read again and again: it is given up for
    /// now, after this wait. The session is told of the gap if `tell`.
    GiveUp { wait: Duration, tell: bool },
    /// The session ends with the error.
    End,
}

/// One session's following of the rooms, from where it started.
pub(super) struct Following {
    /// It carries on from where a session before it got to, and has read no
    /// sync from there yet.
    resumed: bool,
    /// Syncs in a row that couldn't be read.
    unreadable: u32,
}

impl Following {
    pub fn new(resumed: bool) -> Following {
        Following {
            resumed,
            unreadable: 0,
        }
    }

    pub fn resumed(&self) -> bool {
        self.resumed
    }

    /// A sync failed with `e`.
    pub fn failed(&mut self, e: &Error, health: &mut Health) -> Next {
        match e {
            // The place the bridge was at is not known to the server.
            Error::Matrix {
                status: 400 | 404, ..
            } if self.resumed => {
                self.resumed = false;
                Next::FromNow
            }
            // An answer of which not even the place it got to can be read. The
            // same may come again from the same place, so it is not asked for
            // from there for ever. The count goes on until a sync is read, over
            // a place given up as well: each wait is longer than the last.
            Error::Unreadable(_) => {
                self.unreadable = self.unreadable.saturating_add(1);
                let wait = backoff(self.unreadable - 1);
                if !self.unreadable.is_multiple_of(UNREADABLE) {
                    return Next::AskAgain(wait);
                }
                self.resumed = false;
                // Once for a gap, however long it gets.
                let tell = !std::mem::replace(&mut health.told_gap, true);
                Next::GiveUp { wait, tell }
            }
            _ => Next::End,
        }
    }

    /// A sync was read: all is well again. What the session is to be told of
    /// it, if anything.
    pub fn read(&mut self, health: &mut Health) -> Option<&'static str> {
        self.unreadable = 0;
        self.resumed = false;
        let said = if health.told_down {
            Some("the bridge is following the rooms again")
        } else if health.told_gap {
            Some(
                "the homeserver's answers can be read again: what is said from now on is delivered",
            )
        } else {
            None
        };
        *health = Health::default();
        said
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn matrix(status: u16) -> Error {
        Error::Matrix {
            status,
            body: json!({}),
        }
    }

    fn unreadable() -> Error {
        Error::Unreadable("x".into())
    }

    #[test]
    fn waiting_longer_each_time() {
        let waits: Vec<u64> = (0..7).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(waits, [2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(backoff(u32::MAX).as_secs(), 60);
    }

    #[test]
    fn a_place_the_server_does_not_know() {
        let mut health = Health::default();
        let mut f = Following::new(true);
        assert_eq!(f.failed(&matrix(404), &mut health), Next::FromNow);
        assert!(!f.resumed());
        // From now, the same is a failure like any other.
        assert_eq!(f.failed(&matrix(404), &mut health), Next::End);
        assert_eq!(
            Following::new(true).failed(&matrix(400), &mut health),
            Next::FromNow
        );
        assert_eq!(
            Following::new(false).failed(&matrix(400), &mut health),
            Next::End
        );
        assert_eq!(
            Following::new(true).failed(&matrix(500), &mut health),
            Next::End
        );
        assert_eq!(
            Following::new(true).failed(&Error::Gone, &mut health),
            Next::End
        );
    }

    #[test]
    fn syncs_that_cannot_be_read() {
        let mut health = Health::default();
        let mut f = Following::new(true);
        let secs = |n: u64| Duration::from_secs(n);
        assert_eq!(
            f.failed(&unreadable(), &mut health),
            Next::AskAgain(secs(2))
        );
        assert_eq!(
            f.failed(&unreadable(), &mut health),
            Next::AskAgain(secs(4))
        );
        assert!(f.resumed());
        // The third gives the place up, and the session is told.
        assert_eq!(
            f.failed(&unreadable(), &mut health),
            Next::GiveUp {
                wait: secs(8),
                tell: true
            }
        );
        assert!(!f.resumed());
        // The count goes on over it, and the gap is told only once.
        assert_eq!(
            f.failed(&unreadable(), &mut health),
            Next::AskAgain(secs(16))
        );
        assert_eq!(
            f.failed(&unreadable(), &mut health),
            Next::AskAgain(secs(32))
        );
        assert_eq!(
            f.failed(&unreadable(), &mut health),
            Next::GiveUp {
                wait: secs(60),
                tell: false
            }
        );
        // A sync that is read ends it, and says so.
        assert_eq!(
            f.read(&mut health),
            Some(
                "the homeserver's answers can be read again: what is said from now on is delivered"
            )
        );
        assert_eq!(f.read(&mut health), None);
        assert_eq!(
            f.failed(&unreadable(), &mut health),
            Next::AskAgain(secs(2))
        );
        // And a new gap is told again.
        f.failed(&unreadable(), &mut health);
        assert_eq!(
            f.failed(&unreadable(), &mut health),
            Next::GiveUp {
                wait: secs(8),
                tell: true
            }
        );
    }

    #[test]
    fn sessions_that_fail() {
        let mut health = Health::default();
        let e = matrix(502);
        let mut told = Vec::new();
        let mut waits = Vec::new();
        for _ in 0..5 {
            told.push(health.session_failed(&e));
            waits.push(health.retry().as_secs());
        }
        // Told once, at the third in a row; asked less and less often.
        assert_eq!(told, [false, false, true, false, false]);
        assert_eq!(waits, [2, 4, 8, 16, 32]);
        // Following again is said, and all is as it was.
        assert_eq!(
            Following::new(false).read(&mut health),
            Some("the bridge is following the rooms again")
        );
        assert_eq!(health.retry().as_secs(), 2);
    }

    #[test]
    fn what_is_said_otherwise_is_not_told_as_down() {
        let mut health = Health::default();
        for _ in 0..3 {
            health.retry();
        }
        let token = Error::Matrix {
            status: 401,
            body: json!({"errcode": "M_UNKNOWN_TOKEN"}),
        };
        assert!(token.is_unknown_token());
        assert!(!health.session_failed(&token));
        assert!(!health.session_failed(&Error::Gone));
        assert!(health.session_failed(&matrix(502)));
    }
}
