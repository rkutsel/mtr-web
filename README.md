# Distributed MTR

## TLDR

Continuous MTR from many places at once. Agents trace, one server shows routes, latency, loss and changes.

```sh
git clone https://github.com/rkutsel/mtr-web.git && cd mtr-web
```

**Just the CLI** (needs Rust)

```sh
cargo install --path crates/mtr-agent --locked
mtr-agent trace 1.1.1.1
```

If `mtr-agent` is not found, add `~/.cargo/bin` to your PATH. On Linux, run `sudo setcap cap_net_raw+ep "$(command -v mtr-agent)"` before tracing.

**Full demo** (needs Docker)

```sh
docker compose -f deploy/docker/compose.stack.yml up -d --build
```

1. Open <http://127.0.0.1:8080> and log in as `admin` / `demo-change-me`
2. Agents > Add agent, then copy the join command
3. Run it in a demo agent, without the leading `sudo`: `docker compose -f deploy/docker/compose.stack.yml exec agent-paris <join command>`
4. Targets > Add target, enter `1.1.1.1`

Local demo only. For real use see [Production server](#production-server) and [Agents on Linux](#production-agents-on-linux-vms).

## Overview

Distributed MTR (traceroute + ping) monitoring. Small agents run on hosts in
different networks and continuously trace the paths to the targets you choose.
A central server collects the results, detects route and latency changes, and
serves a web UI with a fleet overview, per-target latency and loss history,
path graphs, a map of agents, and live on-demand MTR from any agent.

```
 Browser (React SPA) --HTTP JSON + SSE--> +-----------------------------+ <-- gRPC Session over mTLS -- mtr-agent (region A)
                                          | mtr-server                  | <-- agent-initiated, NAT-safe -- mtr-agent (region B)
                                          |  axum  :8080 (UI + API)     | <-- ...                      -- mtr-agent (region N)
                                          |  tonic :8443 (agents, mTLS) |     each agent: trippy-core probes
                                          |  Postgres (fleet view)      |     + local SQLite (source of truth)
                                          +-----------------------------+
```

* **Agents dial out.** The server never connects to an agent. Agents work
  behind NAT with no inbound ports. Everything the server sends (target
  configuration, ad-hoc MTR requests, detail queries) travels on the
  bidirectional `Session` stream the agent opened.
* **Agent** (`mtr-agent`) probes with trippy-core. It keeps full per-hop detail
  in a local SQLite database and ships run summaries, new paths and route
  changes through a durable outbox (at-least-once, resumable).
* **Server** (`mtr-server`) is one binary. It serves gRPC for agents, REST and
  SSE for the UI, stores the fleet view in Postgres, and embeds the built web UI.
* **Web UI** (`web/`) is React + Vite + TypeScript.

Documentation: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) (protocol, schema,
REST API, security model), [docs/research/vxlan-evpn.md](docs/research/vxlan-evpn.md)
(what VXLAN/EVPN data-center fabrics would need),
[deploy/docker/README.md](deploy/docker/README.md) (images, demo stack, container
privileges).

## Contents

