#!/usr/bin/env python3
"""Run the built dashboard and real API against disposable local HTTP/TLS services."""

import argparse
import base64
import html
import http.server
import json
import os
import signal
from pathlib import Path
import socket
import socketserver
import ssl
import subprocess
import threading
import time
import urllib.error
import urllib.request

import keep_awake

# Turn this off when the real proxy has the keep-awake routes.
FAKE_KEEP_AWAKE_PROXY = os.environ.get("WAKEZILLA_E2E_FAKE_KEEP_AWAKE_PROXY", "1") == "1"
LONG_DESCRIPTION = ("Metrics & logs for your home. " + "Track service health, network traffic, and resource use across all your machines. " * 8).strip()


def free_ports(count):
    reservations = []
    try:
        for _ in range(count):
            sock = socket.socket()
            sock.bind(("127.0.0.1", 0))
            reservations.append(sock)
        return [sock.getsockname()[1] for sock in reservations]
    finally:
        for sock in reservations:
            sock.close()


def service(name, title, status=200, gate=None, tls=None, page=True):
    favicon = (Path(__file__).resolve().parents[3] / "tests/fixtures/discovery/favicon.png").read_bytes()
    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        def do_GET(self):
            if gate is not None:
                gate.wait()
            icon_request = self.path.split("?", 1)[0] in ["/assets/favicon.png", "/favicon.ico"]
            marker = "<script>window.grafanaBootData={};</script>" if name == "Grafana" else ""
            description = html.escape(LONG_DESCRIPTION, quote=True) if title == "Operations &amp; Monitoring" else f"{name} service description."
            body = (favicon if page else b"Not found") if icon_request else (f"<!doctype html><title>{title}</title><meta name='description' content='{description}'><link rel='icon' href='/assets/favicon.png'>{marker}<h1>{name} local fixture</h1>".encode() if page else b"Ollama is running")
            try:
                self.send_response((200 if page else 404) if icon_request else status)
                self.send_header("Content-Type", "image/png" if icon_request and page else ("text/html; charset=utf-8" if page else "text/plain"))
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError, ssl.SSLError):
                pass

        def log_message(self, *_args):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    if tls:
        server.socket = tls.wrap_socket(server.socket, server_side=True)
    threading.Thread(target=lambda: server.serve_forever(poll_interval=0.05), daemon=True).start()
    return server


