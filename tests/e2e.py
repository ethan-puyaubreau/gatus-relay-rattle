#!/usr/bin/env python3
"""End-to-end scenarios for gatus-relay. Dev-only (Python standard library).

    RELAY_BIN=target/debug/gatus-relay python3 tests/e2e.py [scenario ...]

A fake Telegram records every call; the relay under test is a real process.
Only fictional endpoint names are used.
"""
import json, os, signal, socket, subprocess, sys, tempfile, threading, time
import urllib.request, urllib.error
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

BIN = os.environ.get("RELAY_BIN", "target/debug/gatus-relay")
TOKEN = "test-token"


_ports, _lock = set(), threading.Lock()


def free_port():
    """A free port that no other scenario of this run was given (they run side by side)."""
    with _lock:
        while True:
            s = socket.socket(); s.bind(("127.0.0.1", 0)); p = s.getsockname()[1]; s.close()
            if p not in _ports:
                _ports.add(p); return p


class FakeTelegram:
    def __init__(self):
        self.calls, self.next_id, self.mode, self.rejected = [], 1000, "up", 0
        outer = self

        class H(BaseHTTPRequestHandler):
            def log_message(self, *a): pass
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])) or b"{}")
                if outer.mode == "down":
                    self.send_response(502); self.send_header("Content-Length", "0"); self.end_headers(); return
                if outer.mode in ("unauthorized", "refuse"):
                    code = 401 if outer.mode == "unauthorized" else 400
                    d = json.dumps({"ok": False, "error_code": code, "description": "no"}).encode()
                    self.send_response(code); self.send_header("Content-Length", str(len(d))); self.end_headers()
                    self.wfile.write(d); outer.rejected += 1; return
                path = self.path
                outer.calls.append((path, body))
                if path == "/sendMessage":
                    outer.next_id += 1
                    out = {"ok": True, "result": {"message_id": outer.next_id}}
                else:
                    out = {"ok": True, "result": {"message_id": body["message_id"]}}
                data = json.dumps(out).encode()
                self.send_response(200); self.send_header("Content-Length", str(len(data))); self.end_headers()
                self.wfile.write(data)

        self.port = free_port()
        self.srv = ThreadingHTTPServer(("127.0.0.1", self.port), H)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def sends(self): return [b for p, b in self.calls if p == "/sendMessage" and "reply_parameters" not in b]
    def edits(self): return [b for p, b in self.calls if p == "/editMessageText"]
    def replies(self): return [b for p, b in self.calls if p == "/sendMessage" and "reply_parameters" in b]


class Relay:
    def __init__(self, tg, conf, state_dir=None):
        self.tg, self.port = tg, free_port()
        self.dir = state_dir or tempfile.mkdtemp()
        self.conf = os.path.join(self.dir, "relay.conf")
        open(self.conf, "w").write(conf)
        self.proc = None

    def start(self):
        env = dict(os.environ, RELAY_LISTEN=f"127.0.0.1:{self.port}", RELAY_TOKEN=TOKEN,
                   RELAY_TELEGRAM_URL=f"http://127.0.0.1:{self.tg.port}", RELAY_CHAT_ID="-100123",
                   RELAY_STATE_DIR=self.dir, RELAY_CONF=self.conf)
        self.proc = subprocess.Popen([BIN], env=env, stderr=subprocess.PIPE)
        for _ in range(100):
            try:
                socket.create_connection(("127.0.0.1", self.port), 0.2).close(); return
            except OSError:
                time.sleep(0.05)
        raise RuntimeError("relay did not start")

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.send_signal(signal.SIGKILL); self.proc.wait()

    def post(self, body, token=TOKEN, path="/v1/event", method="POST"):
        req = urllib.request.Request(f"http://127.0.0.1:{self.port}{path}", data=body.encode() if method == "POST" else None, method=method)
        if token is not None: req.add_header("Authorization", f"Bearer {token}")
        try:
            with urllib.request.urlopen(req, timeout=5) as r: return r.status
        except urllib.error.HTTPError as e: return e.code

    def alert(self, up, group, name, errors="boom"):
        return self.post(f"{'RESOLVED' if up else 'TRIGGERED'}\n{group}\n{name}\nhttp://x\n{errors}")


def wait(cond, secs=15, what="condition"):
    end = time.time() + secs
    while time.time() < end:
        if cond(): return
        time.sleep(0.1)
    raise AssertionError(f"timeout waiting for {what}")


CONF = "hold = 2s\nedit_spacing = 1s\nflap_quiet = 3s\nresolve_ping = true\n"
DEPS = CONF + "depends Web/* -> Core/ingress\n"
results = []


def scenario(fn):
    results.append(fn); return fn


@scenario
def single_failure_and_recovery(tg):
    r = Relay(tg, CONF); r.start()
    try:
        assert r.alert(False, "Web", "blog") == 204
        time.sleep(1); assert not tg.sends(), "held during hold"
        wait(lambda: len(tg.sends()) == 1, what="DOWN message")
        assert "DOWN" in tg.sends()[0]["text"] and "Web/blog" in tg.sends()[0]["text"]
        assert r.alert(False, "Web", "blog") == 204  # duplicate
        assert r.alert(True, "Web", "blog") == 204
        wait(lambda: len(tg.edits()) == 1 and len(tg.replies()) == 1, what="edit + reply")
        assert "RESOLVED" in tg.edits()[0]["text"]
        assert len(tg.sends()) == 1, "no second message"
    finally: r.stop()