1. [Requirements](#requirements)
2. [Try it in five minutes](#try-it-in-five-minutes)
3. [Development setup](#development-setup)
4. [Production server](#production-server)
5. [Production agents on Linux VMs](#production-agents-on-linux-vms)
6. [Verify and operate](#verify-and-operate)
7. [Troubleshooting](#troubleshooting)
8. [Configuration reference](#configuration-reference)
9. [Security model](#security-model)
10. [Project layout](#project-layout)
11. [License](#license)

## Requirements

### Per role

| Role | Needs |
|---|---|
| Developer machine (macOS or Linux) | Rust stable with edition 2024 support (1.94 or newer) via [rustup](https://rustup.rs). Node 22.22.2 or newer and npm. Docker with the compose plugin (dev Postgres, `scripts/e2e.sh`, image builds). `curl`, `jq`, `python3` (the e2e scripts use them). `openssl` for checking CA fingerprints. |
| Server host | Linux x86_64 or arm64, or any host that runs Docker. Postgres 17 (the compose files use `postgres:17-alpine`). A TLS reverse proxy for the UI. About 355 B of Postgres per run summary including indexes, see [Retention and storage](#retention-and-storage). |
| Agent VM | Linux x86_64 or arm64 with systemd (or Docker). `CAP_NET_RAW` for the agent (the systemd unit grants it). A glibc-based distribution, because the supplied images build on Debian 12. Time sync (chrony or systemd-timesyncd). No inbound ports. |

### Network

| From | To | Port | Why |
|---|---|---|---|
| Browser | Server (or reverse proxy) | TCP 443 behind a proxy, TCP 8080 in development | UI, REST API and SSE. |
| Agent | Server | TCP 8443 | gRPC `Session` over mTLS. The only long-lived connection. Do not put a TLS-terminating proxy in front of it. |
| Agent (enroll only) | Server or proxy | TCP 80, 443 or 8080 | `enroll` downloads the CA from `--ca-url` (`/api/v1/ca.pem`). The download is verified against `--ca-sha256` before it is trusted, so plain `http://` is acceptable. Then `enroll` calls the gRPC port once to exchange the token for a client certificate. |
| Agent | Probe targets | ICMP, UDP or TCP as configured | The measurements. |
| Agent | DNS resolver | UDP/TCP 53 | Resolves target names and, unless you pass `--no-asn-lookup`, looks up origin ASNs through Team Cymru DNS. |
| Server | Postgres | TCP 5432 (5433 in the dev compose file) | Fleet view storage. |
| Browser | `https://demotiles.maplibre.org/style.json` | TCP 443 | Basemap of the agent map. Without it the map stays blank and the rest of the UI works. The map also needs WebGL. |

Nothing connects to an agent. Agents need no inbound ports.

## Try it in five minutes

### A. One script, real binaries

```sh
scripts/e2e.sh --keep-running
```

The script needs Docker (running), `curl`, `jq`, `python3`, `cargo` and `npm`.
Run `source ~/.cargo/env` first if `cargo` is not on your path.

What it does:

1. Starts the dev Postgres from `deploy/docker-compose.yml` if needed and creates a
   throwaway database named `mtr_e2e_<timestamp>_<pid>` in it.
2. Builds the web UI and the debug binaries (`target/debug/mtr-server`,
   `target/debug/mtr-agent`).
3. Starts the server on free local ports and an agent, enrolls the agent, and
   checks the REST, SSE and UI contract (PASS/FAIL per check).
4. With `--keep-running` and no failures, leaves the server and agent running
   and prints this block:

```
Stack left running (stop with: kill <server pid> <agent pid>):
  UI:        http://127.0.0.1:<port>/
  API:       ...
  gRPC:      https://localhost:<port>
  login:     admin / <password>
  database:  postgres://mtr:mtr@localhost:5433/mtr_e2e_...
  data dir:  <temp dir>
  logs:      <temp dir>/server.log <temp dir>/agent.log
```

Open the UI URL and log in with the printed credentials. To stop, run the
`kill` command it printed. The temp directory and the throwaway database stay
behind. Remove them when you are done:

```sh
rm -rf <data dir printed above>
docker compose -f deploy/docker-compose.yml exec postgres psql -U mtr -d postgres -c 'DROP DATABASE "<database name printed above>"'
```

Other flags: `--skip-build` reuses existing build outputs. Set
`MTR_ADMIN_PASSWORD=x` to use a fixed admin password. Without outbound ICMP the
script traces only `127.0.0.1` and prints a note.

### B. Containerised demo

Needs Docker with the compose plugin. No Rust or Node needed.

```sh
docker compose -f deploy/docker/compose.stack.yml up -d --build
```

This builds both images and starts Postgres, the server and two agents
(`agent-paris`, `agent-dublin`) on a private network. The first build takes a
few minutes.

1. Open <http://127.0.0.1:8080> and log in as `admin` with `demo-change-me`.
2. Open Agents, click Add agent, and copy the join command.
3. Run it in each agent container. The agents wait until they are enrolled:

```sh
docker compose -f deploy/docker/compose.stack.yml exec agent-paris \
  mtr-agent enroll --server https://server:8443 \
  --ca-url http://server:8080/api/v1/ca.pem --ca-sha256 <hex> --token <secret> --region eu-west-3
```

A single-use token works for one agent only. Create a second token for
`agent-dublin`.

4. Open Targets, click Add target, enter a host, and tick both agents.

Stop and remove everything, including volumes:

```sh
docker compose -f deploy/docker/compose.stack.yml down -v
```

The demo allows private targets and uses default passwords. Do not use it in
production. See [deploy/docker/README.md](deploy/docker/README.md) for details.

## Development setup

These steps start from a fresh clone on macOS or Linux:

```sh
git clone https://github.com/rkutsel/mtr-web.git
cd mtr-web
```

### 1. Toolchains

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source ~/.cargo/env
```

Install Node 22.22.2 or newer with your usual tool. For example `brew install node@22`,
or `nvm install 22` if you already use [nvm](https://github.com/nvm-sh/nvm).
Use the `source` line in every new shell, or add it to your shell profile.

### 2. Postgres

```sh
docker compose -f deploy/docker-compose.yml up -d
docker compose -f deploy/docker-compose.yml ps
```

This starts Postgres 17 on `localhost:5433` with user, password and database all
set to `mtr`. Wait until the status shows `healthy`. The server's default
`MTR_DATABASE_URL` already points at it.

### 3. Web dependencies and UI build

```sh
(cd web && npm install && npm run build)
```

The server embeds `web/dist` at compile time. Build the UI before the server.
Without it `/` serves a short page that says the UI is not built.

### 4. Build and run the server

```sh
source ~/.cargo/env
cargo build -p mtr-server -p mtr-agent
MTR_ALLOW_PRIVATE_TARGETS=true ./target/debug/mtr-server
```

Start the server from the repository root every time. The UI and API listen on
`:8080` and the agent gRPC endpoint on `:8443`. Migrations run at start-up.
`MTR_ALLOW_PRIVATE_TARGETS=true` lets you trace loopback and LAN addresses. Leave
it out if you trace only public hosts.

### 5. Find the admin password and log in

Set `MTR_ADMIN_PASSWORD` before the first start to choose the password. Without
it the server generates one on the first start and writes it once to a file:

```sh
cat ./data/server/admin-password.txt
```

The path is `<MTR_DATA_DIR>/admin-password.txt` (mode 0600). The server never logs
the password. If it cannot write the file, it prints the password once to
stderr. Open <http://localhost:8080> and log in as `admin`. Delete the file once
you have signed in. To choose your own password, click Change password at the
bottom of the navigation. That signs you out everywhere else.

### 6. Add an agent from the UI

1. Open Agents and click Add agent.
2. Enter a token name (required). The lifetime and max uses fields are
   optional. Create the token. It is single use and expires after 24 hours by
   default. The secret is shown once.
3. Copy the join command and run it in a second terminal, in the repository root.
   Replace `mtr-agent` with `./target/debug/mtr-agent`:

```sh
./target/debug/mtr-agent enroll --server https://localhost:8443 \
  --ca-url http://localhost:8080/api/v1/ca.pem --ca-sha256 <hash> --token <secret>
```

The command downloads the CA from `--ca-url`, checks its SHA-256 against
`--ca-sha256`, then exchanges the token for a client certificate. It stores the
identity in the data directory (`./data/agent` by default, see the note below).
Later runs need no token.

### 7. Run the agent

macOS (unprivileged ICMP works without root):

```sh
./target/debug/mtr-agent run --privilege-mode unprivileged --allow-private-targets
```

Linux needs raw sockets. Unprivileged ICMP does not work on Linux. Give the
binary `CAP_NET_RAW`, then run it as your user:

```sh
sudo setcap cap_net_raw+ep ./target/debug/mtr-agent
./target/debug/mtr-agent run --allow-private-targets
```

`cargo build` removes the capability, so repeat the `setcap` after each build.
As an alternative, run as root with an explicit data directory:

```sh
sudo ./target/debug/mtr-agent run --data-dir ./data/agent --allow-private-targets
```

The explicit `--data-dir` matters. On Linux a root process defaults to
`/var/lib/mtr-agent`, not `./data/agent`. Root also leaves root-owned files in
`./data/agent`.

Leave out `--allow-private-targets` if you trace only public hosts. See
[Privilege modes](#privilege-modes) for what each mode can do.

### 8. Add a target and see data

1. Open Targets and click Add target.
2. Enter a host (for example `1.1.1.1`), keep ICMP, tick your agent (or "Run on
   all agents"), and save. The minimum interval is 10 seconds.
3. Open Overview. Within one interval the agent shows as Online and the target
   shows latency and loss. Open the target to see the latency chart, the path
   graph and route changes. Use the live MTR page to run an on-demand trace.

`./target/debug/mtr-agent status` prints identity, certificate expiry, config
version and outbox backlog. `./target/debug/mtr-agent trace 1.1.1.1` runs one MTR
locally and needs no server.

Data locations are relative to the current directory: `./data/server` (the `ca/`
directory with the CA and the gRPC server certificate, and the admin password
file) and `./data/agent` (identity, SQLite history).
Start the binaries from the same directory every time, or set `MTR_DATA_DIR` and
`MTR_AGENT_DATA_DIR` (or `--data-dir`) to absolute paths.

### Dev loop

```sh
(cd web && npm run dev)
```

Vite serves the UI on <http://localhost:5173> and proxies `/api` and `/healthz`
to the server on `localhost:8080`. UI edits reload without a Rust rebuild. For
server changes run `cargo run -p mtr-server`. It compiles without `web/dist` and
then serves a page that says the UI is not built. Set `MTR_WEB_DIR=web/dist` to
make the server serve the built files from disk.

### Checks

```sh
source ~/.cargo/env
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
(cd web && npm run typecheck && npm run lint && npm test && npm run build)
(cd web && npx playwright install chromium && npm run e2e)
scripts/e2e.sh
scripts/linux-check.sh
```

| Check | What it covers |
|---|---|
| `cargo test --workspace` | Rust unit and integration tests. The server tests need the dev Postgres from step 2. They connect to `postgres://mtr:mtr@localhost:5433/mtr` unless you set `MTR_TEST_DATABASE_URL`, and create and drop their own databases there. |
| `npm run e2e` | Playwright browser tests against the built UI with a mocked API. |
| `scripts/e2e.sh` | Real server, real agent, real Postgres on one machine. Needs Docker. On Linux the agent needs raw sockets, see the notes at the top of the script. |
| `scripts/linux-check.sh` | Builds the Docker images, runs the demo stack, enrolls and traces, and boots the systemd unit in a container. Flags: `--skip-build`, `--no-systemd`, `--strict` (fail on known limitations), `--keep`. Removes what it creates. |

CI (`.github/workflows/ci.yml`) runs all of these except `scripts/linux-check.sh` on
every pull request and on `main`. For a dependency advisory scan run
`cargo install cargo-audit && cargo audit`.

## Production server

Run one server instance. The CA files, the login and enrollment rate limits and
the live agent sessions belong to a single process. Do not point two servers at
one Postgres database. Agents replay their outbox after a restart, so a short
outage loses no data.

### Build

Release binary (build the UI first):

```sh
source ~/.cargo/env
(cd web && npm ci && npm run build)
cargo build --release --locked -p mtr-server
```

The result is `target/release/mtr-server`. The UI is inside the binary.

Docker image (builds the UI and the server in one step):

```sh
docker build -f deploy/docker/Dockerfile.server -t mtrapp-server .
```

The image runs as uid 10001, keeps its data in the volume `/var/lib/mtr-server`,
exposes 8080 and 8443, and has a health check on `/healthz`.

### Postgres

Create a database and a user. The server creates all tables itself.

```sh
sudo -u postgres psql -c "CREATE USER mtr WITH PASSWORD '<password>'"
sudo -u postgres psql -c "CREATE DATABASE mtr OWNER mtr"
```

Use a strong password and restrict access to the server host. The connection URL
looks like `postgres://mtr:<password>@db.internal:5432/mtr`.

### Minimal environment

| Variable | Set it to |
|---|---|
| `MTR_DATABASE_URL` | The Postgres URL above. |
| `MTR_HTTP_ADDR` | `127.0.0.1:8080` when the reverse proxy runs on the same host. The default `0.0.0.0:8080` serves the UI over plain HTTP on every interface. Under Docker keep the default and publish the port on `127.0.0.1` only. |
| `MTR_DATA_DIR` | An absolute, persistent path. Holds `ca/` (the CA and the gRPC certificate) and the admin password file. |
| `MTR_ADMIN_PASSWORD` | A password for the first start. Omit it to have the server generate one. It matters only while the users table is empty. |
| `MTR_PUBLIC_URL` | `https://mtr.example.com`. The base URL agents use to download the CA. |
| `MTR_GRPC_PUBLIC_URL` | `https://mtr.example.com:8443`. The URL agents dial. |
| `MTR_GRPC_TLS_NAMES` | Every DNS name or IP agents dial, comma-separated (`mtr.example.com`). The gRPC certificate is issued for these names. |
| `MTR_TRUSTED_PROXIES` | The IPs or CIDRs of your reverse proxy (`127.0.0.1`). |

Set `MTR_PUBLIC_URL`, `MTR_GRPC_PUBLIC_URL` and `MTR_GRPC_TLS_NAMES` before you
create the first enrollment token. The join command embeds these values.

### TLS and reverse proxy for the UI

Put the HTTP port behind a TLS reverse proxy. Example `Caddyfile`:

```
mtr.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

* Set `MTR_PUBLIC_URL` to the public `https://` URL.
* Set `MTR_TRUSTED_PROXIES` to the proxy address. The server then reads
  `X-Forwarded-For` and `X-Forwarded-Proto` only from that peer. The login rate
  limit (10 failed attempts per 60 seconds per client IP) then sees real client
  IPs. Without it all users share the proxy IP and lock each other out.
* `MTR_COOKIE_SECURE` defaults to auto. The session cookie gets `Secure` when
  the request carries `X-Forwarded-Proto: https` from a trusted proxy. Set it to
  `true` or `false` to force a value.
* Have the proxy add `Strict-Transport-Security`.
* The proxy must not buffer SSE (`text/event-stream`) responses.

### Expose the gRPC port

Agents connect directly to `MTR_GRPC_ADDR` (default `0.0.0.0:8443`) with mutual
TLS. Open TCP 8443 to the agents in the host firewall and cloud security group.
Do not terminate TLS in front of it. A proxy that terminates TLS breaks client
certificate authentication. A plain TCP pass-through works.

Agents verify the server certificate against the CA and the name in `--server`.
That name must appear in `MTR_GRPC_TLS_NAMES`. The server re-issues its gRPC
certificate when the name list changes. Restart the server after you edit it.

### Data directory and CA backup

`MTR_DATA_DIR` holds `ca/` and, if the server generated the admin password,
`admin-password.txt`. The `ca/` directory contains the internal CA and the gRPC
server certificate and key. `ca.key.pem` and `server.key.pem` are secret. Agents
pin the CA by its SHA-256. Back up `ca/` together with the Postgres database,
and keep the backup private.

For the Docker volume from [Run under Docker](#run-under-docker), back up and
restore `ca/` with `tar` in a throwaway container. Stop the server before a
restore.

```sh
docker run --rm --user 0 -v mtr-server-data:/d -v "$PWD":/bk --entrypoint tar \
  mtrapp-server czf /bk/ca.tgz -C /d ca
docker run --rm --user 0 -v mtr-server-data:/d -v "$PWD":/bk --entrypoint sh \
  mtrapp-server -c 'tar xzf /bk/ca.tgz -C /d && chown -R 10001:10001 /d/ca'
```

Certificate lifetimes:

| Certificate | Valid for | Renewal |
|---|---|---|
| CA | 10 years | None. After expiry the server refuses to start. Set `MTR_CA_REGENERATE=true` once and re-enroll every agent. Plan this before year 10. |
| gRPC server certificate | 1 year | At server start-up only, when it is missing, within 30 days of expiry, or when `MTR_GRPC_TLS_NAMES` changed. |
| Agent client certificate | 30 days (`MTR_AGENT_CERT_DAYS`) | Automatic over the session. |

The server checks its gRPC certificate only at start-up. A running server never
renews it. A server that runs for more than a year without a restart serves an
expired certificate and every agent fails to connect. Restart the server at least
once in the last 30 days before the certificate expires (days 335 to 365 after it
was issued). An earlier restart keeps the old certificate and does not extend its
life. A restart at least every 30 days always falls in that window. Check the
expiry date:

```sh
openssl x509 -enddate -noout -in "$MTR_DATA_DIR/ca/server.cert.pem"
```

If `ca/` is lost while agents are enrolled, the server refuses to start:
`CA files missing but N agents are enrolled`. Restore it from backup. As a last
resort set `MTR_CA_REGENERATE=true` for one start. It creates a new CA and every
agent must then re-enroll (`mtr-agent enroll --force` with a new token). Remove
the variable afterwards.

### Run under systemd

```sh
sudo useradd --system --home /var/lib/mtr-server --shell /usr/sbin/nologin mtr-server
sudo install -d -o mtr-server -g mtr-server -m 0700 /var/lib/mtr-server
sudo install -m 0755 target/release/mtr-server /usr/local/bin/mtr-server
sudo install -d -m 0755 /etc/mtr-server
sudoedit /etc/mtr-server/env
sudo chmod 0600 /etc/mtr-server/env
```

Put `KEY=value` lines in `/etc/mtr-server/env` (see the table above). Then create
`/etc/systemd/system/mtr-server.service`:

```ini
[Unit]
Description=mtrapp server
After=network-online.target
Wants=network-online.target

[Service]
User=mtr-server
EnvironmentFile=/etc/mtr-server/env
ExecStart=/usr/local/bin/mtr-server
Restart=always
RestartSec=5
NoNewPrivileges=yes
CapabilityBoundingSet=
ProtectSystem=strict
ReadWritePaths=/var/lib/mtr-server
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes

[Install]
WantedBy=multi-user.target
```

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now mtr-server
journalctl -u mtr-server -f
```

### Run under Docker

```sh
docker run -d --name mtr-server --restart unless-stopped \
  -p 127.0.0.1:8080:8080 -p 8443:8443 \
  -v mtr-server-data:/var/lib/mtr-server \
  -e MTR_DATABASE_URL=postgres://mtr:<password>@db.internal:5432/mtr \
  -e MTR_ADMIN_PASSWORD=<password> \
  -e MTR_PUBLIC_URL=https://mtr.example.com \
  -e MTR_GRPC_PUBLIC_URL=https://mtr.example.com:8443 \
  -e MTR_GRPC_TLS_NAMES=mtr.example.com \
  -e MTR_TRUSTED_PROXIES=172.17.0.1 \
  mtrapp-server
```

Use the named volume (or a directory owned by uid 10001) so the CA survives
container replacement. Set `MTR_TRUSTED_PROXIES` to the address your proxy
presents to the container. With a proxy on the Docker host and the default bridge
network that is the bridge gateway, usually `172.17.0.1`.

### Users and roles

Admins manage accounts on the Users page. Each role includes the ones before it:

| Role | Can |
|---|---|
| Viewer | See agents, targets, paths and route changes |
| Operator | Also create, change and delete targets, and run live MTRs |
| Admin | Also manage agents, enrollment tokens and users, and read the audit log |

The server generates each new password and shows it once. A role change applies
at once. Disabling a user signs them out everywhere and keeps the account;
enrollment tokens they created keep working until they expire or are revoked. The
last active admin cannot be disabled or given another role.

Accounts from before roles existed become admins when the server is upgraded.
Earlier releases do not know roles and refuse to start on the upgraded database.

### Audit log

Admins can search the Audit log page for who signed in, failed to sign in, or
changed a user, enrollment token, agent or target, with the time and address.
Entries are kept for one year. mtrapp has no way to change or delete them, and the
database refuses it too, but someone with full access to the database can get
around that. For a record they cannot alter, send the server's log to another
host: each entry is also a log line with the target `audit`, except resets made
with the `reset-password` command.

Releases without the audit log still run on the upgraded database, but record
nothing.

### Reset a lost password

`mtr-server reset-password` gives the admin a new random password, prints it once
and signs the admin out everywhere. It needs the same `MTR_DATABASE_URL` as the
server, which can keep running. Pass `--username <name>` for another user. It refuses
a disabled user.

```sh
# Docker
docker exec mtr-server mtr-server reset-password

# systemd
sudo systemd-run --quiet --pipe --wait -p User=mtr-server \
  -p EnvironmentFile=/etc/mtr-server/env /usr/local/bin/mtr-server reset-password

# development
./target/debug/mtr-server reset-password
```

Then log in and click Change password to choose your own.

### Health check

```sh
curl -fsS http://127.0.0.1:8080/healthz
```

It prints `ok` and returns 200 only when a trivial query on the database pool
succeeds. Otherwise it returns 503. The Docker image runs this check every 10
seconds.

### Upgrades and migrations

1. Back up Postgres and `MTR_DATA_DIR/ca/`.
2. Build or pull the new binary or image.
3. Stop the old server, start the new one. Migrations run automatically at
   start-up and are forward-only. Agents reconnect on their own and replay their
   outbox.

To go back, stop the new server and start the previous release. If the newer
database is safe for it, it starts, logs a warning, and only the newer features
are missing. If not, it refuses to start and says so: start the newer release
again, or restore the backup from step 1. Releases without migration
`0004_schema_compat.sql` always refuse a newer database, so going back to one of
those needs the backup.

Migration `0002_hardening.sql` rebuilds the primary key of `route_changes` and
creates three indexes on `route_changes`, `paths` and `run_summaries`. These
statements take locks, so on large tables writes block until they finish. Run
this upgrade in a quiet window and expect start-up to take longer on a large
`run_summaries` table.

## Production agents on Linux VMs

An agent needs the binary, an identity (from `enroll`), `CAP_NET_RAW`, and a
correct clock. Run time sync (chrony or systemd-timesyncd) on every agent VM and
on the server. Certificates are backdated by only 5 minutes, so a clock that is
off by more can make TLS fail with a certificate validity error.

### 1. Get a Linux binary

Option A. Build on the VM (or any machine of the same architecture and a glibc
no newer than the VM's):

```sh
source ~/.cargo/env
cargo build --release --locked -p mtr-agent
```

The binary is `target/release/mtr-agent`. The agent has no web dependency.

Option B. Build with Docker and copy the binary out. Use this to build for a VM
from a macOS machine:

```sh
docker build -f deploy/docker/Dockerfile.agent -t mtrapp-agent .
docker create --name mtr-agent-extract mtrapp-agent
docker cp mtr-agent-extract:/usr/local/libexec/mtr-agent/mtr-agent ./mtr-agent
docker rm mtr-agent-extract
```

The image builds on `rust:1-bookworm`, so the binary links against the glibc of
Debian 12. For another architecture add `--platform`:

```sh
docker build --platform linux/amd64 -f deploy/docker/Dockerfile.agent -t mtrapp-agent:amd64 .
docker build --platform linux/arm64 -f deploy/docker/Dockerfile.agent -t mtrapp-agent:arm64 .
```

Then repeat the `docker create` and `docker cp` steps with the matching tag.
Cross-architecture builds run under emulation and take longer.

### 2. Install

```sh
scp mtr-agent vm:/tmp/mtr-agent
ssh vm 'sudo install -m 0755 /tmp/mtr-agent /usr/local/bin/mtr-agent'
scp deploy/systemd/mtr-agent.service vm:/tmp/mtr-agent.service
ssh vm 'sudo install -m 0644 /tmp/mtr-agent.service /etc/systemd/system/mtr-agent.service'
```

### 3. Create an enrollment token

In the UI open Agents, click Add agent, and create a token. Copy the join
command. The token is single use and expires after 24 hours by default. Create
one token per VM. Before this step make sure `MTR_PUBLIC_URL`,
`MTR_GRPC_PUBLIC_URL` and `MTR_GRPC_TLS_NAMES` are set on the server, because the
join command embeds them.

### 4. Enroll, then start the unit

Order matters. The unit uses `DynamicUser=yes` and `StateDirectory=mtr-agent`.
Enroll first, as root, into the default data directory `/var/lib/mtr-agent`. On
the first start systemd moves that directory to `/var/lib/private/mtr-agent`
and gives it to the transient service user. The service only runs an enrolled
agent and exits when it finds no identity.

```sh
sudo mtr-agent enroll --region eu-west \
  --server https://mtr.example.com:8443 \
  --ca-url https://mtr.example.com/api/v1/ca.pem \
  --ca-sha256 <hash> --token <secret>
sudo systemctl daemon-reload
sudo systemctl enable --now mtr-agent
```

The unit grants `CAP_NET_RAW` with `AmbientCapabilities`, runs with
`NoNewPrivileges=yes`, and starts `mtr-agent run --log-format json`.

### 5. Verify

```sh
systemctl status mtr-agent
journalctl -u mtr-agent -n 50
```

In the UI the agent appears under Agents as Online. Assign a target and check
that data arrives (see [Verify and operate](#verify-and-operate)).

### Private targets

The agent refuses private, loopback and link-local destinations unless both
sides allow them. For the agent add a drop-in. The server also needs
`MTR_ALLOW_PRIVATE_TARGETS=true`.

```sh
sudo systemctl edit mtr-agent
```

```ini
[Service]
Environment=MTR_AGENT_ALLOW_PRIVATE_TARGETS=true
```

```sh
sudo systemctl restart mtr-agent
```

### Containerised agent

The image `mtrapp-agent` runs as uid 10001 and needs only `CAP_NET_RAW`.

```sh
docker run -d --name mtr-agent --restart unless-stopped \
  --cap-drop ALL --cap-add NET_RAW \
  -v mtr-agent-data:/var/lib/mtr-agent \
  -e MTR_AGENT_SERVER=https://mtr.example.com:8443 \
  -e MTR_AGENT_CA_URL=https://mtr.example.com/api/v1/ca.pem \
  -e MTR_AGENT_CA_SHA256=<hash> \
  -e MTR_AGENT_TOKEN=<secret> \
  -e MTR_AGENT_REGION=eu-west \
  mtrapp-agent
```

With all four `MTR_AGENT_*` enrollment variables set, the container enrolls
itself on first start. The identity lives in the volume, so restarts need no
token. Without them the container waits until you run `docker exec mtr-agent
mtr-agent enroll ...`.

* Do not set `no-new-privileges` (Kubernetes `allowPrivilegeEscalation: false`).
  It disables the file capability the image uses for raw sockets. The agent then
  has no raw sockets and, on Linux, unprivileged ICMP does not rescue it.
* Docker needs `--cap-add NET_RAW`. A plain `cap_add` alone gives a non-root user
  no effective capability, which is why the image ships a `setcap` wrapper.
* Bind-mounted data directories must be writable by uid 10001
  (`chown 10001:10001 <dir>`).

Details are in [deploy/docker/README.md](deploy/docker/README.md).

### Re-enroll an agent

Re-enroll when the server CA was replaced, the agent was deleted in the UI, or
the client certificate expired while the agent was offline. Create a new token,
then run the join command with `--force`:

```sh
sudo systemctl stop mtr-agent
sudo mtr-agent enroll --force --region eu-west --server ... --ca-url ... --ca-sha256 ... --token ...
sudo systemctl start mtr-agent
```

The unit runs as a transient user that owns `/var/lib/private/mtr-agent`. When
`enroll` runs as root and finds a data directory that belongs to another user, it
hands every directory and file it creates to that user. It logs `giving the
identity files to uid N gid N`. No manual `chown` is needed. A non-root `enroll`
never changes ownership. If the `chown` is refused, `enroll` logs a warning and
keeps the identity, so the single-use token is not lost.

Without `--force`, `enroll` refuses to replace an existing identity. Agent client
certificates last 30 days by default and renew automatically over the session.
Re-enrolling creates a new agent with a new id. The old record stays in the list
as offline with the same name. Delete it in Agents to remove the duplicate and its
history.

### Upgrade agents

Upgrade the server first. Then replace the binary on each VM and restart. The
identity in `/var/lib/mtr-agent` is kept, so no new token is needed.

```sh
scp mtr-agent vm:/tmp/mtr-agent
ssh vm 'sudo install -m 0755 /tmp/mtr-agent /usr/local/bin/mtr-agent && sudo systemctl restart mtr-agent'
```

For a container agent, build or pull the new image and recreate the container with
the same volume. The server does not check the agent version, so keep both on one
release when you can.

## Verify and operate

### What healthy looks like

* **UI.** Agents lists each agent as Online. The agent detail page shows the
  applied config version equal to the current one, an outbox backlog near zero,
  and no rejected targets. The Overview and target pages show recent latency and
  loss. The latency chart gains a point per run (per target interval, 10
  seconds at the minimum).
* **Agent.** `mtr-agent status` shows an identity, a certificate expiry date and
  the config version. Agent logs show no repeating `session ended` or `run
  skipped` warnings.
* **Server.** `GET /healthz` returns `ok`. The server log shows no start-up
  errors and no repeating warnings.

### Privilege modes

| | Privileged (raw sockets) | Unprivileged |
|---|---|---|
| Needs | root or `CAP_NET_RAW` | nothing |
| ICMP | full hop-by-hop path | macOS only. Linux is unsupported until the pinned trippy-core is patched: its datagram ICMP socket fails with `Protocol not available (os error 92): set header included`, whatever `net.ipv4.ping_group_range` says |
| UDP | full path | refused. The agent rejects such targets (reported to the server in `ConfigAck.rejected_targets`) because it cannot read ICMP errors |
| TCP | full path | works, but only the destination hop is visible |

`--privilege-mode auto` (default) uses raw sockets when it can and falls back to
unprivileged otherwise. On Linux without `CAP_NET_RAW` ICMP targets therefore
collect no data. The agent stays online and logs `run skipped` warnings. Give
Linux agents `CAP_NET_RAW` (systemd unit, `setcap cap_net_raw+ep`, or root).

**Containers.** Docker needs `--cap-add NET_RAW` and, for a non-root user, the
`setcap` wrapper shipped by [deploy/docker](deploy/docker/README.md). Do not set
`no-new-privileges`.

**Load.** Each agent runs at most `--max-concurrent-traces` traces at once
(default 8). How many targets that sustains depends on rounds and interval. The
capacity formula is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) (Agent >
Scheduler). Ticks that cannot start are skipped and logged.

**Multipath.** The per-target multipath strategy (`classic`, `paris`, `dublin`)
only affects UDP traces. ICMP and TCP targets ignore it.

### Retention and storage

| Data | Where | Default retention |
|---|---|---|
| Run summaries | Postgres `run_summaries` | 90 days (`MTR_RETENTION_DAYS`) |
| Per-hop detail and history | Agent SQLite | 14 days (`MTR_AGENT_RETENTION_DAYS`, pushed to agents) |
| UI sessions | Postgres | 168 hours (`MTR_SESSION_TTL_HOURS`) |
| Expired enrollment tokens | Postgres | Deleted 30 days after expiry |
| Audit log | Postgres `audit_log` | One year, not configurable |
| Route changes | Postgres `route_changes` | Kept forever. One small row per path change. |

`run_summaries` grows by `agents * targets_per_agent * 86400 / interval_s` rows per
day at about 355 B per row including indexes (measured at 38.9 million rows).
300 agents with 20 targets each at 60 seconds is 8.64 million rows per day, about
3.1 GB per day and about 276 GB at the 90-day default. 300 agents with 50 targets
each need about 7.7 GB per day and about 690 GB. One agent with one target adds
1440 rows, about 0.5 MB, per day. Pick `MTR_RETENTION_DAYS` to fit your disk. The
details are in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) under Server > Storage
sizing.

### Backups

Back up two things together: the Postgres database (`pg_dump`) and
`<MTR_DATA_DIR>/ca/`. Agents keep their own SQLite history, which the server does
not copy. If you lose the CA, every agent must re-enroll (see
[Data directory and CA backup](#data-directory-and-ca-backup)).

## Troubleshooting

| Symptom | Cause | Fix |
|---|---|---|
| `enroll` fails with `CA fingerprint mismatch for <url>: expected ..., downloaded certificate has ...` or `the CA returned at enrollment does not match the pinned fingerprint` | The `--ca-sha256` value does not match the CA the URL serves. You copied a stale or truncated join command, the server CA was regenerated, or something answers `--ca-url` that is not your server. | Create a new token and copy a fresh join command. Compare the hash: `curl -s <ca-url> \| openssl x509 -outform DER \| openssl dgst -sha256`. |
| Agent log: `session ended` with the hint `the server certificate is not signed by the CA this agent enrolled with, or is not valid for the server URL` | The name in `--server` is not in `MTR_GRPC_TLS_NAMES`, a TLS-terminating proxy sits in front of the gRPC port, or the server CA was replaced. | Add the dialled name or IP to `MTR_GRPC_TLS_NAMES` and restart the server. Remove any proxy that terminates TLS on 8443. If the CA was replaced, re-enroll with `enroll --force`. |
| Agent log: `session ended` with `connecting to https://...`, `connection refused` or a timeout | The agent cannot reach the gRPC port. Firewall, security group, wrong host or port, or the server is down. | From the agent host run `nc -vz <host> 8443`. Open TCP 8443 to the agent. Check `MTR_GRPC_PUBLIC_URL` and the `--server` value. |
| `enrollment rejected by server: invalid enrollment token` | The token is unknown, expired, revoked or used up. Tokens are single use and expire after 24 hours by default. | Create a new token in Agents > Add agent. |
| `enrollment rejected by server: too many failed enrollments, retry in N s` | More than 30 enrollments with an invalid token arrived from this address within a minute. Behind a load balancer or NAT all agents share one address. | Stop whatever retries with the bad token, wait a minute and enroll again. |
| `this agent is already enrolled (...): use --force to enroll again` | The data directory already has an identity. | Use `--force` only if you mean to replace it. |
| `this agent is not enrolled in data directory ...` | The agent looks in a different data directory than the one you enrolled into. On Linux a root process defaults to `/var/lib/mtr-agent`, and others to `./data/agent`. | Pass the same `--data-dir` (or `MTR_AGENT_DATA_DIR`) to `enroll` and `run`. Under systemd enroll as root first. |
| Linux ICMP targets show no data. The log shows `Protocol not available (os error 92)` or `unprivileged ICMP is not supported on Linux` | Unprivileged ICMP does not work on Linux with this probe engine. The agent has no `CAP_NET_RAW`. | Run as root, use the systemd unit, or `setcap cap_net_raw+ep` the binary. Use `--privilege-mode privileged` to fail loudly. Check that the container does not set `no-new-privileges`. |
| A UDP target is rejected: `UDP probing needs raw sockets` | Unprivileged mode cannot read the ICMP replies UDP probes trigger. | Give the agent `CAP_NET_RAW` and use `--privilege-mode privileged` or `auto`. |
| A target shows as rejected on the agent detail page | The agent refuses private, loopback and link-local destinations, or an unsupported protocol in this mode. The reason text is on the agent page. | For private targets set `MTR_ALLOW_PRIVATE_TARGETS=true` on the server and `--allow-private-targets` (or `MTR_AGENT_ALLOW_PRIVATE_TARGETS=true`) on the agent. Restart both. |
| You do not know the admin password | The server generated it on first start. | Read `<MTR_DATA_DIR>/admin-password.txt` (`./data/server/admin-password.txt` in development). In Docker run `docker exec mtr-server cat /var/lib/mtr-server/admin-password.txt`. If the file was never written, check stderr from the first start. The bootstrap runs only while the users table is empty. If the file is gone or outdated, [reset the password](#reset-a-lost-password). |
| The server exits with `CA files missing but N agents are enrolled` | `MTR_DATA_DIR/ca` is empty or missing, usually because the server started from a different directory or without its volume. | Restore `ca/` from backup or mount the right volume. As a last resort set `MTR_CA_REGENERATE=true` once. All agents must then re-enroll. |
| Login returns 429 `too many login attempts, retry in N s` for several users | The limit is 10 failed attempts per 60 seconds per client IP. Behind a proxy every user has the proxy IP. | Set `MTR_TRUSTED_PROXIES` to the proxy address and make the proxy send `X-Forwarded-For`. |
| Login succeeds but the UI returns to the login page | `MTR_COOKIE_SECURE=true` (or a proxy forwarding `X-Forwarded-Proto: https`) with a browser on plain `http://`. | Browse the `https://` URL, or unset `MTR_COOKIE_SECURE`. |
| The map shows no basemap | The browser cannot reach `https://demotiles.maplibre.org/style.json` (offline network, firewall, content blocker). | Allow that host for the browser. The rest of the UI works without it. |
| The systemd agent exits at start | No identity yet. The unit only runs an enrolled agent. | Enroll as root first (step 4 above), then start the unit. |
| The agent fails with `cannot read .../identity/key.pem: permission denied. The file is owned by uid 0 gid 0 ...` (the message names the file or the blocking directory, its owner and mode, and the uid the agent runs as) | The agent runs as a user that cannot read the data directory. Either the agent was started by hand as another user, or the files belong to the wrong user. A root `enroll --force` with an older agent binary left root-owned files. `enroll --force` as the same user does not fix it and uses up a token. | Run the agent as the user that owns the directory. Under systemd use `sudo systemctl restart mtr-agent` and do not start `mtr-agent run` by hand. If the files themselves belong to the wrong user, run `sudo chown -R "$(stat -c %u:%g /var/lib/private/mtr-agent)" /var/lib/private/mtr-agent` and restart. Use `enroll --force` only for a missing or corrupt identity (`the identity ... is incomplete`). |
| TLS errors that mention certificate validity or `not yet valid` or `expired` | The clock on the agent or the server is off by more than 5 minutes, or the server has run for over a year without a restart (see [Data directory and CA backup](#data-directory-and-ca-backup)). | Fix time sync (chrony or systemd-timesyncd). Restart the server to renew its gRPC certificate. |

## Configuration reference

### Server

Each variable is also a CLI flag (`mtr-server --help`). The authoritative table
is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) under Server > Configuration.

| Variable | Default | Meaning |
|---|---|---|
| `MTR_DATABASE_URL` | `postgres://mtr:mtr@localhost:5433/mtr` | Postgres URL. |
| `MTR_HTTP_ADDR` | `0.0.0.0:8080` | UI, REST and SSE listen address. |
| `MTR_GRPC_ADDR` | `0.0.0.0:8443` | Agent gRPC (mTLS) listen address. |
| `MTR_PUBLIC_URL` | derived from `Host` and `X-Forwarded-Proto` | Base URL for the join command's `--ca-url`. |
| `MTR_GRPC_PUBLIC_URL` | `https://localhost:8443` | `--server` in the join command. |
| `MTR_GRPC_TLS_NAMES` | `localhost,127.0.0.1` | Names and IPs in the gRPC server certificate. |
| `MTR_DATA_DIR` | `./data/server` | `ca/` (CA and server certificate) and the admin password file. |
| `MTR_LOG_FORMAT` | `text` | Log output format, `text` or `json`. Use `json` when a log shipper parses the output. |
| `MTR_ADMIN_USERNAME` | `admin` | Bootstrap admin, created only when no user exists. |
| `MTR_ADMIN_PASSWORD` | generated | Bootstrap admin password. |
| `MTR_COOKIE_SECURE` | auto | `true` or `false` forces the cookie `Secure` flag. |
| `MTR_TRUSTED_PROXIES` | empty | Comma-separated IPs or CIDRs of trusted reverse proxies. |
| `MTR_CA_REGENERATE` | `false` | Create a new CA although agents are enrolled. |
| `MTR_DB_INGEST_POOL` | `8` | Postgres connections for agent ingest. |
| `MTR_DB_API_POOL` | `8` | Postgres connections for REST and SSE. |
| `MTR_API_STATEMENT_TIMEOUT_S` | `15` | `statement_timeout` of the REST pool. |
| `MTR_API_HEAVY_CONCURRENCY` | `4` | Concurrent `/series` and `/paths` queries. Over the limit gives `503 busy`. |
| `MTR_SESSION_TTL_HOURS` | `168` | UI session lifetime. |
| `MTR_AGENT_CERT_DAYS` | `30` | Agent client certificate validity. |
| `MTR_RETENTION_DAYS` | `90` | `run_summaries` retention. |
| `MTR_AGENT_RETENTION_DAYS` | `14` | Agent SQLite retention pushed to agents. |
| `MTR_CONFIRM_RUNS` | `3` | Confirming runs before a path change counts. |
| `MTR_ALLOW_PRIVATE_TARGETS` | `false` | Allow private destinations. |
| `MTR_WEB_DIR` | unset | Serve the UI from this directory instead of the embedded build. |
| `RUST_LOG` | `info,sqlx=warn,tower_http=info` | Log filter. |

When the server is overloaded or the database is unreachable the API answers `503`
(`busy` or `unavailable`) with `Retry-After`.

### Agent

Flags of `enroll` and `run` also read the matching `MTR_AGENT_<FLAG_IN_UPPER_SNAKE>` variable (for example `--no-asn-lookup` reads `MTR_AGENT_NO_ASN_LOOKUP`). Run `mtr-agent <command> --help` for the full text.

| Command | Flag | Default | Meaning |
|---|---|---|---|
| `enroll` | `--server` | required | gRPC URL, `https://host:8443`. |
| `enroll` | `--token` | required | Enrollment token secret (`MTR_AGENT_TOKEN`). |
| `enroll` | `--ca-url` | required | Where to download the CA. |
| `enroll` | `--ca-sha256` | required | SHA-256 (hex) of the CA certificate DER. |
| `enroll` | `--region` | none | Free-form region label. |
| `enroll` | `--force` | off | Replace an existing identity. |
| `enroll`, `run`, `status` | `--data-dir` | `/var/lib/mtr-agent` on Linux as root or under systemd, else `./data/agent` | Identity and SQLite directory. |
| `run` | `--privilege-mode` | `auto` | `auto`, `privileged` or `unprivileged`. |
| `run` | `--allow-private-targets` | off | Probe private, loopback and link-local destinations. |
| `run` | `--max-concurrent-traces` | `8` | Traces running at once. |
| `run` | `--no-asn-lookup` | off | Skip origin ASN lookups. |
| `run` | `--log-format` | `text` | `text` or `json`. |
| `trace <host>` | `--protocol` | `icmp` | `icmp`, `udp` or `tcp`. Runs one local MTR and needs no server. |
| `trace <host>` | `--port`, `--rounds`, `--max-ttl` | `0` (protocol default), `10`, `30` | Destination port, probe rounds, maximum TTL. |
| `trace <host>` | `--multipath` | none | `classic`, `paris` or `dublin` (UDP only). |
| `trace <host>` | `--family` | `any` | `any`, `ipv4` or `ipv6`. |
| `trace <host>` | `--privilege-mode`, `--allow-private-targets`, `--no-asn-lookup` | as for `run` | Same meaning as for `run`. |

The agent reads `RUST_LOG` as well (default `info`).

## Security model

* **Mutual TLS with a private CA.** The server creates an ECDSA P-256 CA on
  first start. Agents pin the CA by SHA-256 (carried in the join command) when
  enrolling, then authenticate every session with a client certificate whose
  URI SAN carries the agent id. Re-issuing a certificate revokes the previous
  one. Disabling an agent in the UI disconnects it and rejects reconnects.
* **Enrollment tokens** (`mtr_et_...`) are shown once, stored only as SHA-256,
  and are single use by default, expiring and revocable. Repeated attempts with
  an invalid token are rate limited per address.
* **Agents only run predefined measurements** (scheduled and ad-hoc MTR, local
  history queries). Both server and agent refuse loopback, private, link-local
  and other reserved destinations unless private targets are explicitly
  allowed on both sides. The agent re-checks every resolved address.
* **UI auth.** argon2id passwords, random session tokens in `HttpOnly`,
  `SameSite=Strict` cookies (only a hash is stored), a CSRF guard (`x-mtr-client:
  web` on every non-GET API call), and a login rate limit. Changing a
  password ends the user's other sessions, and resetting it ends all of them.
  Every request is checked against the user's current role.

## Project layout

| Path | What |
|---|---|
| `proto/mtrapp/v1/agent.proto` | Agent and server protocol (gRPC). |
| `crates/mtr-proto` | Generated Rust types (no `protoc` needed). |
| `crates/mtr-core` | Pure logic: path model, hashing, change detector, target safety. |
| `crates/mtr-agent` | Agent binary. |
| `crates/mtr-server` | Server binary and SQL migrations. |
| `web/` | React UI (built into `web/dist`, embedded in the server). |
| `deploy/` | Dev Postgres compose file, agent systemd unit, Docker images and demo stack. |
| `scripts/` | `e2e.sh` end-to-end script, `linux-check.sh` Linux container and systemd check. |
| `docs/ARCHITECTURE.md` | Contracts: protocol, schema, REST API, security. |
| `docs/research/` | Research reports (VXLAN/EVPN data-center fabrics). |

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
