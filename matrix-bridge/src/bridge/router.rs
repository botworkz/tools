//! Who is heard, and how: what becomes of a message of somebody else, by
//! where it was said, who said it and whom it addresses.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::{Config, bare};
use crate::events::{Mentions, Message};
use crate::format;

/// What becomes of a message.
#[derive(Debug, PartialEq, Clone)]
pub enum Route {
    /// It is pushed into the session, as this kind of event.
    Push {
        kind: &'static str,
        wants_reply: bool,
    },
    /// It is kept for the next digest.
    Digest,
}

/// The conversations the account is in, what each bot has been allowed of
/// late, and where each person last wrote to it directly.
pub struct Router {
    cfg: Arc<Config>,
    engaged_until: HashMap<String, Instant>,
    bot_mentions: HashMap<String, VecDeque<Instant>>,
    /// peer -> the direct room they last wrote in
    last_dm: HashMap<String, String>,
}

impl Router {
    pub fn new(cfg: Arc<Config>) -> Router {
        Router {
            cfg,
            engaged_until: HashMap::new(),
            bot_mentions: HashMap::new(),
            last_dm: HashMap::new(),
        }
    }

    /// Addressed by name, not just an @room/@here broadcast. An explicit
    /// @name: a bare name in passing is heard but not treated as a question
    /// waiting on an answer.
    fn named_me(&self, me: &str, msg: &Message, mentions: &Mentions) -> bool {
        mentions.user_ids.iter().any(|u| u == me) || format::names(&msg.body, &self.cfg.nick, false)
    }

    /// From a human a bare name counts; from a bot only @name does, so a
    /// bot's report that has the name as a word in it doesn't summon anyone.
    fn mentions_me(&self, me: &str, msg: &Message, mentions: &Mentions, human: bool) -> bool {
        mentions.user_ids.iter().any(|u| u == me)
            || mentions.room
            || format::names(&msg.body, &self.cfg.nick, human)
            || format::broadcast(&msg.body)
    }

    /// Whether a message of a bot is pushed, which uses up one of the pushes
    /// that bot is allowed in a while. Each bot has its own count, which
    /// nobody else's messages touch.
    fn bot_allowed(&mut self, sender: &str) -> bool {
        let window = Duration::from_secs(self.cfg.bot_window);
        let seen = self.bot_mentions.entry(sender.to_string()).or_default();
        let now = Instant::now();
        while seen
            .front()
            .is_some_and(|t| now.duration_since(*t) > window)
        {
            seen.pop_front();
        }
        if seen.len() >= self.cfg.bot_mentions {
            return false;
        }
        seen.push_back(now);
        true
    }

    /// What becomes of a message of somebody else.
    ///
    /// A human's is always pushed if it is direct, addresses the account, or
    /// is part of a conversation; so is a bot's (any other account's), as long
    /// as that bot has pushes left; what it sends beyond those is kept for the digest.
    /// With a role that names its bots, those are pushed without a limit, and
    /// what any other bot addresses to the account goes to the digest. What
    /// addresses nobody goes to the digest.
    pub fn route(
        &mut self,
        me: &str,
        room_id: &str,
        sender: &str,
        direct: bool,
        msg: &Message,
    ) -> Route {
        let human = self.cfg.is_human(sender);
        let (kind, wants_reply) = if direct {
            self.last_dm.insert(sender.to_string(), room_id.to_string());
            ("direct", human)
        } else {
            let mentions = msg.mentions();
            if self.mentions_me(me, msg, &mentions, human) {
                // The "busy" note is not for broadcasts or bots.
                ("mention", human && self.named_me(me, msg, &mentions))
            } else if self.engaged(room_id) {
                ("conversation", false)
            } else {
                return Route::Digest;
            }
        };
        if !human {
            let cfg = self.cfg.clone();
            match &cfg.bots {
                Some(bots) if bots.iter().any(|b| b == bare(sender)) => {}
                Some(_) => return Route::Digest,
                None if self.bot_allowed(sender) => {}
                // Over its allowance: kept for the digest. Nothing is lost.
                None => return Route::Digest,
            }
        }
        // Being addressed starts a conversation, and a human keeps one going.
        if kind == "mention" || (kind == "conversation" && human) {
            self.engage(room_id);
        }
        Route::Push { kind, wants_reply }
    }

    /// A conversation in the room starts, or goes on, from now.
    pub fn engage(&mut self, room_id: &str) {
        // The setting is at most MAX_SECONDS; and should a clock not hold the
        // sum all the same, the conversation is as long as it can hold.
        let now = Instant::now();
        let until = now
            .checked_add(Duration::from_secs(self.cfg.engaged.max(0) as u64))
            .unwrap_or(now + Duration::from_secs(86400));
        self.engaged_until.insert(room_id.to_string(), until);
    }

    /// Whether the account is in a conversation in the room.
    pub fn engaged(&self, room_id: &str) -> bool {
        self.engaged_until
            .get(room_id)
            .is_some_and(|until| Instant::now() < *until)
    }

