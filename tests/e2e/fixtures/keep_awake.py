"""A fake Wakezilla client that follows the keep-awake contract, and a stand-in for the proxy relay."""

import base64
import hashlib
import hmac
import http.client
import http.server
import json
import re
import secrets
import threading
import time
from pathlib import Path
from urllib.parse import unquote, urlsplit

MAX_CLOCK_SKEW = 60
MAX_GRACE_MINUTES = 24 * 60
MAX_HOLD_SECS = 30 * 24 * 60 * 60
CONFIG_ROUTE = re.compile(r"/(keep-awake|processes|holds(/[^/]+)?)")
PROGRAMS = [
    {"name": "qbittorrent", "io_kbps": 504},
    {"name": "dockerd", "io_kbps": 12},
    {"name": "plexmediaserver", "io_kbps": 0},
    {"name": "python3", "io_kbps": 0},
    *({"name": f"worker-{index:02}", "io_kbps": 0} for index in range(80)),
]


def error(message, code=None):
    return {"message": message} | ({"code": code} if code else {})


def sign(key, version, method, path, timestamp, nonce, body=b""):
    parts = [f"wakezilla-{version}", method, path, timestamp, nonce]
    if version == "v2":
        parts.append(encode(hashlib.sha256(body).digest()))
    decoded = base64.urlsafe_b64decode(key + "=" * (-len(key) % 4))
    return encode(hmac.new(decoded, "\n".join(parts).encode(), hashlib.sha256).digest())


