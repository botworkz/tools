"""The bridge as a session has it: `claude-matrix mcp` on a pipe, what it
pushes, and what it answers. For the tests."""

import json
import os
import queue
import socket
import subprocess
import threading

WAIT = 30


def spare_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def step(text):
    print(f"ok  {text}", flush=True)


class Bridge:
    """`claude-matrix mcp` for the slot, and what it gives its session."""

    def __init__(self, command, env, home):
        self.command, self.env, self.home = command, env, home
        self.process = None
        self.pushed = queue.Queue()
        self.answers = queue.Queue()
        self.asked = 0

    def start(self, gone=False, log="bridge.log"):
        """With gone, its session doesn't read what it is given any more."""
        self.log = open(os.path.join(self.home, log), "a")
        out = subprocess.PIPE
        if gone:
            closed, out = os.pipe()
            os.close(closed)
        self.process = subprocess.Popen(
            [*self.command, "mcp"], env=self.env, stdin=subprocess.PIPE,
            stdout=out, stderr=self.log, text=True)
        self.pushed = queue.Queue()
        self.answers = queue.Queue()
        if gone:
            os.close(out)
            return
        threading.Thread(target=self.read, args=(self.process.stdout, self.pushed, self.answers),
                         daemon=True).start()

    @staticmethod
    def read(stream, pushed, answers):
        for line in stream:
            message = json.loads(line)
            if message.get("method") == "notifications/claude/channel":
                pushed.put(message["params"])
            elif "id" in message:
                answers.put(message)

    def stop(self):
        # As when the session ends: its end of the pipe closes.
        self.process.stdin.close()
        self.process.wait(30)
        self.log.close()

    def next(self, wait=WAIT):
        try:
            return self.pushed.get(timeout=wait)
        except queue.Empty:
            return None

    def expect(self, text, kind, wait=WAIT):
        """The next message pushed is this one."""
        got = self.next(wait)
        assert got, f"{text!r} was not delivered: see bridge.log"
        assert text in got["content"] and got["meta"]["kind"] == kind, got
        return got

    def nothing(self, wait=3):
        got = self.next(wait)
        assert got is None, f"delivered, and should not have been: {got}"

    def ask(self, method, params=None, wait=WAIT + 10):
        """What it answers a request of the session."""
        self.asked += 1
        message = {"jsonrpc": "2.0", "id": self.asked, "method": method}
        if params is not None:
            message["params"] = params
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()
        answer = self.answers.get(timeout=wait)
        assert answer["id"] == self.asked and answer["jsonrpc"] == "2.0", answer
        return answer

    def tool(self, name, error=False, **arguments):
        """The text a tool gives."""
        result = self.ask("tools/call", {"name": name, "arguments": arguments})["result"]
        if error is not None:
            assert bool(result.get("isError")) == error, result
        (content,) = result["content"]
        assert content["type"] == "text", result
        return content["text"]