    /// The direct room a person last wrote to the account in.
    pub fn last_dm(&self, peer: &str) -> Option<&str> {
        self.last_dm.get(peer).map(String::as_str)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;

    /// A config of a homeserver "s", with the human ann and an account "me".
    pub fn config(env: &[(&str, &str)]) -> Arc<Config> {
        let text = r#"
            homeserver.server_name = "s"
            people.humans = ["ann"]
            bridge.bot_mentions = 2
            roles.keeper.bots = ["bot"]
        "#;
        let env = |name: &str| match name {
            "CLAUDE_MATRIX_NICK" => Some("me".to_string()),
            name => env
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.to_string()),
        };
        Arc::new(Config::from(text, &env).unwrap())
    }

    fn router(env: &[(&str, &str)]) -> Router {
        Router::new(config(env))
    }

    fn said(body: &str) -> Message {
        Message::read(&json!({"msgtype": "m.text", "body": body})).unwrap()
    }

    const ME: &str = "@me:s";

    fn push(kind: &'static str, wants_reply: bool) -> Route {
        Route::Push { kind, wants_reply }
    }

    #[test]
    fn a_conversation_of_any_length() {
        for engaged in [i64::MAX, crate::config::MAX_SECONDS, 0, -1, i64::MIN] {
            let mut r = router(&[("CLAUDE_MATRIX_ENGAGED", &engaged.to_string())]);
            r.engage("!a");
            assert_eq!(r.engaged("!a"), engaged > 0, "{engaged}");
        }
    }

    #[test]
    fn where_each_last_wrote_directly() {
        let mut r = router(&[]);
        assert_eq!(r.last_dm("@ann:s"), None);
        r.route(ME, "!dm1", "@ann:s", true, &said("hi"));
        r.route(ME, "!dm2", "@ann:s", true, &said("hi"));
        r.route(ME, "!a", "@ann:s", false, &said("@me hi"));
        assert_eq!(r.last_dm("@ann:s"), Some("!dm2"));
        // A direct message is no conversation in a room.
        assert!(!r.engaged("!dm2") && r.engaged("!a"));
    }

    #[test]
    fn humans_are_always_heard() {
        let mut b = router(&[]);
        for _ in 0..10 {
            assert_eq!(
                b.route(ME, "!dm", "@ann:s", true, &said("hi")),
                push("direct", true)
            );
            assert_eq!(
                b.route(ME, "!a", "@ann:s", false, &said("me: hi")),
                push("mention", false)
            );
            assert_eq!(
                b.route(ME, "!a", "@ann:s", false, &said("@me hi")),
                push("mention", true)
            );
            assert_eq!(
                b.route(ME, "!a", "@ann:s", false, &said("and so on")),
                push("conversation", false)
            );
        }
        assert_eq!(
            b.route(ME, "!b", "@ann:s", false, &said("to nobody")),
            Route::Digest
        );
        assert_eq!(
            b.route(ME, "!b", "@ann:s", false, &said("@room hi")),
            push("mention", false)
        );
    }

    #[test]
    fn a_bot_is_heard_a_few_times_and_then_in_the_digest() {
        let mut b = router(&[]);
        // Direct messages: beyond its pushes they are kept for the digest.
        assert_eq!(
            b.route(ME, "!dm", "@bot:s", true, &said("1")),
            push("direct", false)
        );
        assert_eq!(
            b.route(ME, "!dm", "@bot:s", true, &said("2")),
            push("direct", false)
        );
        assert_eq!(
            b.route(ME, "!dm", "@bot:s", true, &said("3")),
            Route::Digest
        );
        // So is what else it addresses to the account.
        assert_eq!(
            b.route(ME, "!a", "@bot:s", false, &said("@me 4")),
            Route::Digest
        );
        assert!(
            !b.engaged("!a"),
            "what is kept for the digest starts no conversation"
        );
        // What it addresses to nobody is for the digest, as anybody's.
        assert_eq!(
            b.route(ME, "!a", "@bot:s", false, &said("me is only named")),
            Route::Digest
        );
        // Each bot has its own count, and a human's messages are in none.
        assert_eq!(
            b.route(ME, "!a", "@other:s", false, &said("@me 1")),
            push("mention", false)
        );
        assert_eq!(
            b.route(ME, "!a", "@other:s", false, &said("part of it, 2")),
            push("conversation", false)
        );
        assert_eq!(
            b.route(ME, "!a", "@other:s", false, &said("part of it, 3")),
            Route::Digest
        );
        assert_eq!(
            b.route(ME, "!a", "@bot:s", false, &said("part of it")),
            Route::Digest
        );
        assert_eq!(
            b.route(ME, "!dm2", "@ann:s", true, &said("hi")),
            push("direct", true)
        );
        assert_eq!(
            b.route(ME, "!a", "@ann:s", false, &said("part of it")),
            push("conversation", false)
        );
    }

