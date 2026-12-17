use std::fmt;

use serde_json::Value;

#[derive(Debug)]
pub enum Error {
    /// The homeserver answered with an error.
    Matrix { status: u16, body: Value },
    /// The homeserver couldn't be reached, or a file couldn't be read or written.
    Io(String),
    /// Something that isn't made as it should be.
    Other(String),
    /// An answer of the homeserver to a sync that can't be read at all.
    Unreadable(String),
    /// An answer to a sync that is longer than is taken in: less can be asked for.
    TooLong(String),
    /// The session's end of stdout is closed: nothing more can be delivered.
    Gone,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Matrix { status, body } => {
                let code = body.get("errcode").and_then(Value::as_str).unwrap_or("");
                match body.get("error").and_then(Value::as_str) {
                    Some(error) => write!(f, "{status}: {code} {error}"),
                    None => write!(f, "{status}: {code} {body}"),
                }
            }
            Error::Io(text) | Error::Other(text) => f.write_str(text),
            Error::Unreadable(text) => write!(f, "a sync that can't be read: {text}"),
            Error::TooLong(text) => write!(f, "a sync that is too long: {text}"),
            Error::Gone => f.write_str("the session has gone"),
        }
    }
}

impl Error {
    /// The homeserver doesn't know the account's token (any more).
    pub fn is_unknown_token(&self) -> bool {
        matches!(self, Error::Matrix { status: 401, body }
            if body.get("errcode").and_then(Value::as_str) == Some("M_UNKNOWN_TOKEN"))
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        // Its own text leaves out why; the chain of sources says.
        let mut text = e.to_string();
        let mut source = std::error::Error::source(&e);
        while let Some(s) = source {
            text.push_str(&format!(": {s}"));
            source = s.source();
        }
        Error::Io(text)
    }
}

pub fn log_err(text: impl fmt::Display) {
    eprintln!("{}: {text}", crate::config::APP);
}
