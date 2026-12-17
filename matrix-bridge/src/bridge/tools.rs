//! The session's tools: `reply`, `post_image`, `room_history` and `rooms`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::Bridge;
use super::record::HISTORY;
use crate::config::expand;
use crate::error::Error;
use crate::events::truthy;
use crate::matrix::Client;

/// A tool's argument as text.
fn text_of(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// `room_history`'s limit: 50 if none is given, and from one to all it keeps.
fn history_limit(value: Option<&Value>) -> Result<usize, Error> {
    let limit = match value {
        Some(v) if truthy(v) => match v {
            Value::Number(n) => n.as_f64().unwrap_or(50.0) as i64,
            Value::String(s) => s
                .trim()
                .parse()
                .map_err(|_| Error::Other(format!("not a number: {s}")))?,
            Value::Bool(_) => 1,
            other => return Err(Error::Other(format!("not a number: {other}"))),
        },
        _ => 50,
    };
    Ok(limit.clamp(1, HISTORY as i64) as usize)
}

impl Bridge {
    fn client(&self) -> Result<Arc<Client>, Error> {
        self.st()
            .client
            .clone()
            .ok_or_else(|| Error::Other("not connected to the homeserver".into()))
    }

    /// chat_id ("#room", a name, a room id) -> the room to post to.
    async fn target_room(&self, chat_id: &str) -> Result<String, Error> {
        let chat_id = chat_id.trim();
        let client = self.client()?;
        if !chat_id.starts_with(['#', '!']) {
            let peer = self.cfg.user_id(chat_id);
            if !self.cfg.is_human(&peer) {
                let mut names = self.cfg.human_names();
                names.sort();
                return Err(Error::Other(format!(
                    "direct messages only go to {}",
                    names.join(", ")
                )));
            }
            {
                let st = self.st();
                if let Some(room) = st.router.last_dm(&peer).filter(|r| st.joined.contains(*r)) {
                    return Ok(room.to_string());
                }
                if let Some((room, _)) = st.rooms.direct.iter().find(|(_, p)| **p == peer) {
                    return Ok(room.clone());
                }
            }
            let room = client.dm_room(&peer).await?;
            let mut st = self.st();
            st.rooms.set_direct(&room, &peer);
            st.joined.insert(room.clone());
            return Ok(room);
        }
        let known = self.st().rooms.by_label(chat_id).map(String::from);
        let room = match known {
            Some(room) => room,
            None if chat_id.starts_with('!') => chat_id.to_string(),
            None => client.resolve(&self.cfg.full_alias(chat_id)).await?,
        };
        if !self.st().joined.contains(&room) {
            return Err(Error::Other(format!("you're not in {chat_id}")));
        }
        Ok(room)
    }

    /// Waits until the rooms are known, at the start or after the server was away.
    async fn wait_ready(&self) -> Result<(), Error> {
        let mut ready = self.ready.subscribe();
        match tokio::time::timeout(Duration::from_secs(30), ready.wait_for(|r| *r)).await {
            Ok(Ok(_)) => Ok(()),
            _ => Err(Error::Other("not connected to the homeserver".into())),
        }
    }

    /// A post answers whoever was waiting: no "busy" note is due any more,
    /// and the conversation in the room goes on.
    fn before_send(&self, room_id: &str) {
        let mut st = self.st();
        st.ack.answered();
        if !st.rooms.direct.contains_key(room_id) {
            st.router.engage(room_id);
        }
    }

    pub async fn call_tool(&self, name: &str, args: &Value) -> Result<String, Error> {
        let chat_id = || match args.get("chat_id") {
            Some(v) if truthy(v) => text_of(Some(v)),
            _ => self.cfg.default_room.clone(),
        };
        match name {
            "reply" => {
                self.wait_ready().await?;
                let room = self.target_room(&chat_id()).await?;
                self.before_send(&room);
                let text = text_of(args.get("text"));
                let client = self.client()?;
                client.send_text(&self.cfg, &room, &text, &[]).await?;
                self.record(&room, &client.me, &text, None);
                Ok(format!("sent to {}", self.room_name(&room)))
            }
            "post_image" => {
                self.wait_ready().await?;
                let room = self.target_room(&chat_id()).await?;
                let path = match args.get("path") {
                    Some(p) if !p.is_null() => expand(&text_of(Some(p))),
                    _ => return Err(Error::Other("no path".into())),
                };
                self.before_send(&room);
                let client = self.client()?;
                client
                    .send_image(&room, &path, &text_of(args.get("caption")))
                    .await?;
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.record(&room, &client.me, &format!("[image {name}]"), None);
                Ok(format!("posted {name} to {}", self.room_name(&room)))
            }
            "room_history" => {
                let limit = history_limit(args.get("limit"))?;
                let want = args
                    .get("chat_id")
                    .filter(|v| truthy(v))
                    .map(|v| text_of(Some(v)));
                Ok(self.st().record.history(limit, want.as_deref()))
            }
            "rooms" => {
                let st = self.st();
                let mut names: Vec<String> = st.joined.iter().map(|r| st.rooms.name(r)).collect();
                names.sort();
                Ok(if names.is_empty() {
                    "(none)".into()
                } else {
                    names.join("\n")
                })
            }
            other => Err(Error::Other(format!("unknown tool: {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn arguments_as_text() {
        assert_eq!(text_of(None), "");
        assert_eq!(text_of(Some(&Value::Null)), "");
        assert_eq!(text_of(Some(&json!("hi"))), "hi");
        assert_eq!(text_of(Some(&json!(5))), "5");
        assert_eq!(text_of(Some(&json!({"a": 1}))), r#"{"a":1}"#);
    }

    #[test]
    fn how_much_history() {
        assert_eq!(history_limit(None).unwrap(), 50);
        assert_eq!(history_limit(Some(&json!(null))).unwrap(), 50);
        assert_eq!(history_limit(Some(&json!(0))).unwrap(), 50);
        assert_eq!(history_limit(Some(&json!(""))).unwrap(), 50);
        assert_eq!(history_limit(Some(&json!(7))).unwrap(), 7);
        assert_eq!(history_limit(Some(&json!(" 7 "))).unwrap(), 7);
        assert_eq!(history_limit(Some(&json!(true))).unwrap(), 1);
        assert_eq!(history_limit(Some(&json!(-3))).unwrap(), 1);
        assert_eq!(history_limit(Some(&json!(1e9))).unwrap(), HISTORY);
        assert!(history_limit(Some(&json!("x"))).is_err());
        assert!(history_limit(Some(&json!([1]))).is_err());
    }

    #[tokio::test]
    async fn the_tools_without_a_homeserver() {
        let b = Bridge::new(super::super::router::tests::config(&[]), false);
        assert_eq!(b.call_tool("rooms", &json!({})).await.unwrap(), "(none)");
        assert_eq!(
            b.call_tool("room_history", &json!({})).await.unwrap(),
            "(nothing yet)"
        );
        assert_eq!(
            b.call_tool("nonsense", &json!({}))
                .await
                .unwrap_err()
                .to_string(),
            "unknown tool: nonsense"
        );
    }
}
