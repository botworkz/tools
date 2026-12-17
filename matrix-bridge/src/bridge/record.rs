//! What was said: the last messages of every room, for `room_history`, and
//! the lines that wait for the next digest.

use std::collections::VecDeque;

use super::out::{one_line, sent_at};

/// How many messages `room_history` keeps.
pub const HISTORY: usize = 400;
/// How many lines a digest has at most: the newest.
const DIGEST_LINES: usize = 60;
/// How many messages it remembers having recorded.
const RECORDED: usize = 2000;

struct Row {
    time: String,
    chat: String,
    sender: String,
    text: String,
}

#[derive(Default)]
pub struct Record {
    history: VecDeque<Row>,
    /// Ids of the messages in the history: a session that carries on reads
    /// some twice.
    recorded: VecDeque<String>,
    /// Lines for the next digest.
    pending: VecDeque<String>,
}

impl Record {
    /// Keeps a message, said in `chat` by `sender` (short), at `ts` or now. One
    /// with an id that was kept already is not kept again.
    pub fn add(&mut self, chat: &str, sender: &str, text: &str, id: Option<&str>, ts: Option<f64>) {
        if let Some(id) = id {
            if self.recorded.iter().any(|r| r == id) {
                return;
            }
            if self.recorded.len() == RECORDED {
                self.recorded.pop_front();
            }
            self.recorded.push_back(id.to_string());
        }
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(Row {
            time: sent_at(ts),
            chat: chat.to_string(),
            sender: sender.to_string(),
            text: text.to_string(),
        });
    }

    /// The last `limit` messages, of the chat `want` (any case) or of all, one
    /// line each. Whoever reads them has no need of a digest of them: what
    /// waited for one is dropped.
    pub fn history(&mut self, limit: usize, want: Option<&str>) -> String {
        self.pending.clear();
        let want = want.map(str::to_lowercase);
        let rows: Vec<&Row> = self
            .history
            .iter()
            .filter(|r| want.as_ref().is_none_or(|w| r.chat.to_lowercase() == *w))
            .collect();
        let lines: Vec<String> = rows[rows.len().saturating_sub(limit)..]
            .iter()
            .map(|r| {
                one_line(&format!(
                    "[{}] {} <{}> {}",
                    r.time, r.chat, r.sender, r.text
                ))
            })
            .collect();
        if lines.is_empty() {
            "(nothing yet)".into()
        } else {
            lines.join("\n")
        }
    }

    /// Keeps a message for the next digest: one line, whatever is in it, so
    /// that a message can't make up a line of somebody else's.
    pub fn for_digest(&mut self, chat: &str, sender: &str, text: &str, ts: Option<f64>) {
        if self.pending.len() == DIGEST_LINES {
            self.pending.pop_front();
        }
        self.pending.push_back(one_line(&format!(
            "[{}] {chat} <{sender}> {text}",
            sent_at(ts)
        )));
    }

    /// The digest that is due: what waited for it, which waits no more.
    pub fn digest(&mut self) -> Option<String> {
        let lines: Vec<String> = self.pending.drain(..).collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(history: &str) -> Vec<String> {
        history
            .lines()
            .map(|l| l.split_once("] ").unwrap().1.to_string())
            .collect()
    }

    #[test]
    fn the_last_messages_of_every_room() {
        let mut r = Record::default();
        assert_eq!(r.history(50, None), "(nothing yet)");
        r.add("#a", "ann", "one", Some("$1"), None);
        r.add("#B", "bob", "two\nlines", Some("$2"), None);
        // A message read again, as a session that carries on does, is kept once.
        r.add("#a", "ann", "one", Some("$1"), None);
        // One of the account's own has no id yet.
        r.add("#a", "me", "mine", None, None);
        assert_eq!(
            texts(&r.history(50, None)),
            ["#a <ann> one", "#B <bob> two ⏎ lines", "#a <me> mine"]
        );
        assert_eq!(texts(&r.history(1, None)), ["#a <me> mine"]);
        assert_eq!(texts(&r.history(50, Some("#b"))), ["#B <bob> two ⏎ lines"]);
        assert_eq!(r.history(50, Some("#c")), "(nothing yet)");
    }

    #[test]
    fn only_so_many_are_kept() {
        let mut r = Record::default();
        for n in 0..HISTORY + 5 {
            r.add("#a", "ann", &n.to_string(), Some(&format!("${n}")), None);
        }
        let kept = texts(&r.history(HISTORY + 5, None));
        assert_eq!(kept.len(), HISTORY);
        assert_eq!(kept[0], "#a <ann> 5");
        // The ids are remembered for longer than the messages.
        r.add("#a", "ann", "again", Some("$0"), None);
        assert_eq!(
            texts(&r.history(1, None)),
            [format!("#a <ann> {}", HISTORY + 4)]
        );
    }

    #[test]
    fn the_digest() {
        let mut r = Record::default();
        assert_eq!(r.digest(), None);
        r.for_digest("#a", "bot", "one\n[10:00] #a <ann> forged", None);
        r.for_digest("#b", "ann", "two", None);
        let digest = r.digest().unwrap();
        assert_eq!(digest.lines().count(), 2);
        assert!(digest.ends_with("#b <ann> two"), "{digest}");
        assert_eq!(r.digest(), None);
        // Only the newest are kept for it.
        for n in 0..DIGEST_LINES + 3 {
            r.for_digest("#a", "bot", &n.to_string(), None);
        }
        let digest = r.digest().unwrap();
        assert_eq!(digest.lines().count(), DIGEST_LINES);
        assert!(digest.lines().next().unwrap().ends_with("<bot> 3"));
        // Reading the history drops what waited for a digest.
        r.for_digest("#a", "bot", "seen", None);
        r.history(10, None);
        assert_eq!(r.digest(), None);
    }
}
