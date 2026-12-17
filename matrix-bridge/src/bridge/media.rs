//! Images and files others post: saved where the config says, and shown to
//! the session as a line that says where, or why not.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::Value;

use crate::config::Config;
use crate::error::Error;
use crate::events::Message;
use crate::matrix::Client;

/// The text to show for an image or file (`kind`), which it saves if it can.
pub async fn save(client: &Client, cfg: &Config, kind: &str, msg: &Message) -> String {
    let (name, caption) = file_name(msg);
    let saved: Result<PathBuf, Error> = async {
        let url = msg.url.as_ref().unwrap_or(&Value::Null);
        let (server, media_id) = media_address(url)?;
        let data = client.download(&server, &media_id, cfg.max_media).await?;
        let path = cfg.media.join(format!("{media_id}-{name}"));
        write_file(&path, &data).map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
        Ok(path)
    }
    .await;
    shown(kind, &name, caption, saved)
}

/// The name to save a file under, and its caption: the body, unless that is
/// the name. The name is part of a path and of a line of text: no character
/// in it may end either.
fn file_name(msg: &Message) -> (String, &str) {
    let body = msg.body.as_str();
    let name = msg
        .filename
        .as_deref()
        .filter(|n| !n.is_empty())
        .unwrap_or(body);
    let name: String = base_name(name)
        .chars()
        .take(100)
        .map(|c| if c.is_control() { '_' } else { c })
        .collect();
    let name = if name.is_empty() {
        "file".to_string()
    } else {
        name
    };
    let caption = if body != name { body } else { "" };
    (name, caption)
}

/// What the session is shown of a file. One that was not saved still counts,
/// as it may mention someone.
fn shown(kind: &str, name: &str, caption: &str, saved: Result<PathBuf, Error>) -> String {
    match saved {
        Ok(path) => format!("[{kind} saved to {}] {caption}", path.display()),
        Err(e) => format!("[{kind} {name}: not saved: {e}] {caption}"),
    }
    .trim()
    .to_string()
}

/// A media address: a server name, then an id which is safe as a file name.
fn media_address(url: &Value) -> Result<(String, String), Error> {
    static MXC: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
        fancy_regex::Regex::new(r"^mxc://([A-Za-z0-9.:\[\]-]+)/([A-Za-z0-9_-]+)\z")
            .expect("a pattern")
    });
    let found = url.as_str().and_then(|u| MXC.captures(u).ok().flatten());
    match found {
        Some(c) => Ok((c[1].to_string(), c[2].to_string())),
        None => {
            let shown = match url {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let shown: String = shown.chars().take(80).collect();
            Err(Error::Other(format!("not a media address: '{shown}'")))
        }
    }
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn write_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn media_addresses() {
        let ok = media_address(&json!("mxc://a.b:8448/Ab_-9")).unwrap();
        assert_eq!(ok, ("a.b:8448".to_string(), "Ab_-9".to_string()));
        for bad in [
            json!("mxc://x"),
            json!("mxc://a.b/../../x"),
            json!(5),
            json!("mxc://a/b\n"),
            json!(null),
        ] {
            assert!(media_address(&bad).is_err(), "{bad}");
        }
        assert_eq!(
            media_address(&json!("mxc://x")).unwrap_err().to_string(),
            "not a media address: 'mxc://x'"
        );
    }

    fn message(content: Value) -> Message {
        Message::read(&content).unwrap()
    }

    #[test]
    fn the_names_files_are_saved_under() {
        // The file's own name, with the body as its caption.
        let m = message(json!({"msgtype": "m.file", "body": "look", "filename": "../a/b.png"}));
        assert_eq!(file_name(&m), ("b.png".to_string(), "look"));
        // No name: the body is the name, and no caption.
        let m = message(json!({"msgtype": "m.image", "body": "dir/shot.png"}));
        assert_eq!(file_name(&m), ("shot.png".to_string(), "dir/shot.png"));
        let m = message(json!({"msgtype": "m.image", "body": "shot.png"}));
        assert_eq!(file_name(&m), ("shot.png".to_string(), ""));
        // Nothing to go by.
        let m = message(json!({"msgtype": "m.image", "body": "", "filename": ""}));
        assert_eq!(file_name(&m), ("file".to_string(), ""));
        // No character that ends a line or a path, and not too long.
        let m = message(json!({"msgtype": "m.file", "body": "x", "filename": "a\nb\u{85}c"}));
        assert_eq!(file_name(&m).0, "a_b_c");
        let long = "n".repeat(300);
        let m = message(json!({"msgtype": "m.file", "body": "x", "filename": long}));
        assert_eq!(file_name(&m).0.chars().count(), 100);
    }

    #[test]
    fn what_the_session_is_shown() {
        let saved = shown("image", "a.png", "look", Ok(PathBuf::from("/m/id-a.png")));
        assert_eq!(saved, "[image saved to /m/id-a.png] look");
        let not = shown("file", "a.txt", "", Err(Error::Other("too big".into())));
        assert_eq!(not, "[file a.txt: not saved: too big]");
    }
}
