# Wakezilla 🦖

[![Crates.io](https://img.shields.io/crates/v/wakezilla)](https://crates.io/crates/wakezilla)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![CI](https://github.com/guibeira/wakezilla/actions/workflows/ci.yml/badge.svg)](https://github.com/guibeira/wakezilla/actions/workflows/ci.yml)

<p align="center">
  <img width="200" height="159" src="https://github.com/user-attachments/assets/e88f084b-47b8-467b-a5c6-d64327805792" alt="Wakezilla logo">
</p>

Wakezilla wakes machines on demand, forwards traffic to them, and can shut them
down again after a period of inactivity. Manage everything from a web dashboard,
terminal UI, or desktop tray.

[Documentation](https://wakezilla.dev/docs/) ·
[Installation](https://wakezilla.dev/docs/getting-started/installation/) ·
[Quick start](https://wakezilla.dev/docs/getting-started/quick-start/) ·
[Releases](https://github.com/guibeira/wakezilla/releases) ·
[Privacy policy](PRIVACY.md)

## Features

- Wake machines remotely with Wake-on-LAN.
- Forward TCP services and wake their target machine automatically.
- Manage machines, ports, activity, and network discovery from the web dashboard.
- Find TCP, HTTP and HTTPS services, review their names and ports, and add the selection to the dashboard.
- Use a responsive dashboard with light and dark themes, machine types, and inline editing.
- Configure the client from generated commands, verify the connection, or resume setup later.
- Shut down idle machines through authenticated proxy-to-client requests.
- Run the proxy and client as native system services.
- Select **View this PC** in the Windows or macOS tray to manage the client, copy its local IP, and search its local logs by text or date.
- Operate Wakezilla through the web, terminal UI, or desktop tray.

## How it works

Wakezilla's proxy runs on an always-on machine. When traffic reaches a configured
port, it wakes the target machine and forwards the connection. An optional client
service on the target machine enables authenticated remote and automatic shutdown.

Set a machine's inactivity period to `0` to disable automatic shutdown while keeping
client authentication and manual shutdown. The dashboard activity list covers the
current browser session. Per-service access history is available in each machine's dialog.

Machine discovery scans up to 1,024 IPv4 addresses per subnet on the selected
interface. On larger subnets it scans the `/22` block that contains the interface
address. The dashboard request times out after three minutes.

See [How Wakezilla works](https://wakezilla.dev/docs/getting-started/how-it-works/)
for the architecture, network flow, and deployment model.

## Keep a machine on while it works

The client service can refuse an automatic shutdown while the machine does work.
Manual shutdown stays possible, after a confirmation while work is active.

**Rules** name the programs that keep the machine on. Edit them in the **Keep
awake** tab of the dashboard, or on the machine itself from **Keep awake
settings...** in the tray. They are stored in `keep-awake.toml`, next to
`config.toml` (on Linux, `/etc/wakezilla/keep-awake.toml`):

```toml
grace_minutes = 10            # wait after the work ends
respect_system_locks = true   # systemd inhibitor locks, Linux only

[[process]]
name = "qbittorrent"
min_io_kbps = 50              # optional: only while it reads or writes

[[process]]
name = "python3"
args_contains = "backup.py"   # optional
```

A change from a screen applies at once. After you edit the file by hand, restart
the client service.

**`wakezilla hold`** protects a single job:

```bash
wakezilla hold -- rsync -a photos/ backup/   # until the command ends
wakezilla hold --pid 1234                    # until that process ends
wakezilla hold --for 2h                      # 90m, 2h, 1h30m, up to 30 days
wakezilla hold --list
wakezilla hold --release 3
```

The command does not start if the hold cannot be added. Only the program name is
sent as the reason, never its arguments; `--reason` replaces it.

**Update the proxy first, then the clients.** An old proxy reads a refusal as an
error and does not try again until the next access.

Known limits:

- Holds are kept in memory. A restart of the client service removes them.
- `min_io_kbps` sees disk use only, not network use.
- A command that moves to the background ends its hold.
- The end of a job can take up to 15 seconds to be noticed.
- Program names and reasons cross the network over HTTP without encryption.
- Another reverse proxy on the machine can expose the local settings page.
- Any user on the machine can change the rules and holds.
- When `keep-awake.toml` is a link, the screens show the rules but do not save them.
- Run `wakezilla hold` on the host, not in a container.
- On Windows, name batch files in full, such as `npm.cmd`.
- A timed hold does not count down while the machine is suspended.
- The proxy pages have no login. Anyone who can open them can change the rules
  and turn a machine off. Keep the proxy on a trusted network.

## Get started

Use the documentation for current platform requirements, installers, Docker,
service setup, and the first machine configuration:

1. [Install Wakezilla](https://wakezilla.dev/docs/getting-started/installation/).
2. Follow the [quick start](https://wakezilla.dev/docs/getting-started/quick-start/).
3. Open the [web dashboard guide](https://wakezilla.dev/docs/guides/web-dashboard/).

### Docker on Linux

Docker Hub releases are built for `linux/amd64` and `linux/arm64`. To pin a
deployment, use `guibeira/wakezilla:<version>`. The `latest` tag tracks stable
releases.

```bash
docker run -d --name wakezilla --network host \
  -v wakezilla-data:/opt/wakezilla guibeira/wakezilla:latest
```

Open the dashboard on port `3000` of the Docker host. Host networking on Linux
gives the scanner access to the host's LAN interfaces and lets Wake-on-LAN send
broadcasts on the LAN. On Unraid, choose **Host** as the network type. In the
dashboard, select the interface with your LAN address. Standard Docker bridge
networking limits ARP discovery to the container network.

**Docker Desktop on macOS and Windows** supports the dashboard and manual
machine entry. Even with [host networking](https://docs.docker.com/engine/network/drivers/host/#limitations)
enabled, ARP discovery cannot see devices on the physical LAN. Wake-on-LAN
broadcasts may also stay inside the virtual network.

## Docs

[Read the Wakezilla documentation](https://wakezilla.dev/docs/).

### Log timestamps

Wakezilla writes RFC 3339 timestamps in the system's local time zone. On Linux,
including Docker, set `TZ` to an IANA time zone such as `Etc/UTC`,
`America/Sao_Paulo`, or `Asia/Kathmandu` to choose a zone.

Set `WAKEZILLA__LOG__TIMESTAMP_FORMAT` to a [strftime pattern](https://docs.rs/chrono/latest/chrono/format/strftime/)
to customize how timestamps appear. An unset or empty value uses RFC 3339.
Keep the default format on client services that use the desktop log viewer's
time and level columns or date filters.

For Docker Compose, add these values to the Wakezilla service's `environment` section.

```yaml
environment:
  TZ: "America/Sao_Paulo"
  WAKEZILLA__LOG__TIMESTAMP_FORMAT: "%d/%m/%Y %H:%M:%S%.3f %:z"
```

## Development

Wakezilla is a Rust workspace with a Leptos frontend. Run Rust tooling directly:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --skip test_scan_network_basic
```

For local development, start the frontend from `frontend/` with `trunk serve`
and run the proxy from the repository root with `cargo run --bin wakezilla -- proxy-server`.
Trunk listens on `0.0.0.0:8080` and forwards `/api/` to the proxy on port `3000`.
The frontend uses the browser's origin, so it also works from another machine.

Build both desktop executables with `cargo build --locked --features client-window --bins`.
Run `cargo run --locked --features client-window --bin wakezilla-tray -- --manage-client` to open the locally built client window.

Run the Playwright E2E suite in its pinned browser container:

```bash
(cd frontend && NO_COLOR=true trunk build --release)
WAKEZILLA_USE_PREBUILT_FRONTEND=1 cargo build --locked --bin wakezilla
docker build -t wakezilla-e2e tests/e2e
docker run --rm --ipc=host --network host --user "$(id -u):$(id -g)" \
  -e CI=true -v "$PWD:/workspace" wakezilla-e2e
```

Each test starts a separate backend with temporary data and local HTTP, HTTPS,
TCP, and authenticated client fixtures. Tests cover onboarding, discovery,
metadata, editing, activity filters, and desktop/mobile layouts. The HTML report,
failure screenshots, and traces are saved under `target/playwright-report` and
`target/playwright-results`.

To serve the frontend inside the Rust binary, first run `trunk build --release`
from `frontend/`, then build the server with `cargo build --release`. Debug requests
for `/` redirect to Trunk on port `8080` using the request host, so development also
works from another machine. Use `WAKEZILLA_USE_PREBUILT_FRONTEND=1` for backend
checks that must reuse the compiled assets.

The skipped scanner test sends real requests on the local network. Run it separately
only when a live scan is intended. Desktop tray checks with `--all-features` require
the platform's GTK dependencies on Linux.

The release workflow publishes images using the `DOCKERHUB_TOKEN` repository
secret, which needs write access to `guibeira/wakezilla` on Docker Hub.

Issues and pull requests are welcome. Please include tests for behavior changes
and keep the standard checks green.

## Security

Wakezilla is designed primarily for trusted networks. Client shutdown requests
can be authenticated, but access to the dashboard and API must be restricted
separately. Review the [security guide](https://wakezilla.dev/docs/reference/security/)
before exposing Wakezilla outside a private network.

## License

Wakezilla is available under the [MIT License](LICENSE).
