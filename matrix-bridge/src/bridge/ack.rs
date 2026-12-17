//! The automatic "busy" note: posted for the session when a mention that
//! waits on an answer goes unanswered for a while. One at a time, and no
//! more until the session has posted.

use tokio::task::JoinHandle;

#[derive(Default)]
pub struct Ack {
    /// The note that is waiting to be posted.
    waiting: Option<JoinHandle<()>>,
    /// A note is out; no more until the session posts.
    out: bool,
}

impl Ack {
    /// Whether a note is to be started now.
    pub fn due(&self) -> bool {
        !self.out && self.waiting.as_ref().is_none_or(|t| t.is_finished())
    }

    /// A note is started, which posts itself in a while.
    pub fn started(&mut self, waiting: JoinHandle<()>) {
        self.waiting = Some(waiting);
    }

    /// The note was posted.
    pub fn posted(&mut self) {
        self.out = true;
    }

    /// The session posts: it answers whoever was waiting, and a note that
    /// waits is not posted.
    pub fn answered(&mut self) {
        if let Some(waiting) = self.waiting.take() {
            waiting.abort();
        }
        self.out = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn one_note_until_the_session_posts() {
        let mut ack = Ack::default();
        assert!(ack.due());
        let note = tokio::spawn(tokio::time::sleep(Duration::from_secs(3600)));
        ack.started(note);
        // One is waiting: no other.
        assert!(!ack.due());
        // The session posts before it: it is not posted, and the next may come.
        ack.answered();
        assert!(ack.due());
        // One that was posted stands in the way of the next until the session posts.
        ack.started(tokio::spawn(async {}));
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(ack.due());
        ack.posted();
        assert!(!ack.due());
        ack.answered();
        assert!(ack.due());
    }

    #[tokio::test]
    async fn the_session_posting_stops_the_waiting_note() {
        let mut ack = Ack::default();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        ack.started(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = tx.send(());
        }));
        ack.answered();
        assert!(rx.await.is_err(), "the note was not stopped");
    }
}