@scenario
def recovery_within_hold_is_silent(tg):
    r = Relay(tg, CONF); r.start()
    try:
        r.alert(False, "Web", "blog"); r.alert(True, "Web", "blog"); time.sleep(4)
        assert not tg.calls
    finally: r.stop()


@scenario
def storm_is_one_message(tg):
    r = Relay(tg, DEPS); r.start()
    try:
        for n in ("a", "b", "c"): r.alert(False, "Web", n)
        r.alert(False, "Core", "ingress")
        wait(lambda: tg.sends(), what="storm message")
        time.sleep(2)
        assert len(tg.sends()) == 1, tg.calls
        t = tg.sends()[0]["text"]
        assert "Core/ingress" in t and "Impacted (3)" in t, t
    finally: r.stop()


@scenario
def http_edges(tg):
    r = Relay(tg, CONF); r.start()
    try:
        assert r.post("TRIGGERED\nWeb\nx\nu\ne", token="wrong") == 401
        assert r.post("TRIGGERED\nWeb\nx\nu\ne", token=None) == 401
        assert r.post("nonsense") == 400
        assert r.post("x" * 5000) == 413
        assert r.post("", path="/healthz", method="GET") == 200
        assert r.post("", path="/nope", method="GET") == 404
        assert r.post("", path="/healthz", method="POST") == 405
        assert r.alert(True, "Web", "never-opened") == 204
        time.sleep(1); assert not tg.calls
    finally: r.stop()


@scenario
def restart_keeps_the_message(tg):
    r = Relay(tg, CONF); r.start()
    try:
        r.alert(False, "Web", "blog")
        wait(lambda: len(tg.sends()) == 1, what="DOWN")
        r.stop(); r.start()
        time.sleep(3); assert len(tg.sends()) == 1, "no duplicate after restart"
        r.alert(True, "Web", "blog")
        wait(lambda: len(tg.edits()) == 1, what="edit after restart")
        assert tg.edits()[0]["message_id"] == 1001
    finally: r.stop()


@scenario
def telegram_down_then_up(tg):
    tg.mode = "down"
    r = Relay(tg, CONF); r.start()
    try:
        r.alert(False, "Web", "blog"); time.sleep(5)
        assert r.post("", path="/healthz", method="GET") == 200, "healthy for the first 90 s"
        assert not tg.calls
        tg.mode = "up"
        wait(lambda: len(tg.sends()) == 1, 30, "delivery after recovery")
        time.sleep(2); assert len(tg.sends()) == 1
    finally: r.stop()


@scenario
def bad_token_keeps_the_alert(tg):
    tg.mode = "unauthorized"
    r = Relay(tg, CONF); r.start()
    try:
        r.alert(False, "Web", "blog"); wait(lambda: tg.rejected, what="a rejected call")
        tg.mode = "up"
        wait(lambda: len(tg.sends()) == 1, 40, "delivery once the token works")
    finally: r.stop()


@scenario
def lost_alert_turns_healthz_red(tg):
    tg.mode = "refuse"
    r = Relay(tg, CONF); r.start()
    try:
        r.alert(False, "Web", "blog"); wait(lambda: tg.rejected, what="a refused call")
        wait(lambda: r.post("", path="/healthz", method="GET") == 503, what="red /healthz")
    finally: r.stop()


@scenario
def flapping_is_one_message(tg):
    r = Relay(tg, CONF + "flap_count = 3\nhold = 1s\n"); r.start()
    try:
        for _ in range(4):
            r.alert(False, "Web", "blog"); time.sleep(0.2); r.alert(True, "Web", "blog"); time.sleep(0.2)
        r.alert(False, "Web", "blog")
        wait(lambda: any("FLAPPING" in b["text"] for b in tg.sends()), what="flapping message")
        n = len(tg.sends())
        r.alert(True, "Web", "blog"); time.sleep(5)
        assert len(tg.sends()) == n, "no new message while flapping"
        assert any("STABLE" in b["text"] for b in tg.edits()), tg.edits()
    finally: r.stop()


def run(fn):
    tg = FakeTelegram(); t0 = time.time()
    try:
        fn(tg); return True, f"ok    {fn.__name__} ({time.time()-t0:.1f}s)"
    except Exception as e:
        return False, f"FAIL  {fn.__name__}: {e!r}\n      calls={json.dumps(tg.calls)[:600]}"


def main():
    names = sys.argv[1:]
    chosen = [fn for fn in results if not names or fn.__name__ in names]
    with ThreadPoolExecutor(max_workers=len(chosen) or 1) as pool:
        done = list(pool.map(run, chosen))
    for _, line in done: print(line)
    sys.exit(0 if done and all(ok for ok, _ in done) else 1)


if __name__ == "__main__":
    main()