    #[test]
    fn a_role_names_the_bots_it_hears() {
        let mut b = router(&[("CLAUDE_MATRIX_ROLE", "keeper")]);
        for _ in 0..10 {
            assert_eq!(
                b.route(ME, "!a", "@bot:s", false, &said("@me hi")),
                push("mention", false)
            );
        }
        assert_eq!(
            b.route(ME, "!a", "@other:s", false, &said("@me hi")),
            Route::Digest
        );
        assert_eq!(
            b.route(ME, "!dm", "@other:s", true, &said("hi")),
            Route::Digest
        );
        let mut b = router(&[
            ("CLAUDE_MATRIX_ROLE", "keeper"),
            ("CLAUDE_MATRIX_BOTS", "other"),
        ]);
        assert_eq!(
            b.route(ME, "!a", "@bot:s", false, &said("@me hi")),
            Route::Digest
        );
        assert_eq!(
            b.route(ME, "!a", "@other:s", false, &said("@me hi")),
            push("mention", false)
        );
    }

    #[test]
    fn an_event_that_says_wrongly_whom_it_mentions() {
        // It is read for its text: a human's message is not lost over it.
        let mut b = router(&[]);
        for wrong in [
            json!(5),
            json!(null),
            json!({"user_ids": ME}),
            json!({"user_ids": 5}),
        ] {
            let named = Message::read(&json!({"body": "me: hi", "m.mentions": wrong})).unwrap();
            assert_eq!(
                b.route(ME, "!a", "@ann:s", false, &named),
                push("mention", false),
                "{wrong}"
            );
            let unnamed = Message::read(&json!({"body": "hi", "m.mentions": wrong})).unwrap();
            assert_eq!(
                b.route(ME, "!b", "@ann:s", false, &unnamed),
                Route::Digest,
                "{wrong}"
            );
            assert_eq!(
                b.route(ME, "!dm", "@ann:s", true, &unnamed),
                push("direct", true)
            );
        }
    }

    /// Humans and the accounts that are none (another agent's, a service's),
    /// under and over the allowance (two here).
    #[test]
    fn the_three_kinds_of_account() {
        let mut b = router(&[]);
        for (sender, human, over) in [
            ("@ann:s", true, None),
            ("@agent:s", false, Some(Route::Digest)),
            ("@bot:s", false, Some(Route::Digest)),
        ] {
            let room = format!("!room-{sender}");
            let dm = format!("!dm-{sender}");
            // Under it, all three are pushed.
            assert_eq!(
                b.route(ME, &room, sender, false, &said("@me 1")),
                push("mention", human)
            );
            assert_eq!(
                b.route(ME, &dm, sender, true, &said("2")),
                push("direct", human)
            );
            // Over it, a human still is; another account's goes to the digest:
            // what it addresses to the account, says to it directly, or adds to a conversation.
            for n in 0..3 {
                let wanted = |kind, wants_reply| over.clone().unwrap_or(push(kind, wants_reply));
                assert_eq!(
                    b.route(ME, &room, sender, false, &said("@me 3")),
                    wanted("mention", human),
                    "{sender} {n}"
                );
                assert_eq!(
                    b.route(ME, &dm, sender, true, &said("4")),
                    wanted("direct", human),
                    "{sender} {n}"
                );
                assert_eq!(
                    b.route(ME, &room, sender, false, &said("5")),
                    wanted("conversation", false),
                    "{sender} {n}"
                );
            }
        }
        // One account's count is not another's.
        assert_eq!(
            b.route(ME, "!a", "@agent2:s", false, &said("@me")),
            push("mention", false)
        );
        // What addresses nobody, where no conversation is, is for the digest from all.
        for sender in ["@ann:s", "@agent:s", "@bot:s"] {
            assert_eq!(
                b.route(ME, "!quiet", sender, false, &said("to nobody")),
                Route::Digest
            );
        }
    }

    #[test]
    fn other_accounts_in_a_role_with_bots() {
        // The role says which accounts it hears.
        let mut b = router(&[("CLAUDE_MATRIX_ROLE", "keeper")]);
        for _ in 0..5 {
            assert_eq!(
                b.route(ME, "!a", "@agent:s", false, &said("@me")),
                Route::Digest
            );
            assert_eq!(
                b.route(ME, "!a", "@bot:s", false, &said("@me")),
                push("mention", false)
            );
        }
        let mut b = router(&[
            ("CLAUDE_MATRIX_ROLE", "keeper"),
            ("CLAUDE_MATRIX_BOTS", "agent"),
        ]);
        for _ in 0..5 {
            assert_eq!(
                b.route(ME, "!a", "@agent:s", false, &said("@me")),
                push("mention", false)
            );
            assert_eq!(
                b.route(ME, "!a", "@bot:s", false, &said("@me")),
                Route::Digest
            );
        }
    }
}
