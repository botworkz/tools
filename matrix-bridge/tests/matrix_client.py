"""A small Matrix client for the test: the other people in the rooms.

It is no part of the bridge, and is written apart from it so that the test
holds the bridge to the protocol and not to itself.
"""

import json
import mimetypes
import os
import re
import time
import urllib.error
import urllib.parse
import urllib.request


class MatrixError(Exception):
    def __init__(self, status, body):
        super().__init__(f"{status}: {body}")
        self.status, self.body = status, body


def q(s):
    return urllib.parse.quote(s, safe="")


def request(url, method, path, body=None, token=None, raw=None, ctype=None):
    data = raw if raw is not None else (json.dumps(body).encode() if body is not None else None)
    req = urllib.request.Request(url + path, data=data, method=method)
    if data is not None:
        req.add_header("Content-Type", ctype or "application/json")
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            return json.loads(r.read() or b"{}")
    except urllib.error.HTTPError as e:
        try:
            err = json.loads(e.read() or b"{}")
        except ValueError:
            err = {}
        raise MatrixError(e.code, err) from None


def register(url, name, password, token):
    """Makes an account, and gives the server's answer: its id and a token."""
    body = {"username": name, "password": password, "inhibit_login": False}
    for _ in range(4):
        try:
            return request(url, "POST", "/_matrix/client/v3/register", body)
        except MatrixError as e:
            if e.status != 401 or "flows" not in e.body:
                raise
            done = set(e.body.get("completed", []))
            stage = next(s for s in e.body["flows"][0]["stages"] if s not in done)
            body["auth"] = {"type": stage, "session": e.body.get("session")}
            if stage == "m.login.registration_token":
                body["auth"]["token"] = token
    raise RuntimeError("registration did not complete")


def save_creds(directory, name, answer, password):
    """Saves an account as the bridge keeps it."""
    os.makedirs(directory, mode=0o700, exist_ok=True)
    with open(os.path.join(directory, f"{name}.json"), "w") as f:
        json.dump({"user_id": answer["user_id"], "access_token": answer["access_token"],
                   "device_id": answer.get("device_id"), "password": password}, f)


class Client:
    def __init__(self, url, creds):
        self.url = url
        self.token = creds["access_token"]
        self.me = creds["user_id"]
        self.server = self.me.split(":", 1)[1]
        self.txn = 0

    @classmethod
    def saved(cls, url, directory, name):
        with open(os.path.join(directory, f"{name}.json")) as f:
            return cls(url, json.load(f))

    def call(self, method, path, body=None, **kw):
        return request(self.url, method, path, body, token=self.token, **kw)

    def resolve(self, alias):
        return self.call("GET", f"/_matrix/client/v3/directory/room/{q(alias + ':' + self.server)}")["room_id"]

    def join(self, room):
        return self.call("POST", f"/_matrix/client/v3/join/{q(room)}", {})["room_id"]

    def send(self, room_id, content):
        self.txn += 1
        txn = f"{int(time.time() * 1000)}-{self.txn}"
        return self.call("PUT", f"/_matrix/client/v3/rooms/{q(room_id)}/send/m.room.message/{txn}",
                         content)["event_id"]

    def send_text(self, room_id, text):
        """Posts text. Who it names with @name is mentioned, as clients do."""
        named = sorted({f"@{n}:{self.server}" for n in re.findall(r"(?<![\w@/])@([a-z][a-z0-9_-]*)\b", text)})
        return self.send(room_id, {"msgtype": "m.text", "body": text, "m.mentions": {"user_ids": named}})

    def send_image(self, room_id, path, caption=""):
        with open(path, "rb") as f:
            data = f.read()
        mime = mimetypes.guess_type(path)[0] or "application/octet-stream"
        name = os.path.basename(path)
        mxc = self.call("POST", f"/_matrix/media/v3/upload?filename={q(name)}", raw=data, ctype=mime)["content_uri"]
        kind = "m.image" if mime.startswith("image/") else "m.file"
        return self.send(room_id, {"msgtype": kind, "body": caption or name, "filename": name, "url": mxc,
                                   "info": {"mimetype": mime, "size": len(data)}})

    def last(self, room_id, sender, count=1):
        """The contents of the last messages of sender in a room, newest first."""
        r = self.call("GET", f"/_matrix/client/v3/rooms/{q(room_id)}/messages?dir=b&limit=30")
        found = [e["content"] for e in r["chunk"] if e["type"] == "m.room.message" and e["sender"] == sender]
        return found[:count]

    def dm_room(self, peer):
        """The direct room with peer, made if there's none."""
        path = f"/_matrix/client/v3/user/{q(self.me)}/account_data/m.direct"
        try:
            direct = self.call("GET", path)
        except MatrixError:
            direct = {}
        joined = set(self.call("GET", "/_matrix/client/v3/joined_rooms")["joined_rooms"])
        for room_id in direct.get(peer, []):
            if room_id in joined:
                return room_id
        room_id = self.call("POST", "/_matrix/client/v3/createRoom", {
            "is_direct": True, "invite": [peer], "preset": "trusted_private_chat"})["room_id"]
        direct.setdefault(peer, []).append(room_id)
        self.call("PUT", path, direct)
        return room_id
