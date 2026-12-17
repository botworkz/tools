//! Settings: a TOML file, with the environment variables on top of it.
//!
//! Nothing about one deployment is written in the program: the homeserver,
//! the rooms, who the people are and what the session is told all come from
//! the file. See `config.example.toml`.

use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::Error;

/// The program's name: in its paths, its socket and what it logs.
pub const APP: &str = "claude-matrix";

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct File {
    homeserver: Homeserver,
    paths: Paths,
    people: People,
    bridge: BridgeSettings,
    rooms: Vec<Room>,
    session: Session,
    roles: BTreeMap<String, Role>,
    tools: BTreeMap<String, Tool>,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Homeserver {
    url: String,
    server_name: String,
    registration_tokens: Option<String>,
    max_body: u64,
}

impl Default for Homeserver {
    fn default() -> Self {
        Homeserver {
            url: String::new(),
            server_name: String::new(),
            registration_tokens: None,
            max_body: 64 * 1024 * 1024,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Session {
    /// What the session is told about the chat.
    instructions: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Paths {
    credentials: Option<String>,
    media: Option<String>,
    state: Option<String>,
    log: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct People {
    /// The user: the person the session works for.
    user: Option<String>,
    /// Accounts whose messages count as a person's: the user is always one.
    humans: Vec<String>,
    /// Once the other agents' accounts. It says nothing any more: a file
    /// that still has it is read, and told so.
    agents: Option<toml::Value>,
    /// The account `log` follows the rooms as.
    log_account: Option<String>,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct BridgeSettings {
    server_name: String,
    default_room: String,
    digest: i64,
    engaged: i64,
    ack: i64,
    late: i64,
    backlog: u32,
    new_room: usize,
    bot_mentions: usize,
    bot_window: u64,
    max_media: u64,
    max_push: usize,
    max_line: usize,
    recheck: i64,
}

impl Default for BridgeSettings {
    fn default() -> Self {
        Self {
            server_name: APP.into(),
            default_room: String::new(),
            digest: 900,
            engaged: 600,
            ack: 60,
            late: 120,
            backlog: 100,
            new_room: 10,
            bot_mentions: 4,
            bot_window: 600,
            max_media: 20 * 1024 * 1024,
            max_push: 64 * 1024,
            max_line: 1024 * 1024,
            recheck: 60,
        }
    }
}

/// A room `setup` makes.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Room {
    pub alias: String,
    pub name: Option<String>,
    #[serde(default)]
    pub topic: String,
    #[serde(default)]
    pub invite_only: bool,
    /// The bridge joins it at each start.
    #[serde(default)]
    pub autojoin: bool,
}

/// What `CLAUDE_MATRIX_ROLE` can name.
#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Role {
    pub instructions: Option<String>,
    /// With this, only these accounts' messages are pushed besides the
    /// humans', and without a limit. Without it every other account's are,
    /// a few at a time.
    pub bots: Option<Vec<String>>,
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Tool {
    pub description: Option<String>,
    /// Descriptions of its parameters.
    pub params: BTreeMap<String, String>,
}

#[derive(Debug)]
pub struct Config {
    pub url: String,
    pub server_name: String,
    /// The account's name, without the server.
    pub nick: String,
    pub account: Option<String>,
    pub log_account: Option<String>,
    pub credentials: PathBuf,
    pub registration_tokens: PathBuf,
    pub media: PathBuf,
    pub state: PathBuf,
    pub log: PathBuf,
    pub runtime: PathBuf,
    pub user: Option<String>,
    /// Full user ids, in the order they were given.
    pub humans: Vec<String>,
    /// What is to be said on stderr about what was given.
    pub warnings: Vec<String>,
    /// Set when the role names the only bots it hears.
    pub bots: Option<Vec<String>>,
    pub mcp_name: String,
    pub default_room: String,
    pub rooms: Vec<Room>,
    pub digest: i64,
    pub engaged: i64,
    pub ack: i64,
    pub late: i64,
    pub backlog: u32,
    /// How many of a room's messages someone invited to it is given.
    pub new_room: usize,
    pub bot_mentions: usize,
    pub bot_window: u64,
    /// The most bytes of an image or file that are fetched and saved.
    pub max_media: u64,
    /// The most bytes of text pushed into the session as one event.
    pub max_push: usize,
    /// Every so many seconds each room's history is compared with what the
    /// syncs gave: nought and it never is.
    pub recheck: i64,
    /// The most bytes of one line (one request) from the session.
    pub max_line: usize,
    /// The most bytes of an answer of the homeserver that is no media.
    pub max_body: u64,
    pub instructions: String,
    pub tools: BTreeMap<String, Tool>,
}

fn expand_in(home: &Path, path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if path == "~" => home.to_path_buf(),
        None => PathBuf::from(path),
    }
}

/// A path with `~` for the home directory.
pub fn expand(path: &str) -> PathBuf {
    expand_in(Path::new(&env::var_os("HOME").unwrap_or_default()), path)
}

/// The longest time a setting in seconds can be: ten years. A longer one is
/// taken for this, so that no reckoning with it can go over what a clock holds.
pub const MAX_SECONDS: i64 = 10 * 365 * 86400;

/// The least `max_body` and `max_line` can be.
pub const MIN_SIZE: u64 = 1024;

/// The environment: a variable's value, if it is set.
type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

impl Config {
    /// The settings of the config file, if there is one, and the environment.
    pub fn load() -> Result<Config, Error> {
        let env = |name: &str| env::var(name).ok();
        let home = PathBuf::from(env("HOME").unwrap_or_default());
        let path = match env("CLAUDE_MATRIX_CONFIG").filter(|p| !p.is_empty()) {
            Some(path) => Some(expand_in(&home, &path)),
            None => [
                home.join(".config").join(APP).join("config.toml"),
                Path::new("/etc").join(APP).join("config.toml"),
            ]
            .into_iter()
            .find(|p| p.exists()),
        };
        let cfg = Config::read(path.as_deref(), &env)?;
        for warning in &cfg.warnings {
            crate::error::log_err(warning);
        }
        Ok(cfg)
    }

    /// The settings of a file, or of none, with the environment's on top. What
    /// there is to say about them is in `warnings`, with or without a file.
    pub fn read(path: Option<&Path>, env: Env) -> Result<Config, Error> {
        let Some(path) = path else {
            return Config::from("", env);
        };
        let named = |e: Error| Error::Other(format!("{}: {e}", path.display()));
        let text = std::fs::read_to_string(path).map_err(|e| named(e.into()))?;
        let mut cfg = Config::from(&text, env).map_err(named)?;
        for warning in &mut cfg.warnings {
            *warning = format!("{}: {warning}", path.display());
        }
        Ok(cfg)
    }

    /// The settings of a config file's text, with the environment's on top.
    pub fn from(text: &str, env: Env) -> Result<Config, Error> {
        let file: File = toml::from_str(text).map_err(|e| Error::Other(e.to_string()))?;
        // A variable that is set to nothing says nothing, but for the lists of names.
        let var = |name: &str| env(name).filter(|v| !v.is_empty());
        // No time is longer than can be reckoned with: see MAX_SECONDS.
        let seconds = |name: &str, default: i64| match env(name) {
            Some(v) => v
                .trim()
                .parse::<i64>()
                .map(|n| n.min(MAX_SECONDS))
                .map_err(|_| Error::Other(format!("{name} is not a number: {v:?}"))),
            None => Ok(default.min(MAX_SECONDS)),
        };
        // Less than this and nothing works: no answer of a server is read,
        // and no request of the session.
        let max_body = file.homeserver.max_body;
        for (name, value) in [
            ("homeserver.max_body", max_body),
            ("bridge.max_line", file.bridge.max_line as u64),
        ] {
            if value < MIN_SIZE {
                return Err(Error::Other(format!(
                    "{name} is {value}: it can't be less than {MIN_SIZE} bytes"
                )));
            }
        }
        let home = PathBuf::from(env("HOME").unwrap_or_default());
        let server_name = var("CLAUDE_MATRIX_SERVER").unwrap_or(file.homeserver.server_name);
        let url = var("CLAUDE_MATRIX_URL").unwrap_or(file.homeserver.url);
        let nick = var("CLAUDE_MATRIX_NICK")
            .or_else(|| var("CLAUDE_IRC_NICK"))
            .unwrap_or_default();
        let full = |name: &str| format!("@{name}:{server_name}");
        let humans: Vec<String> = match env("CLAUDE_MATRIX_HUMANS") {
            Some(names) => names.split_whitespace().map(full).collect(),
            None => {
                let mut names: Vec<&String> = file.people.humans.iter().collect();
                if let Some(user) = &file.people.user
                    && !names.contains(&user)
                {
                    names.insert(0, user);
                }
                names.into_iter().map(|n| full(n)).collect()
            }
        };
        // A role is named by the environment. The file may say what it is; the
        // bots it hears may also come from the environment alone.
        let mut warnings = Vec::new();
        if file.people.agents.is_some() {
            warnings.push(
                "people.agents is not a setting any more, and is ignored: every account that is \
                 no human's is heard alike"
                    .into(),
            );
        }
        let named = var("CLAUDE_MATRIX_ROLE");
        let role = named.as_ref().and_then(|r| file.roles.get(r).cloned());
        let listed = env("CLAUDE_MATRIX_BOTS").map(|names| {
            names
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>()
        });
        let bots = match (&named, &role, listed) {
            (Some(_), _, Some(listed)) => Some(listed),
            (Some(_), Some(role), None) => role.bots.clone(),
            (Some(name), None, None) => {
                warnings.push(format!(
                    "CLAUDE_MATRIX_ROLE is {name:?}, but the config has no [roles.{name}] and \
                     CLAUDE_MATRIX_BOTS is not set: running without a role"
                ));
                None
            }
            (None, _, Some(_)) => {
                warnings.push(
                    "CLAUDE_MATRIX_BOTS is set without CLAUDE_MATRIX_ROLE: it is not used".into(),
                );
                None
            }
            (None, _, None) => None,
        };
        let b = file.bridge;
        let engaged = seconds("CLAUDE_MATRIX_ENGAGED", b.engaged)?;
        let ack = seconds("CLAUDE_MATRIX_ACK", b.ack)?;
        let user = file.people.user;
        let template = role
            .and_then(|r| r.instructions)
            .or(file.session.instructions)
            .unwrap_or_default();
        let instructions = template
            .replace("{nick}", &nick)
            .replace("{user}", user.as_deref().unwrap_or(""))
            .replace("{default_room}", &b.default_room)
            .replace("{engaged_minutes}", &engaged.div_euclid(60).to_string())
            .replace("{ack_seconds}", &ack.to_string());
        let path = |given: Option<String>, default: PathBuf| match given {
            Some(p) => expand_in(&home, &p),
            None => default,
        };
        Ok(Config {
            url: url.trim_end_matches('/').to_string(),
            account: var("CLAUDE_MATRIX_ACCOUNT"),
            log_account: file.people.log_account,
            credentials: match var("CLAUDE_MATRIX_CONF") {
                Some(p) => expand_in(&home, &p),
                None => path(file.paths.credentials, home.join(".config").join(APP)),
            },
            registration_tokens: path(file.homeserver.registration_tokens, PathBuf::new()),
            media: path(
                file.paths.media,
                home.join(".cache").join(APP).join("media"),
            ),
            state: path(file.paths.state, home.join(".local/state").join(APP)),
            log: path(
                file.paths.log,
                home.join(".local/state").join(APP).join("matrix.log"),
            ),
            runtime: match var("XDG_RUNTIME_DIR") {
                Some(p) => PathBuf::from(p),
                None => home.join(".cache"),
            },
            user,
            humans,
            warnings,
            bots,
            mcp_name: b.server_name,
            default_room: b.default_room,
            rooms: file.rooms,
            digest: seconds("CLAUDE_MATRIX_DIGEST", b.digest)?,
            engaged,
            ack,
            late: seconds("CLAUDE_MATRIX_LATE", b.late)?,
            backlog: b.backlog,
            new_room: b.new_room,
            bot_mentions: b.bot_mentions,
            bot_window: b.bot_window.min(MAX_SECONDS as u64),
            max_media: b.max_media,
            max_push: b.max_push,
            recheck: seconds("CLAUDE_MATRIX_RECHECK", b.recheck)?,
            max_line: b.max_line,
            max_body,
            instructions,
            tools: file.tools,
            server_name,
            nick,
        })
    }

    /// What the homeserver is needed for can't be done without one.
    pub fn need_server(&self) -> Result<(), Error> {
        if self.url.is_empty() || self.server_name.is_empty() {
            return Err(Error::Other(
                "no homeserver: set homeserver.url and homeserver.server_name in the config \
                 (or CLAUDE_MATRIX_URL and CLAUDE_MATRIX_SERVER)"
                    .into(),
            ));
        }
        Ok(())
    }

    pub fn is_human(&self, user_id: &str) -> bool {
        self.humans.iter().any(|h| h == user_id)
    }

    /// The humans' names, without `@` or the server.
    pub fn human_names(&self) -> Vec<&str> {
        self.humans.iter().map(|h| bare(h)).collect()
    }

    pub fn full_alias(&self, alias: &str) -> String {
        let alias = if alias.starts_with('#') {
            alias.to_string()
        } else {
            format!("#{alias}")
        };
        if alias.contains(':') {
            alias
        } else {
            format!("{alias}:{}", self.server_name)
        }
    }

    pub fn user_id(&self, name: &str) -> String {
        let name = name.trim_start_matches('@');
        if name.contains(':') {
            format!("@{name}")
        } else {
            format!("@{name}:{}", self.server_name)
        }
    }

    pub fn socket(&self) -> PathBuf {
        self.runtime.join(format!("{APP}-{}.sock", self.nick))
    }

    pub fn lock(&self) -> PathBuf {
        self.runtime.join(format!("{APP}-{}.lock", self.nick))
    }
}

/// `#room:server` -> `#room`, `@name:server` -> `@name`.
pub fn short(ident: &str) -> &str {
    ident.split(':').next().unwrap_or(ident)
}

/// `@name:server` -> `name`.
pub fn bare(ident: &str) -> &str {
    let mut letters = short(ident).chars();
    letters.next();
    letters.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r##"
        [homeserver]
        url = "http://file.example:1/"
        server_name = "file.example"
        registration_tokens = "~/tokens"
        [paths]
        media = "/var/media"
        [people]
        user = "ann"
        humans = ["bob", "ann", "cy"]
        log_account = "bob"
        [bridge]
        default_room = "#main"
        digest = 30
        engaged = 180
        ack = 7
        [[rooms]]
        alias = "main"
        autojoin = true
        [[rooms]]
        alias = "closed"
        invite_only = true
        [session]
        instructions = "{nick} for {user} in {default_room}: {engaged_minutes} min, {ack_seconds} s"
        [roles.keeper]
        instructions = "keeper {nick}"
        bots = ["crier"]
        [roles.plain]
        instructions = "plain {nick}"
        [tools.reply]
        description = "say it"
        params.chat_id = "where"
    "##;

    fn load(text: &str, vars: &[(&str, &str)]) -> Result<Config, Error> {
        let env = |name: &str| match vars.iter().find(|(n, _)| *n == name) {
            Some((_, value)) => Some(value.to_string()),
            None if name == "HOME" => Some("/home/x".to_string()),
            None => None,
        };
        Config::from(text, &env)
    }

    #[test]
    fn nothing_given() {
        let c = load("", &[]).unwrap();
        assert!(c.need_server().is_err());
        assert_eq!(
            (c.nick.as_str(), c.user.as_ref(), c.account.as_ref()),
            ("", None, None)
        );
        assert!(c.humans.is_empty() && c.rooms.is_empty() && c.bots.is_none());
        assert_eq!(c.credentials, Path::new("/home/x/.config").join(APP));
        assert_eq!(c.media, Path::new("/home/x/.cache").join(APP).join("media"));
        assert_eq!(c.state, Path::new("/home/x/.local/state").join(APP));
        assert_eq!(c.runtime, Path::new("/home/x/.cache"));
        assert_eq!((c.digest, c.engaged, c.ack, c.late), (900, 600, 60, 120));
        assert_eq!(
            (c.backlog, c.new_room, c.bot_mentions, c.bot_window),
            (100, 10, 4, 600)
        );
        assert_eq!((c.mcp_name.as_str(), c.instructions.as_str()), (APP, ""));
    }

    #[test]
    fn the_file() {
        let c = load(FILE, &[("CLAUDE_MATRIX_NICK", "slot")]).unwrap();
        assert!(c.need_server().is_ok());
        assert_eq!(
            (c.url.as_str(), c.server_name.as_str()),
            ("http://file.example:1", "file.example")
        );
        assert_eq!(c.registration_tokens, Path::new("/home/x/tokens"));
        assert_eq!(c.media, Path::new("/var/media"));
        // The user is one of the humans, where the file put them.
        assert_eq!(
            c.humans,
            ["@bob:file.example", "@ann:file.example", "@cy:file.example"]
        );
        assert_eq!(c.human_names(), ["bob", "ann", "cy"]);
        assert!(
            c.is_human("@cy:file.example") && !c.is_human("@cy:other.example") && !c.is_human("cy")
        );
        assert_eq!(c.log_account.as_deref(), Some("bob"));
        assert_eq!((c.digest, c.engaged, c.ack, c.late), (30, 180, 7, 120));
        assert_eq!(c.instructions, "slot for ann in #main: 3 min, 7 s");
        assert_eq!(c.rooms.iter().filter(|r| r.autojoin).count(), 1);
        assert!(c.bots.is_none());
        assert_eq!(c.tools["reply"].params["chat_id"], "where");
        assert_eq!(
            c.socket(),
            Path::new("/home/x/.cache").join(format!("{APP}-slot.sock"))
        );
        assert_eq!(
            c.lock(),
            Path::new("/home/x/.cache").join(format!("{APP}-slot.lock"))
        );
    }

    #[test]
    fn the_user_is_a_human_without_being_listed() {
        let c = load(
            "homeserver.server_name = \"s\"\n[people]\nuser = \"ann\"\nhumans = [\"bob\"]",
            &[],
        )
        .unwrap();
        assert_eq!(c.humans, ["@ann:s", "@bob:s"]);
    }

    #[test]
    fn the_environment_wins() {
        let c = load(
            FILE,
            &[
                ("CLAUDE_MATRIX_URL", "http://env.example:2//"),
                ("CLAUDE_MATRIX_SERVER", "env.example"),
                ("CLAUDE_MATRIX_NICK", "slot"),
                ("CLAUDE_IRC_NICK", "window"),
                ("CLAUDE_MATRIX_ACCOUNT", "poster"),
                ("CLAUDE_MATRIX_CONF", "~/creds"),
                ("CLAUDE_MATRIX_HUMANS", "dee  eve"),
                ("CLAUDE_MATRIX_DIGEST", "0"),
                ("CLAUDE_MATRIX_ENGAGED", "60"),
                ("CLAUDE_MATRIX_ACK", " 5 "),
                ("CLAUDE_MATRIX_LATE", "1"),
                ("CLAUDE_MATRIX_BOTS", "ignored"),
                ("XDG_RUNTIME_DIR", "/run/x"),
            ],
        )
        .unwrap();
        assert_eq!(
            (c.url.as_str(), c.server_name.as_str()),
            ("http://env.example:2", "env.example")
        );
        assert_eq!(
            (c.nick.as_str(), c.account.as_deref()),
            ("slot", Some("poster"))
        );
        assert_eq!(c.credentials, Path::new("/home/x/creds"));
        // The variable's names are all of the humans: the file's user is not added.
        assert_eq!(c.humans, ["@dee:env.example", "@eve:env.example"]);
        assert_eq!((c.digest, c.engaged, c.ack, c.late), (0, 60, 5, 1));
        assert_eq!(c.instructions, "slot for ann in #main: 1 min, 5 s");
        assert_eq!(c.runtime, Path::new("/run/x"));
        assert_eq!(
            c.socket(),
            Path::new("/run/x").join(format!("{APP}-slot.sock"))
        );
        // Without a role that names bots, the variable for them says nothing.
        assert!(c.bots.is_none());
    }

    #[test]
    fn names_from_the_environment() {
        assert_eq!(
            load(FILE, &[("CLAUDE_IRC_NICK", "window")]).unwrap().nick,
            "window"
        );
        assert_eq!(
            load(
                FILE,
                &[("CLAUDE_MATRIX_NICK", ""), ("CLAUDE_IRC_NICK", "window")]
            )
            .unwrap()
            .nick,
            "window"
        );
        // Set to nothing, the humans are nobody; other variables then say nothing.
        assert!(
            load(FILE, &[("CLAUDE_MATRIX_HUMANS", "")])
                .unwrap()
                .humans
                .is_empty()
        );
        let c = load(
            FILE,
            &[("CLAUDE_MATRIX_URL", ""), ("CLAUDE_MATRIX_ACCOUNT", "")],
        )
        .unwrap();
        assert_eq!((c.url.as_str(), c.account), ("http://file.example:1", None));
    }

    #[test]
    fn roles() {
        let keeper = load(
            FILE,
            &[
                ("CLAUDE_MATRIX_ROLE", "keeper"),
                ("CLAUDE_MATRIX_NICK", "k"),
            ],
        )
        .unwrap();
        assert_eq!(keeper.instructions, "keeper k");
        assert_eq!(keeper.bots.as_deref(), Some(&["crier".to_string()][..]));
        let keeper = load(
            FILE,
            &[
                ("CLAUDE_MATRIX_ROLE", "keeper"),
                ("CLAUDE_MATRIX_BOTS", "a b"),
            ],
        )
        .unwrap();
        assert_eq!(
            keeper.bots.as_deref(),
            Some(&["a".to_string(), "b".to_string()][..])
        );
        // A role that names no bots hears them as a session without a role does,
        // unless the environment names them.
        let plain = load(FILE, &[("CLAUDE_MATRIX_ROLE", "plain")]).unwrap();
        assert_eq!(
            (plain.instructions.as_str(), plain.bots.is_none()),
            ("plain ", true)
        );
        assert!(plain.warnings.is_empty());
        let plain = load(
            FILE,
            &[("CLAUDE_MATRIX_ROLE", "plain"), ("CLAUDE_MATRIX_BOTS", "a")],
        )
        .unwrap();
        assert_eq!(plain.bots.as_deref(), Some(&["a".to_string()][..]));
        // A role the file says nothing of is one all the same, if the
        // environment says which bots it hears: even none.
        for (bots, heard) in [("a b", vec!["a", "b"]), ("", vec![])] {
            let env_only = load(
                FILE,
                &[
                    ("CLAUDE_MATRIX_ROLE", "host"),
                    ("CLAUDE_MATRIX_BOTS", bots),
                    ("CLAUDE_MATRIX_NICK", "n"),
                ],
            )
            .unwrap();
            assert_eq!(
                env_only.bots.as_deref(),
                Some(&heard.iter().map(|b| b.to_string()).collect::<Vec<_>>()[..])
            );
            assert!(env_only.instructions.starts_with("n for ann") && env_only.warnings.is_empty());
        }
        // The names of bots without a role are of no use, and it is said so.
        let no_role = load(FILE, &[("CLAUDE_MATRIX_BOTS", "a")]).unwrap();
        assert!(no_role.bots.is_none() && no_role.warnings[0].contains("CLAUDE_MATRIX_BOTS"));
        // A role the file doesn't have is none.
        let unknown = load(
            FILE,
            &[
                ("CLAUDE_MATRIX_ROLE", "nobody"),
                ("CLAUDE_MATRIX_NICK", "n"),
            ],
        )
        .unwrap();
        assert!(unknown.instructions.starts_with("n for ann") && unknown.bots.is_none());
        // And it is said so, as the name may be written wrongly.
        assert_eq!(unknown.warnings.len(), 1);
        assert!(
            unknown.warnings[0].contains("\"nobody\"")
                && unknown.warnings[0].contains("[roles.nobody]")
        );
        assert!(keeper.warnings.is_empty());
    }

    #[test]
    fn what_is_wrong_is_said() {
        let e = load(FILE, &[("CLAUDE_MATRIX_ACK", "soon")])
            .unwrap_err()
            .to_string();
        assert!(e.contains("CLAUDE_MATRIX_ACK"), "{e}");
        assert!(load("[homeserver]\nurl = 5", &[]).is_err());
        let e = load("[bridge]\ndefault_rooom = \"#x\"", &[])
            .unwrap_err()
            .to_string();
        assert!(e.contains("default_rooom"), "{e}");
        assert!(load("[[rooms]]\nname = \"no alias\"", &[]).is_err());
    }

    #[test]
    fn the_example() {
        let text = include_str!("../config.example.toml");
        let c = load(text, &[("CLAUDE_MATRIX_NICK", "slot")]).unwrap();
        assert!(c.need_server().is_ok());
        assert!(c.user.is_some() && c.humans.len() == 2 && c.log_account.is_some());
        assert_eq!(c.rooms.iter().filter(|r| r.autojoin).count(), 2);
        assert_eq!(c.rooms.iter().filter(|r| r.invite_only).count(), 1);
        assert!(c.instructions.starts_with("You are \"slot\"") && !c.instructions.contains('{'));
        assert!(
            c.instructions.contains("the last 10 minutes")
                && c.instructions.contains("replied 60s after")
        );
        // Its other role is told its own name too, and hears one bot.
        let role = text
            .split("[roles.")
            .nth(1)
            .and_then(|t| t.split(']').next())
            .unwrap();
        let c = load(
            text,
            &[
                ("CLAUDE_MATRIX_NICK", "keeper"),
                ("CLAUDE_MATRIX_ROLE", role),
            ],
        )
        .unwrap();
        assert!(c.instructions.starts_with("You are \"keeper\"") && !c.instructions.contains('{'));
        assert_eq!(c.bots.map(|b| b.len()), Some(1));
    }

    #[test]
    fn ids() {
        let c = load("homeserver.server_name = \"s\"", &[]).unwrap();
        assert_eq!(c.user_id("ann"), "@ann:s");
        assert_eq!(c.user_id("@ann"), "@ann:s");
        assert_eq!(c.user_id("@ann:other"), "@ann:other");
        assert_eq!(c.full_alias("main"), "#main:s");
        assert_eq!(c.full_alias("#main:other"), "#main:other");
        assert_eq!(
            (short("@ann:s"), bare("@ann:s"), bare("")),
            ("@ann", "ann", "")
        );
    }

    #[test]
    fn warnings_without_a_file() {
        // What the environment gets wrong is said, file or none.
        let unknown = Config::read(None, &|name| {
            (name == "CLAUDE_MATRIX_ROLE").then(|| "nobody".to_string())
        })
        .unwrap();
        assert!(unknown.warnings.len() == 1 && unknown.warnings[0].contains("[roles.nobody]"));
        let bots = Config::read(None, &|name| {
            (name == "CLAUDE_MATRIX_BOTS").then(|| "a".to_string())
        })
        .unwrap();
        assert!(bots.warnings.len() == 1 && bots.warnings[0].contains("CLAUDE_MATRIX_BOTS"));
        assert!(Config::read(None, &|_| None).unwrap().warnings.is_empty());
        assert!(Config::read(Some(Path::new("/nonexistent/config.toml")), &|_| None).is_err());
    }

    #[test]
    fn a_file_that_still_names_agents() {
        let c = load("[people]\nuser = \"ann\"\nagents = [\"one\"]", &[]).unwrap();
        assert!(c.warnings.len() == 1 && c.warnings[0].contains("people.agents"));
        assert_eq!(c.user.as_deref(), Some("ann"));
        // Any other key that is not known is still an error.
        assert!(load("[people]\nagent = [\"one\"]", &[]).is_err());
        assert!(
            load("[people]\nuser = \"ann\"", &[])
                .unwrap()
                .warnings
                .is_empty()
        );
    }

    #[test]
    fn how_often_the_rooms_are_compared() {
        assert_eq!(load("", &[]).unwrap().recheck, 60);
        assert_eq!(load("bridge.recheck = 5", &[]).unwrap().recheck, 5);
        let env = [("CLAUDE_MATRIX_RECHECK", "0")];
        assert_eq!(load("bridge.recheck = 5", &env).unwrap().recheck, 0);
        let most = [("CLAUDE_MATRIX_RECHECK", "9223372036854775807")];
        assert_eq!(load("", &most).unwrap().recheck, MAX_SECONDS);
        assert!(load("", &[("CLAUDE_MATRIX_RECHECK", "often")]).is_err());
    }

    #[test]
    fn numbers_at_their_ends() {
        let most = i64::MAX.to_string();
        let c = load(
            "[bridge]\nbot_window = 18446744073709551615\nmax_push = 0\nmax_media = 0\nmax_line = 1024\nbacklog = 0\nnew_room = 0\nbot_mentions = 0\n[homeserver]\nmax_body = 1024",
            &[("CLAUDE_MATRIX_ENGAGED", &most), ("CLAUDE_MATRIX_ACK", &most), ("CLAUDE_MATRIX_LATE", &most), ("CLAUDE_MATRIX_DIGEST", &most)],
        )
        .unwrap();
        assert_eq!(
            (c.engaged, c.ack, c.late, c.digest),
            (MAX_SECONDS, MAX_SECONDS, MAX_SECONDS, MAX_SECONDS)
        );
        assert_eq!(c.bot_window, MAX_SECONDS as u64);
        assert_eq!(c.instructions, "");
        let least = i64::MIN.to_string();
        let c = load(
            "",
            &[
                ("CLAUDE_MATRIX_ENGAGED", &least),
                ("CLAUDE_MATRIX_ACK", &least),
                ("CLAUDE_MATRIX_LATE", &least),
                ("CLAUDE_MATRIX_DIGEST", &least),
            ],
        )
        .unwrap();
        assert_eq!(c.engaged, i64::MIN);
    }

    #[test]
    fn sizes_with_which_nothing_would_work() {
        for (text, name) in [
            ("bridge.max_line = 0", "bridge.max_line"),
            ("bridge.max_line = 1023", "bridge.max_line"),
            ("homeserver.max_body = 0", "homeserver.max_body"),
            ("homeserver.max_body = 1023", "homeserver.max_body"),
        ] {
            let e = load(text, &[])
                .err()
                .unwrap_or_else(|| panic!("{text}"))
                .to_string();
            assert!(e.contains(name) && e.contains("1024"), "{e}");
        }
        let c = load("bridge.max_line = 1024\nhomeserver.max_body = 1024", &[]).unwrap();
        assert_eq!((c.max_line, c.max_body), (1024, 1024));
        let c = load("", &[]).unwrap();
        assert_eq!((c.max_line, c.max_body), (1 << 20, 64 << 20));
    }
}