def tcp_service():
    class Handler(socketserver.BaseRequestHandler):
        def handle(self):
            try:
                self.request.settimeout(3)
                data = self.request.recv(4096)
                if data:
                    self.request.sendall(b"WAKEZILLA-TCP:" + data)
            except (OSError, TimeoutError):
                pass
    server = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    server.server_port = server.server_address[1]
    threading.Thread(target=lambda: server.serve_forever(poll_interval=0.05), daemon=True).start()
    return server


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", default="target/service-discovery-e2e")
    parser.add_argument("--empty", action="store_true", help="Start with no machines for onboarding tests")
    parser.add_argument("--activity", action="store_true", help="Seed services and access times for activity filter checks")
    parser.add_argument("--keep-awake", action="store_true", help="Seed machines whose client has the keep-awake routes")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[3]
    output = (root / args.output).resolve()
    output.mkdir(parents=True, exist_ok=True)
    assets = Path(os.environ.get("WAKEZILLA_E2E_ASSETS", root / "target/frontend-dist"))
    binary = Path(os.environ.get("WAKEZILLA_E2E_BINARY", root / "target/debug/wakezilla"))
    if not (assets / "index.html").is_file() or not binary.is_file():
        raise SystemExit("Build the frontend and target/debug/wakezilla first.")

    fixtures = root / "tests/fixtures/discovery"
    certificate = output / "test-certificate.pem"
    certificate.write_text(ssl.DER_cert_to_PEM_cert((fixtures / "certificate.der").read_bytes()))
    key = output / "test-private-key.pem"
    subprocess.run(["openssl", "pkey", "-inform", "DER", "-in", str(fixtures / "private-key.der"), "-out", str(key)], check=True, capture_output=True)
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(certificate, key)
    slow_gate = threading.Event()
    servers = {
        "grafana": service("Grafana", "Grafana"),
        "metadata": service("Grafana", "Operations &amp; Monitoring"),
        "tcp": tcp_service(),
        "ollama": service("Ollama", "", page=False),
        "jellyfin": service("Jellyfin", "Jellyfin"),
        "home_assistant": service("Home Assistant", "Home Assistant", status=401),
        "portainer": service("Portainer", "Portainer", tls=tls),
        "unknown": service("Internal dashboard", "Internal dashboard"),
        "plex": service("Plex", "Plex Web"),
        "slow": service("Slow service", "Slow service", gate=slow_gate),
    }
    ports = {name: server.server_port for name, server in servers.items()}
    backend_port, frontend_port, empty_port, *local_ports = free_ports(54)
    machines = [
        {"name": name, "mac": f"02:00:00:00:10:0{index+1}", "ip": "127.0.0.1", "machine_type": "nas",
         "description": "Disposable integration fixture", "turn_off_port": empty_port, "can_be_turned_off": False,
         "inactivity_period": 0, "port_forwards": [{"name": "Plex", "local_port": local_ports[index], "target_port": ports["plex"]}]}
        for index, name in enumerate(["NAS desktop", "NAS mobile", "NAS compact"])
    ]
    machines_path = output / "machines.json"
    if args.empty:
        machines = []
    activity_anchor = int(time.time() // 3600) * 3_600_000
    activity_history = {}
    if args.activity:
        machine = dict(machines[0], name="Activity test machine")
        machine["port_forwards"] = [
            {"name":name, "local_port":local_ports[index], "target_port":ports[target], "protocol":protocol}
            for index,(name,target,protocol) in enumerate([("Plex","plex","http"),("Grafana","grafana","http"),("SSH","tcp","tcp")])
        ]
        machines = [machine]
        timestamps = [
            [activity_anchor-40*86_400_000,activity_anchor-7_200_000,activity_anchor-3_600_000,activity_anchor-3_600_000+59_999],
            [activity_anchor-3_600_000,activity_anchor-1_800_000,activity_anchor],
            [activity_anchor-10*86_400_000],
        ]
        activity_history = {f"{machine['mac']}-{service['local_port']}": [time if (index==0 and item<2) or index==2 else {"timestamp_ms":time,"client_ip":"192.0.2.10" if index==0 else "2001:db8::1"} for item,time in enumerate(times)] for index,(service,times) in enumerate(zip(machine["port_forwards"],timestamps))}
    (output / "access-history.json").write_text(json.dumps(activity_history))
    machines_path.write_text(json.dumps(machines, indent=2))
    progress_path = machines_path.with_suffix(".onboarding.json")
    progress_path.unlink(missing_ok=True)

    def client_keys():
        machines = json.loads(machines_path.read_text())
        return [m["shutdown_auth_key"] for m in machines if m.get("turn_off_port") == client_server.server_port and m.get("shutdown_auth_key")]

    client = keep_awake.FakeClient("test-host", client_keys)
    client_server = keep_awake.serve_client(client)
    local_server = keep_awake.serve_client(client, assets)
    if args.keep_awake:
        # Each machine reaches the same client. Only the first one has its key.
        machines = [
            {"name": name, "mac": f"02:00:00:00:20:0{index+1}", "ip": "127.0.0.1", "machine_type": "server", "description": None,
             "turn_off_port": client_server.server_port, "can_be_turned_off": True, "inactivity_period": 0, "port_forwards": [],
             "shutdown_auth_key": base64.urlsafe_b64encode(os.urandom(32)).rstrip(b"=").decode() if index == 0 else None,
             "shutdown_auth_verified": index == 0}
            for index, name in enumerate(["Ubuntu", "Machine without key"])
        ]
        machines_path.write_text(json.dumps(machines, indent=2))
    metadata = {"fixture_pid": os.getpid(), "frontend_port": frontend_port, "backend_port": backend_port, "empty_port": empty_port,
                "ports": ports, "local_ports": local_ports[3:], "machines": machines, "client_port": client_server.server_port,
                "client_control_url": f"http://127.0.0.1:{client_server.server_port}/__test", "local_url": f"http://127.0.0.1:{local_server.server_port}",
                "long_description": LONG_DESCRIPTION, "activity_anchor": activity_anchor}
    (output / "fixture.json").write_text(json.dumps(metadata, indent=2))
    env = dict(os.environ, WAKEZILLA__STORAGE__MACHINES_DB_PATH=str(machines_path),
               WAKEZILLA__STORAGE__ACCESS_HISTORY_PATH=str(output / "access-history.json"),
               WAKEZILLA__DISCOVERY__REQUEST_TIMEOUT_MS="60000", WAKEZILLA__DISCOVERY__CONNECT_TIMEOUT_MS="500")
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    log = (output / "backend.log").open("wb")
    backend = subprocess.Popen([str(binary), "--no-update-check", "proxy-server", "--port", str(backend_port)], cwd=root, env=env, stdout=log, stderr=log)

    class Dashboard(http.server.SimpleHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        def __init__(self, *handler_args, **kwargs):
            super().__init__(*handler_args, directory=str(assets), **kwargs)

        def do_GET(self):
            if self.path.startswith("/api/"):
                self.proxy()
            else:
                if not (assets / self.path.lstrip("/").split("?", 1)[0]).is_file():
                    self.path = "/index.html"
                super().do_GET()

        def proxy(self):
            length = int(self.headers.get("Content-Length", "0"))
            body = self.rfile.read(length) if length else None
            if FAKE_KEEP_AWAKE_PROXY and self.fake_keep_awake_proxy(body):
                return
            request = urllib.request.Request(f"http://127.0.0.1:{backend_port}{self.path}", data=body, method=self.command,
                                             headers={"Content-Type": self.headers.get("Content-Type", "application/json")})
            try:
                response = opener.open(request, timeout=15)
            except urllib.error.HTTPError as error:
                response = error
            data = response.read()
            if self.path.startswith("/api/service-scans/") and response.code == 200:
                # Release only after the worker has reached its terminal state.
                # An accepted Cancelling reply can arrive while probes still run.
                if json.loads(data).get("state") in ("cancelled", "completed", "failed"):
                    slow_gate.set()
            self.send_response(response.code)
            self.send_header("Content-Type", response.headers.get("Content-Type", "application/json"))
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def fake_keep_awake_proxy(self, body):
            reply = keep_awake.relay(self.command, self.path, body, machines_path)
            if reply is None:
                return False
            status, value = reply
            data = b"" if value is None else json.dumps(value).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            if status != 204:
                self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return True

        do_POST = proxy
        do_PUT = proxy
        do_DELETE = proxy

        def log_message(self, *_args):
            pass

    try:
        for _ in range(100):
            if backend.poll() is not None:
                raise SystemExit("Backend exited; inspect the fixture backend.log.")
            try:
                opener.open(f"http://127.0.0.1:{backend_port}/api/machines", timeout=1).close()
                break
            except OSError:
                time.sleep(0.1)
        else:
            raise SystemExit("Backend did not start.")
        print(json.dumps({"url": f"http://127.0.0.1:{frontend_port}", "metadata": str(output / "fixture.json")}), flush=True)
        http.server.ThreadingHTTPServer(("127.0.0.1", frontend_port), Dashboard).serve_forever()
    finally:
        slow_gate.set()
        backend.terminate()
        try:
            backend.wait(timeout=5)
        except subprocess.TimeoutExpired:
            backend.kill()
        log.close()
        for server in servers.values():
            server.shutdown()
        client_server.shutdown()
        local_server.shutdown()


if __name__ == "__main__":
    def stop(_signal, _frame):
        raise KeyboardInterrupt

    signal.signal(signal.SIGTERM, stop)
    try:
        main()
    except KeyboardInterrupt:
        pass