def encode(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


class FakeClient:
    """State of one machine. Tests read and change it on `/__test`."""

    def __init__(self, hostname, keys):
        self.hostname = hostname
        self.keys = keys
        self.mode = "online"  # or "off", "outdated"
        self.key = None  # replaces the keys that the dashboard saved
        self.clock_offset = 0
        self.rules = {"grace_minutes": 10, "respect_system_locks": True, "process": []}
        self.edits = 0
        self.file_error = None
        self.programs = PROGRAMS
        self.holds = []
        self.last_hold = 0
        self.system_locks = []
        self.system_locks_supported = True
        self.grace_remaining_secs = None
        self.delay = 0
        self.nonces = set()
        self.calls = []
        self.lock = threading.RLock()

    def change(self, values):
        with self.lock:
            if "rules" in values:
                self.edits += 1
            for name, value in values.items():
                if not hasattr(self, name):
                    raise ValueError(f"Unknown fixture field: {name}")
                setattr(self, name, value)

    def revision(self):
        if not self.edits:
            return "absent"
        return hashlib.sha256(json.dumps([self.edits, self.rules]).encode()).hexdigest()

    def view(self):
        status, reasons = [], []
        for rule in self.rules["process"]:
            found = [p for p in self.programs if p["name"] == rule["name"]
                     and rule.get("args_contains", "") in p.get("args", "")]
            io = sum(p["io_kbps"] for p in found) if found else None
            active = bool(found) and io >= rule.get("min_io_kbps", 0)
            status.append({"running": bool(found), "active": active, "io_kbps": io})
            if active:
                limited = "min_io_kbps" in rule
                reasons.append(f"process {rule['name']}" + (f" I/O {io} KB/s" if limited else ""))
        now = time.monotonic()
        self.holds = [hold for hold in self.holds if hold.get("ends", now + 1) > now]
        holds = [{"id": hold["id"], "reason": hold["reason"], "source": hold["source"], "pid": hold.get("pid"),
                  "remaining_secs": int(hold["ends"] - now) if "ends" in hold else None} for hold in self.holds]
        reasons += [hold["reason"] for hold in holds]
        if self.rules["respect_system_locks"]:
            reasons += self.system_locks
        if self.file_error:
            reasons.append("keep-awake.toml has an error")
        waiting = self.grace_remaining_secs
        return {
            "hostname": self.hostname, "rules": self.rules, "revision": self.revision(), "file_error": self.file_error,
            "state": "busy" if reasons else "grace" if waiting else "idle", "reasons": reasons,
            "grace_remaining_secs": None if reasons else waiting, "rule_status": status, "holds": holds,
            "system_locks_supported": self.system_locks_supported, "system_locks": self.system_locks,
        }

    def signed(self, version, method, path, headers, body):
        timestamp, nonce = headers.get("x-wakezilla-timestamp", ""), headers.get("x-wakezilla-nonce", "")
        try:
            if abs(time.time() + self.clock_offset - int(timestamp)) > MAX_CLOCK_SKEW or nonce in self.nonces:
                return False
            for key in [self.key] if self.key else self.keys():
                expected = sign(key, version, method, path, timestamp, nonce, body)
                if hmac.compare_digest(expected, headers.get("x-wakezilla-signature", "")):
                    self.nonces.add(nonce)
                    return True
        except ValueError:
            pass
        return False

    def turn_off(self, force):
        view = self.view()
        if not force and view["state"] != "idle":
            wait = max(self.rules["grace_minutes"] * 60, 15) if view["state"] == "busy" else view["grace_remaining_secs"]
            # Without a key anyone on the network can ask, so the client names no process.
            reasons = view["reasons"] if self.keys() else []
            return 409, {"state": view["state"], "reasons": reasons, "retry_after_secs": wait}
        self.mode = "off"
        return 200, "Turning off"

    def configure(self, method, path, body):
        """Answer one configuration route as (status, JSON body or None)."""
        if (method, path) == ("GET", "/keep-awake"):
            return 200, self.view()
        if (method, path) == ("PUT", "/keep-awake"):
            return self.update(json.loads(body))
        if (method, path) == ("GET", "/processes"):
            return 200, sorted(({"name": p["name"], "io_kbps": p["io_kbps"]} for p in self.programs),
                               key=lambda p: (-p["io_kbps"], p["name"]))
        if (method, path) == ("POST", "/holds"):
            return self.hold(json.loads(body))
        if method == "DELETE" and path.startswith("/holds/"):
            kept = [hold for hold in self.holds if str(hold["id"]) != path.removeprefix("/holds/")]
            found = len(kept) < len(self.holds)
            self.holds = kept
            return (204, None) if found else (404, error("This hold already ended."))
        return 405, error("Method not allowed.")

    def update(self, payload):
        if set(payload) != {"revision", "rules"}:
            return 400, error("Expected revision and rules.")
        rules = payload["rules"]
        if set(rules) - {"grace_minutes", "respect_system_locks", "process"}:
            return 400, error("Unknown rule field.")
        if not 0 <= rules["grace_minutes"] <= MAX_GRACE_MINUTES:
            return 400, error("grace_minutes is out of range.")
        for rule in rules["process"]:
            if set(rule) - {"name", "args_contains", "min_io_kbps"} or not rule["name"].strip():
                return 400, error("Each process needs a name.")
            if rule.get("min_io_kbps", 1) < 1 or rule.get("args_contains") == "":
                return 400, error("A process rule is not valid.")
        if self.file_error:
            return 409, error(self.file_error, "file_needs_attention")
        if payload["revision"] != self.revision():
            return 409, error("The rules changed since they were read.", "stale_revision")
        self.rules = rules
        self.edits += 1
        return 200, self.view()

    def hold(self, payload):
        if set(payload) - {"reason", "source", "pid", "ttl_secs"}:
            return 400, error("Unknown hold field.")
        pid, ttl = payload.get("pid"), payload.get("ttl_secs")
        if pid is None and ttl is None:
            return 400, error("A hold needs a process or a time.")
        if ttl is not None and not 0 < ttl <= MAX_HOLD_SECS:
            return 400, error("The time must be between 1 second and 30 days.")
        self.last_hold = max([self.last_hold, *(hold["id"] for hold in self.holds)]) + 1
        hold = {"id": self.last_hold, "reason": payload["reason"], "source": payload.get("source", "cli")}
        if pid is not None:
            hold["pid"] = pid
        if ttl is not None:
            hold["ends"] = time.monotonic() + ttl
        self.holds.append(hold)
        return 201, {"id": self.last_hold}


def serve_client(client, assets=None):
    """Serve the client for the network, or for its own computer when `assets` holds the built page."""

    class Handler(http.server.SimpleHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def __init__(self, *args, **kwargs):
            super().__init__(*args, directory=str(assets or Path(__file__).parent), **kwargs)

        def answer(self):
            body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
            path = urlsplit(self.path).path
            if path == "/__test":
                if self.command == "POST":
                    client.change(json.loads(body))
                return self.reply(200, {"calls": client.calls, "view": client.view()})
            with client.lock:
                client.calls.append({"method": self.command, "path": path, "local": assets is not None,
                                     "body": body.decode(errors="replace")})
                delay = client.delay
            time.sleep(delay)
            with client.lock:
                if client.mode == "off":
                    self.close_connection = True
                    return None
                return self.route(path, body)

        def route(self, path, body):
            if path == "/health":
                return self.reply(200, None)
            if path == "/health/secure":
                return self.reply(200 if self.signed("v1", path, b"") else 401, None)
            if path in ("/machines/turn-off", "/machines/turn-off/force") and self.command == "POST":
                if self.headers.get("Origin"):
                    return self.reply(403, None)
                if path.endswith("/force") and client.mode == "outdated":
                    return self.reply(404, None)
                if client.keys() and not self.signed("v1", path, b""):
                    return self.reply(401, None)
                return self.reply(*client.turn_off(path.endswith("/force")))
            if CONFIG_ROUTE.fullmatch(path) and client.mode != "outdated":
                refusal = self.refusal(path, body)
                return self.reply(*(refusal or client.configure(self.command, path, body)))
            if assets and self.command == "GET":
                return self.page(path)
            return self.reply(404, None)

        def refusal(self, path, body):
            if assets:
                host = self.headers.get("Host", "").rsplit(":", 1)[0]
                origin = self.headers.get("Origin")
                if host not in ("localhost", "127.0.0.1", "[::1]") or origin not in (None, f"http://{self.headers['Host']}"):
                    return 403, error("Open this page on the computer itself.")
                if body and not self.headers.get("Content-Type", "").startswith("application/json"):
                    return 403, error("Send JSON.")
                return None
            if not client.keys():
                return 403, error("This client has no key.", "key_missing")
            if not self.signed("v2", path, body):
                return 401, error("The signature is not valid.", "key_rejected")
            return None

        def signed(self, version, path, body):
            return client.signed(version, self.command, path, self.headers, body)

        def page(self, path):
            if path == "/":
                self.send_response(307)
                self.send_header("Location", "/local")
                self.send_header("Content-Length", "0")
                return self.end_headers()
            if path == "/local":
                self.path = "/index.html"
            elif not (assets / path.lstrip("/")).is_file():
                return self.reply(404, None)
            return super().do_GET()

        def reply(self, status, body):
            data = b"" if body is None else body.encode() if isinstance(body, str) else json.dumps(body).encode()
            self.send_response(status)
            if data:
                self.send_header("Content-Type", "text/plain" if isinstance(body, str) else "application/json")
            if status != 204:
                self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        do_GET = do_POST = do_PUT = do_DELETE = answer

        def log_message(self, *_args):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    threading.Thread(target=lambda: server.serve_forever(poll_interval=0.05), daemon=True).start()
    return server


def relay(method, path, body, machines_path):
    """Do the work of the proxy's keep-awake routes. Return None for every other route."""
    match = re.fullmatch(r"/api/machines/([^/]+)/(remote-turn-off|keep-awake|processes|holds(?:/[^/]+)?)", path)
    if not match:
        return None
    mac, action = unquote(match[1]), match[2]
    machine = next((m for m in json.loads(Path(machines_path).read_text()) if m["mac"] == mac), None)
    if machine is None:
        return 404, error(f"Machine {mac} not found")

    def send(version, client_path, payload=b""):
        timestamp, nonce = str(int(time.time())), encode(secrets.token_bytes(16))
        headers = {"Content-Type": "application/json"} if payload else {}
        if machine.get("shutdown_auth_key"):
            headers |= {"x-wakezilla-timestamp": timestamp, "x-wakezilla-nonce": nonce,
                        "x-wakezilla-signature": sign(machine["shutdown_auth_key"], version, method, client_path, timestamp, nonce, payload)}
        connection = http.client.HTTPConnection(machine["ip"], machine["turn_off_port"], timeout=5)
        try:
            connection.request(method, client_path, payload or None, headers)
            response = connection.getresponse()
            data = response.read()
            is_json = response.headers.get("Content-Type", "").startswith("application/json")
            return response.status, json.loads(data) if is_json else None
        finally:
            connection.close()

    try:
        if action == "remote-turn-off":
            force = bool(body) and json.loads(body).get("force", False)
            if not force:
                status, reply = send("v1", "/machines/turn-off")
                if status == 409 and reply["state"] == "busy":
                    return 409, {"message": f"{machine['name']} is still working", "state": "busy", "reasons": reply["reasons"]}
                force = status == 409
            if force:
                status, reply = send("v1", "/machines/turn-off/force")
            if status == 200:
                return 200, error(f"Sent turn-off request to {mac}")
            return 502, error(f"Failed to send turn-off request: {status}")
        if not (machine.get("shutdown_auth_key") and machine.get("turn_off_port") and machine.get("can_be_turned_off")):
            return 403, error("Set up the client of this machine first.", "key_missing")
        status, reply = send("v2", f"/{action}", body or b"")
    except (OSError, http.client.HTTPException):
        return 502, error("The machine did not answer.", "unreachable")
    if status == 404 and reply is None:
        return 501, error("The client on this machine is too old.", "outdated_client")
    if status == 401:
        return 502, error("The client refused the key. Check the key and the clock.", "key_rejected")
    return status, reply
