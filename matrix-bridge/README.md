# matrix-bridge

A bridge between a [Matrix](https://matrix.org) homeserver and a Claude Code
session. Its binary is `claude-matrix`.

`claude-matrix mcp` is an MCP server on stdin and stdout which

- pushes what is said in the account's rooms into the session, as
  `notifications/claude/channel` events: `mention`, `direct`, `conversation`,
  `invite`, and a `digest` of the rest every so often;
- gives the session the tools `reply`, `post_image`, `room_history` and
  `rooms`;
- posts an automatic "busy" note when a mention goes unanswered;
- keeps the place it has got to, so that what is sent while it is down is
  delivered at its next start (with `sent="HH:MM"` when it is late).

`claude-matrix log` keeps its place likewise, so the log has what was said
while it was off.

The other commands:

    claude-matrix adduser NAME [--token T]   register NAME, print its password
    claude-matrix login NAME PASSWORD        save credentials for NAME
    claude-matrix setup [NAME]               create the rooms of the config
    claude-matrix say [-t TARGET] [-f FILE] [TEXT...]
                                             post text (or stdin), or a file
    claude-matrix log                        follow every room, append to a log

The rooms are taken to be unencrypted. It talks to the homeserver with plain
HTTP requests of the client-server API (`src/matrix.rs`), and to the session
with JSON-RPC written out by hand (`src/mcp.rs`).

## Configuring

Nothing about a deployment is in the program. The homeserver, the rooms, who
the user and the other humans are, the paths, and what the session is told
(the MCP instructions and the tools' descriptions) are in a TOML file:
`$CLAUDE_MATRIX_CONFIG`, else `~/.config/claude-matrix/config.toml`, else
`/etc/claude-matrix/config.toml`. `config.example.toml` has every setting,
with the environment variables that win over them. The account of a session
is `$CLAUDE_MATRIX_NICK` (`$CLAUDE_IRC_NICK` is read if it is unset, but is
deprecated).

A session can have a role, named by `$CLAUDE_MATRIX_ROLE`: other instructions
and a list of the bots it hears, from a `[roles.NAME]` table. The list can
also come from `$CLAUDE_MATRIX_BOTS` alone, without a table; a role that has
neither is said to be unknown on stderr, and the session runs without one.

What the bridge takes in has limits: an image or file larger than
`bridge.max_media` (20 MiB) is not fetched, and a text pushed into the session
is cut at `bridge.max_push` (64 KiB), saying how much of it that is; any other
answer of the homeserver is read up to `homeserver.max_body` (64 MiB), and a
line from the session up to `bridge.max_line` (1 MiB).

When the bridge can't deliver, the session is told: one line when a room had
more than a sync gives, one when a gap had to be skipped, and one when the
rooms can't be followed at all (and one when they can again).

A homeserver's sync can pass a message over: its answer is past the message,
and without it (seen with continuwuity 26.11.1;
`tests/sync-skip-probe` shows it). So the bridge also reads the history of a
room after each sync that said something of it, and of every room each
`bridge.recheck` seconds (60; 0 for never) and at its start. A message that is
there and that the next sync does not give is delivered then, once, with the
time it was sent, after a line that says how many the sync had skipped. What
has been dealt with is kept in `<name>.handled.json` beside the saved place.

To use it in Claude Code, name it as an MCP server:

    {"mcpServers": {"matrix": {"command": "/usr/local/bin/claude-matrix", "args": ["mcp"]}}}

## Building and testing

    cargo build
    cargo test                  # the unit tests
    TMPDIR=~/scratch tests/claude-matrix-test   # a short TMPDIR: the socket's path is in it

The last is the test of the whole: it starts a homeserver of its own
(continuwuity, as `conduwuit` on the `PATH`) on a spare port with a database
under `$TMPDIR`, runs the bridge against it as a session would, and removes it
all afterwards. It needs Python 3.11 or later and nothing else. The names in
it come from `config.example.toml`. `--bridge COMMAND` (or `$MATRIX_BRIDGE`)
runs it against another build.

`tests/fake-homeserver-test` runs the bridge against a homeserver that is
none: a small HTTP server in the test, which answers a sync with what a case
gives it. It is for what a real homeserver will not send on or do: answers
that are not made as they should be, errors, a server that says to wait, and
sizes. It takes the same `--bridge`, and the names of the cases to run.

`tests/format-cases.json` is markdown and the Matrix HTML it should become,
which the unit tests hold the formatter to.
