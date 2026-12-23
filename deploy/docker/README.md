# Docker images and demo stack

| File | What |
| --- | --- |
| `Dockerfile.server` | node builds `web/dist`, cargo builds `mtr-server` (UI embedded), debian-slim runtime, uid 10001, `/var/lib/mtr-server` volume, healthcheck on `/healthz` |
| `Dockerfile.agent` | cargo builds `mtr-agent`, debian-slim runtime, uid 10001, `/var/lib/mtr-agent` volume, needs only `CAP_NET_RAW` |
| `compose.stack.yml` | Postgres + server + two agents (`agent-paris`, `agent-dublin`) on a private network; opt-in `agent-unpriv` |
| `systemd-test/` | throwaway image that boots systemd, used by `scripts/linux-check.sh` to run `deploy/systemd/mtr-agent.service` |

The build context is the repository root. There is no root `.dockerignore`; each
Dockerfile has its own `<Dockerfile>.dockerignore` (BuildKit), so `docker build -f
deploy/docker/Dockerfile.agent .` sends only the Rust sources.

## Run the demo stack

```sh
docker compose -f deploy/docker/compose.stack.yml up -d --build
# UI: http://127.0.0.1:8080   login admin / demo-change-me   (MTR_ADMIN_PASSWORD)
```

Override host ports with `MTR_HTTP_PORT` / `MTR_GRPC_PORT`. The agents start and
wait until they are enrolled. Enroll them the normal way: in the UI create an
enrollment token (or `POST /api/v1/enrollment-tokens`), copy the join command and
run it inside each agent container:

```sh
docker compose -f deploy/docker/compose.stack.yml exec agent-paris \
  mtr-agent enroll --server https://server:8443 --ca-url http://server:8080/api/v1/ca.pem \
  --ca-sha256 <hex> --token <secret> --region eu-west-3
```

The identity is stored in the agent's data volume, so restarts do not need a new token.
Alternatively set `MTR_AGENT_SERVER`, `MTR_AGENT_CA_URL`, `MTR_AGENT_CA_SHA256` and
`MTR_AGENT_TOKEN` on an agent and it enrolls itself on first start.

Add a target (for example the Postgres container's IP, port 5432) and both agents
begin tracing it. The demo allows private targets (`MTR_ALLOW_PRIVATE_TARGETS`,
`MTR_AGENT_ALLOW_PRIVATE_TARGETS`); remove both for real use.

Tear down, including data: `docker compose -f deploy/docker/compose.stack.yml down -v`.

## Privileges: CAP_NET_RAW only, no root

The agent container runs as uid 10001 with `cap_drop: [ALL]` and `cap_add: [NET_RAW]`.

* Docker only puts `NET_RAW` in the container's bounding set. A non-root user does
  not get it as an effective capability (and Docker cannot set ambient capabilities).
  The image therefore ships the binary twice: `mtr-agent-raw` with the file capability
  `cap_net_raw+ep` and a plain `mtr-agent`. `/usr/local/bin/mtr-agent` is a wrapper
  that execs the raw one when `NET_RAW` is in the bounding set and
  `no_new_privs` is off, else the plain one. Use `mtr-agent` as usual.
* **Do not set `security_opt: [no-new-privileges:true]`** on the agent. It disables
  file capabilities, so the agent has no raw sockets, and on Linux unprivileged ICMP
  does not rescue it (see below). Kubernetes: `allowPrivilegeEscalation: false` has the
  same effect. Docker also needs `--cap-add NET_RAW` (or `cap_add: [NET_RAW]`) for the
  setcap'd wrapper to take the raw path.
* Bind-mounted data directories must be writable by uid 10001
  (`chown 10001:10001 dir`); named volumes work as is.

Verify:

```sh
docker compose -f deploy/docker/compose.stack.yml exec agent-paris sh -c 'id -u; grep Cap /proc/1/status'
```

The output shows `10001` and `CapEff: 0000000000002000`.

## Without CAP_NET_RAW (`--profile unprivileged`)

`docker compose -f deploy/docker/compose.stack.yml --profile unprivileged up -d agent-unpriv`
starts an agent with no capabilities at all, to show what is left without raw sockets:

* **TCP** works but only sees the destination hop (a plain connect).
* **UDP** is refused in unprivileged mode: without raw sockets there is no way to
  read the ICMP errors that make up the hops.
* **ICMP** is a **KNOWN-LIMITATION on Linux**: trippy-core 0.13 sets `IP_HDRINCL` on
  the datagram ICMP socket and the kernel answers `ENOPROTOOPT` (os error 92), so
  unprivileged ICMP is unsupported on Linux until trippy is patched (it works on macOS).
  `--privilege-mode auto` therefore does not rescue a container that lacks `CAP_NET_RAW`;
  grant the capability instead.

`scripts/linux-check.sh` reports the ICMP case as `KNOWN-LIMITATION` (and fails on it
only with `--strict`). The mode table is in the top-level README ("Privilege modes").

## systemd

`deploy/systemd/mtr-agent.service` expects the binary at `/usr/local/bin/mtr-agent`.
Copy it out of the image as the top-level README does (`mtrapp-agent` is the tag it
builds, the compose stack and `scripts/linux-check.sh` tag the same image
`mtrapp-agent:dev`, and either works):

```sh
docker build -f deploy/docker/Dockerfile.agent -t mtrapp-agent .
docker create --name mtr-agent-extract mtrapp-agent
docker cp mtr-agent-extract:/usr/local/libexec/mtr-agent/mtr-agent ./mtr-agent
docker rm mtr-agent-extract
```

The unit uses `AmbientCapabilities`, so no file capability is needed there. Enroll as root with the default data dir first,
then `systemctl enable --now mtr-agent`; `StateDirectory=` moves the identity to
`/var/lib/private/mtr-agent`. Private targets need a drop-in (`systemctl edit mtr-agent`)
setting `Environment=MTR_AGENT_ALLOW_PRIVATE_TARGETS=true`.

## Verify everything

```sh
scripts/linux-check.sh            # builds, runs the stack, enrolls, traces, tears down
scripts/linux-check.sh --skip-build --no-systemd --strict
```

Needs docker, curl, jq and python3; uses its own compose project and free ports and
removes everything it created (images are kept).
