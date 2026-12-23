#!/usr/bin/env bash
# Linux verification of the whole system, inside Docker, non-interactively.
#
#   scripts/linux-check.sh [--skip-build] [--no-systemd] [--strict] [--keep]
#
#   --skip-build  reuse the images mtrapp-server:dev / mtrapp-agent:dev / mtrapp-systemd-test:dev
#   --no-systemd  skip the "run deploy/systemd/mtr-agent.service under real systemd" part
#   --strict      treat KNOWN-LIMITATION (documented, still-open) items as failures
#   --keep        do not tear the stack down at the end (prints how to do it)
#
# What it does (Postgres + mtr-server + agents from deploy/docker/compose.stack.yml,
# under its own compose project and free host ports, so it never touches a dev stack):
#   1. builds the server and agent images (+ a throwaway systemd test image)
#   2. enrolls the agents the real way: admin login, enrollment token via REST,
#      join command executed *inside* the agent containers
#   3. checks the privilege model: uid 10001, CapEff == CAP_NET_RAW only, no root
#   4. traces ICMP/UDP/TCP x classic/paris/dublin with raw sockets, then checks the
#      run summaries, series and paths that reach the server over mTLS gRPC
#   5. drops CAP_NET_RAW and checks what still works (unprivileged TCP) and the error
#      messages; unprivileged ICMP on Linux is a KNOWN-LIMITATION (see below)
#   6. checks no-new-privileges behaviour of the image
#   7. runs deploy/systemd/mtr-agent.service under systemd (DynamicUser,
#      StateDirectory, AmbientCapabilities) and traces through it
# Prints a PASS/FAIL summary; exit status 0 only if nothing FAILed.
# Always tears down what it created (containers, networks, volumes) and keeps the images.
# Never touches any container/volume it did not create (e.g. the dev Postgres).
#
# Requires: docker (compose v2, BuildKit), curl, jq, python3.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
COMPOSE_FILE="$ROOT/deploy/docker/compose.stack.yml"
SYSTEMD_UNIT="$ROOT/deploy/systemd/mtr-agent.service"
AGENT_IMAGE=mtrapp-agent:dev
SYSTEMD_IMAGE=mtrapp-systemd-test:dev

SKIP_BUILD=0 NO_SYSTEMD=0 STRICT=0 KEEP=0
for arg in "$@"; do
  case "$arg" in
    --skip-build) SKIP_BUILD=1 ;;
    --no-systemd) NO_SYSTEMD=1 ;;
    --strict) STRICT=1 ;;
    --keep) KEEP=1 ;;
    -h | --help) sed -n '2,32p' "${BASH_SOURCE[0]}"; exit 0 ;;
    *) echo "unknown argument: $arg" >&2; exit 2 ;;
  esac
done

for tool in docker curl jq python3; do
  command -v "$tool" >/dev/null 2>&1 || { echo "missing required tool: $tool" >&2; exit 2; }
done
docker info >/dev/null 2>&1 || { echo "docker daemon not reachable" >&2; exit 2; }

PROJECT="mtrcheck$$"
SYSD="${PROJECT}-sysd"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/mtr-linux-check.XXXXXX")"
JAR="$WORK/jar"
ADMIN_PASSWORD="check-$(python3 -c 'import secrets; print(secrets.token_hex(6))')"
free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }
export MTR_HTTP_PORT="$(free_port)" MTR_GRPC_PORT="$(free_port)" MTR_ADMIN_PASSWORD="$ADMIN_PASSWORD"
export POSTGRES_PASSWORD="check-$(python3 -c 'import secrets; print(secrets.token_hex(6))')"
API="http://127.0.0.1:${MTR_HTTP_PORT}/api/v1"

C() { docker compose -p "$PROJECT" -f "$COMPOSE_FILE" --profile unprivileged "$@"; }
api() { local m=$1 p=$2; shift 2; curl -sS -m 20 -b "$JAR" -c "$JAR" -X "$m" -H 'x-mtr-client: web' -H 'content-type: application/json' "$@" "$API$p"; }

# ---------------------------------------------------------------- reporting
PASSES=0 FAILS=0 KNOWNS=0 SKIPS=0
RESULTS=()
record() { RESULTS+=("$1|$2|$3"); }
pass() { PASSES=$((PASSES + 1)); record PASS "$1" "${2:-}"; printf '  PASS  %s\n' "$1"; }
fail() { FAILS=$((FAILS + 1)); record FAIL "$1" "${2:-}"; printf '  FAIL  %s%s\n' "$1" "${2:+  -- $2}"; }
skip() { SKIPS=$((SKIPS + 1)); record SKIP "$1" "${2:-}"; printf '  SKIP  %s%s\n' "$1" "${2:+  -- $2}"; }
# A check that is expected to fail because of a documented limitation that is not fixed
# yet (unprivileged ICMP on Linux: trippy-core 0.13 sets IP_HDRINCL on a SOCK_DGRAM ICMP
# socket and the kernel answers ENOPROTOOPT, os error 92). Passing means the limitation is gone.
known() { # name rc detail
  if [ "$2" = 0 ]; then pass "$1" "(known limitation no longer reproduces)"
  elif [ "$STRICT" = 1 ]; then fail "$1" "$3"
  else KNOWNS=$((KNOWNS + 1)); record KNOWN-LIMITATION "$1" "$3"; printf '  KNOWN-LIMITATION %s  -- %s\n' "$1" "$3"; fi
}
section() { printf '\n== %s\n' "$1"; }

cleaned=0
cleanup() {
  [ "$cleaned" = 1 ] && return
  cleaned=1
  if [ "$KEEP" = 1 ]; then
    echo; echo "--keep: stack left running (project $PROJECT, UI http://127.0.0.1:$MTR_HTTP_PORT, admin / $ADMIN_PASSWORD)"
    echo "tear down with: docker rm -f $SYSD; MTR_HTTP_PORT=$MTR_HTTP_PORT MTR_GRPC_PORT=$MTR_GRPC_PORT docker compose -p $PROJECT -f $COMPOSE_FILE --profile unprivileged down -v"
    return
  fi
  docker rm -f -v "$SYSD" >/dev/null 2>&1
  C down -v --remove-orphans -t 5 >/dev/null 2>&1
  rm -rf "$WORK"
}
trap cleanup EXIT
trap 'echo; echo "interrupted"; exit 130' INT TERM

diag() { # dump container logs when something failed
  echo "---- diagnostics ----"
  C ps -a 2>&1 | tail -12
  for s in server agent-paris agent-dublin agent-unpriv; do echo "-- logs: $s"; C logs --no-color --tail 25 "$s" 2>&1 | cut -c1-240; done
}

# ---------------------------------------------------------------- helpers
wait_for() { # seconds description command...
  local t=$1 d=$2; shift 2
  local end=$((SECONDS + t))
  while [ $SECONDS -lt $end ]; do "$@" >/dev/null 2>&1 && return 0; sleep 2; done
  return 1
}
cexec() { C exec -T "$@"; }
status_field() { # container-service field -> value of /proc/1/status field (pid 1 is the agent after exec)
  cexec "$1" awk -v k="$2:" '$1==k {print $2}' /proc/1/status 2>/dev/null
}
agent_id() { api GET /agents | jq -r --arg n "$1" '.[]|select(.name==$n)|.id' 2>/dev/null | head -1; }
mk_join() { api POST /enrollment-tokens -d "{\"name\":\"$1\",\"ttl_hours\":1,\"max_uses\":1}" | jq -r .join_command; }
trace_in() { # service|name args... ; uses `docker exec` on a compose service
  local svc=$1; shift
  cexec "$svc" mtr-agent trace "$@" 2>&1
}
reached() { ! grep -q -e 'destination did not reply' -e '^error:' <<<"$1"; }

# ---------------------------------------------------------------- 1. build
section "1. build images"
if [ "$SKIP_BUILD" = 1 ]; then
  for i in mtrapp-server:dev "$AGENT_IMAGE"; do
    docker image inspect "$i" >/dev/null 2>&1 || { fail "image $i present (--skip-build)"; }
  done
else
  if C build server agent-paris >"$WORK/build.log" 2>&1; then pass "docker build server + agent images"
  else fail "docker build server + agent images" "see below"; tail -30 "$WORK/build.log"; fi
fi
if [ "$NO_SYSTEMD" = 0 ] && { [ "$SKIP_BUILD" = 0 ] || ! docker image inspect "$SYSTEMD_IMAGE" >/dev/null 2>&1; }; then
  docker build -q -t "$SYSTEMD_IMAGE" "$ROOT/deploy/docker/systemd-test" >"$WORK/build-sysd.log" 2>&1 \
    || { echo "(systemd test image build failed; the systemd part will be skipped)"; tail -5 "$WORK/build-sysd.log"; }
fi
if [ "$FAILS" -gt 0 ]; then
  echo "cannot continue without images"
else

# ---------------------------------------------------------------- 2. stack + enrollment
section "2. start stack, enroll agents through the real flow"
if C up -d postgres server agent-paris agent-dublin >"$WORK/up.log" 2>&1; then pass "compose up (postgres, server, agent-paris, agent-dublin)"
else fail "compose up" "$(tail -3 "$WORK/up.log" | tr '\n' ' ')"; fi

if wait_for 90 "server healthy" bash -c "[ \"\$(docker inspect -f '{{.State.Health.Status}}' \$(docker compose -p $PROJECT -f $COMPOSE_FILE ps -q server) 2>/dev/null)\" = healthy ]"; then
  pass "server container healthcheck (curl /healthz inside image)"
else fail "server container healthcheck"; fi

LOGIN=$(curl -sS -m 20 -c "$JAR" -X POST -H 'x-mtr-client: web' -H 'content-type: application/json' \
  -d "{\"username\":\"admin\",\"password\":\"$ADMIN_PASSWORD\"}" -o /dev/null -w '%{http_code}' "$API/auth/login")
[ "$LOGIN" = 200 ] && pass "admin login over REST" || fail "admin login over REST" "HTTP $LOGIN"
[ "$(curl -sS -m 10 -o /dev/null -w '%{http_code}' "$API/agents")" = 401 ] && pass "REST requires a session (401 without cookie)" || fail "REST requires a session"

enroll() { # service region
  local join
  join=$(mk_join "check-$1")
  case "$join" in *"enroll"*) ;; *) fail "token + join command for $1" "got: $join"; return 1 ;; esac
  # The join command is what an operator would paste; run it inside the container.
  if cexec "$1" sh -c "$join --region $2" >"$WORK/enroll-$1.log" 2>&1; then pass "enroll $1 via join command inside container"
  else fail "enroll $1 via join command inside container" "$(tail -3 "$WORK/enroll-$1.log" | tr '\n' ' ')"; return 1; fi
}
enroll agent-paris eu-west-3
enroll agent-dublin eu-west-1
for a in agent-paris agent-dublin; do
  if wait_for 60 "$a online" bash -c "$(declare -f api agent_id); JAR='$JAR'; API='$API'; api GET /agents | jq -e --arg n $a '.[]|select(.name==\$n and .online==true)'"; then
    pass "$a shows online in /agents after enrollment"
  else fail "$a shows online in /agents after enrollment"; fi
done
PARIS_ID=$(agent_id agent-paris); DUBLIN_ID=$(agent_id agent-dublin)

# ---------------------------------------------------------------- 3. privilege model
section "3. privilege model of the agent container"
for a in agent-paris agent-dublin; do
  uid=$(cexec "$a" id -u 2>/dev/null | tr -d '\r')
  [ "$uid" = 10001 ] && pass "$a runs as non-root uid 10001" || fail "$a runs as non-root uid 10001" "uid=$uid"
  eff=$(status_field "$a" CapEff); bnd=$(status_field "$a" CapBnd); nnp=$(status_field "$a" NoNewPrivs)
  [ "$eff" = 0000000000002000 ] && pass "$a agent process CapEff == CAP_NET_RAW only" || fail "$a agent process CapEff == CAP_NET_RAW only" "CapEff=$eff"
  [ "$bnd" = 0000000000002000 ] && pass "$a bounding set == CAP_NET_RAW only" || fail "$a bounding set == CAP_NET_RAW only" "CapBnd=$bnd"
  [ "$nnp" = 0 ] && pass "$a NoNewPrivs=0 (file capability usable)" || fail "$a NoNewPrivs=0" "NoNewPrivs=$nnp"
done
[ "$(cexec agent-paris awk '$1=="Uid:"{print $2}' /proc/1/status | tr -d '\r')" = 10001 ] \
  && pass "the running mtr-agent process (pid 1) is uid 10001" || fail "the running mtr-agent process is uid 10001"
PGIP=$(docker inspect -f "{{(index .NetworkSettings.Networks \"${PROJECT}_mtr\").IPAddress}}" "$(C ps -q postgres)" 2>/dev/null)
[ -n "$PGIP" ] && pass "trace target = postgres container $PGIP" || fail "resolve postgres container IP"

# ---------------------------------------------------------------- 4. raw-socket traces
section "4. raw-socket traces with only CAP_NET_RAW (agent-paris, --privilege-mode privileged)"
for proto in icmp udp tcp; do
  case $proto in icmp) extra="" ;; udp) extra="--port 33434" ;; tcp) extra="--port 5432" ;; esac
  for mp in classic paris dublin; do
    out=$(trace_in agent-paris "$PGIP" --protocol $proto $extra --multipath $mp --rounds 3 --max-ttl 6 \
          --allow-private-targets --privilege-mode privileged)
    rc=$?
    if [ $rc = 0 ] && reached "$out"; then pass "trace $proto/$mp reaches destination (raw sockets, non-root)"
    else fail "trace $proto/$mp reaches destination" "rc=$rc: $(tail -2 <<<"$out" | tr '\n' ' ')"; fi
  done
done
out=$(trace_in agent-dublin "$PGIP" --protocol icmp --rounds 2 --allow-private-targets --privilege-mode privileged)
reached "$out" && pass "agent-dublin raw ICMP trace" || fail "agent-dublin raw ICMP trace" "$(tail -2 <<<"$out" | tr '\n' ' ')"

# ---------------------------------------------------------------- 5. server receives runs
section "5. targets -> agents -> run summaries and paths at the server"
TARGETS=()
for proto in icmp udp tcp; do
  case $proto in icmp) port=null ;; udp) port=33434 ;; tcp) port=5432 ;; esac
  for mp in classic paris dublin; do
    name="$proto-$mp"
    code=$(api POST /targets -o "$WORK/t-$name.json" -w '%{http_code}' \
      -d "{\"name\":\"$name\",\"host\":\"$PGIP\",\"protocol\":\"$proto\",\"port\":$port,\"interval_s\":10,\"rounds\":3,\"max_ttl\":8,\"multipath\":\"$mp\",\"address_family\":\"any\",\"all_agents\":true,\"agent_ids\":[],\"enabled\":true}")
    if [ "$code" = 201 ]; then TARGETS+=("$name|$(jq -r .id "$WORK/t-$name.json")")
    else fail "create target $name" "HTTP $code $(cat "$WORK/t-$name.json" 2>/dev/null | head -c 200)"; fi
  done
done
[ "${#TARGETS[@]}" = 9 ] && pass "created 9 targets (icmp/udp/tcp x classic/paris/dublin) via REST"

have_series() { # agent_id target_id -> succeed once a reached run exists
  api GET "/series?target_id=$2&agent_id=$1" | jq -e '[.points[]|select(.dest_reached==true)]|length>0' >/dev/null
}
for t in "${TARGETS[@]}"; do
  name=${t%%|*}; tid=${t##*|}
  for pair in "agent-paris|$PARIS_ID" "agent-dublin|$DUBLIN_ID"; do
    an=${pair%%|*}; aid=${pair##*|}
    if wait_for 120 "series $an/$name" bash -c "$(declare -f api have_series); JAR='$JAR'; API='$API'; have_series $aid $tid"; then
      pass "series for $name from $an has reached runs"
    else fail "series for $name from $an has reached runs (nothing arrived at the server)"; fi
  done
done
t0=${TARGETS[0]}; tid=${t0##*|}
runs=$(api GET "/agents/$PARIS_ID/runs?target_id=$tid&limit=1")
jq -e '.runs[0].summary|(.dest_reached==true and .hop_count>=1 and (.path_hash|length>0) and (.rtt_avg_ms!=null))' <<<"$runs" >/dev/null 2>&1 \
  && pass "run summary (dest_reached, hop_count, path_hash, rtt) stored" || fail "run summary stored" "$(head -c 200 <<<"$runs")"
jq -e '.runs[0].hops|length>=1' <<<"$runs" >/dev/null 2>&1 && pass "per-hop stats stored with the run" || fail "per-hop stats stored with the run"
paths=$(api GET "/paths?target_id=$tid&agent_id=$PARIS_ID")
jq -e 'length>=1 and (.[0].hops|length>=1) and .[0].run_count>=1' <<<"$paths" >/dev/null 2>&1 \
  && pass "distinct paths recorded for the target" || fail "distinct paths recorded" "$(head -c 200 <<<"$paths")"
[ "$(api GET /agents | jq '[.[]|select(.rejected_targets|length>0)]|length')" = 0 ] \
  && pass "no target rejected by agents (rejected_targets empty)" || fail "agents reported rejected_targets"

# agent restart + persistent identity
C restart agent-paris >/dev/null 2>&1
if wait_for 60 "reconnect" bash -c "$(declare -f api); JAR='$JAR'; API='$API'; api GET /agents | jq -e '.[]|select(.name==\"agent-paris\" and .online==true)'"; then
  pass "agent restart: identity persisted in the data volume, agent reconnects without re-enrollment"
else fail "agent restart reconnects"; fi

# ---------------------------------------------------------------- 6. dropped CAP_NET_RAW
section "6. CAP_NET_RAW dropped (agent-unpriv): what still works without raw sockets"
C up -d agent-unpriv >/dev/null 2>&1
enroll agent-unpriv eu-west-2
bnd=$(status_field agent-unpriv CapBnd); eff=$(status_field agent-unpriv CapEff)
[ "$bnd" = 0000000000000000 ] && [ "$eff" = 0000000000000000 ] && pass "agent-unpriv has no capabilities at all (CapBnd=CapEff=0)" || fail "agent-unpriv has no capabilities" "CapBnd=$bnd CapEff=$eff"
out=$(trace_in agent-unpriv "$PGIP" --protocol icmp --rounds 2 --allow-private-targets --privilege-mode privileged); rc=$?
{ [ $rc != 0 ] && grep -qi 'CAP_NET_RAW' <<<"$out"; } && pass "privileged mode without CAP_NET_RAW fails with a CAP_NET_RAW hint" || fail "privileged mode without CAP_NET_RAW fails clearly" "rc=$rc $out"
out=$(trace_in agent-unpriv "$PGIP" --protocol tcp --port 5432 --rounds 2 --allow-private-targets --privilege-mode unprivileged); rc=$?
{ [ $rc = 0 ] && reached "$out"; } && pass "unprivileged TCP reaches the destination" || fail "unprivileged TCP reaches the destination" "rc=$rc $out"
out=$(trace_in agent-unpriv "$PGIP" --protocol icmp --rounds 2 --allow-private-targets --privilege-mode unprivileged); rc=$?
{ [ $rc = 0 ] && reached "$out"; } && r=0 || r=1
known "unprivileged ICMP on Linux (unsupported until trippy is patched; supported on macOS only)" $r "$(tail -1 <<<"$out")"
out=$(trace_in agent-unpriv "$PGIP" --protocol icmp --rounds 2 --allow-private-targets); rc=$?
{ [ $rc = 0 ] && reached "$out"; } && r=0 || r=1
known "auto mode without CAP_NET_RAW: ICMP does not fall back to a working trace on Linux (grant CAP_NET_RAW instead)" $r "$(tail -1 <<<"$out")"
out=$(trace_in agent-unpriv "$PGIP" --protocol udp --port 33434 --rounds 2 --allow-private-targets --privilege-mode unprivileged)
if grep -qi 'unprivileged' <<<"$out" && grep -qiE 'udp.*(not supported|refus|requires|needs)|(not supported|refus|requires|needs).*udp' <<<"$out"; then
  echo "  INFO  unprivileged UDP is refused with an explanatory error (UDP needs raw sockets to see ICMP errors)"
elif grep -q 'destination did not reply' <<<"$out"; then
  echo "  INFO  unprivileged UDP reports 100% loss / unreachable (it cannot see ICMP errors); documented as unsupported, use privileged mode"
else
  echo "  INFO  unprivileged UDP now produces hops; update the capability table in README.md"
fi

# ---------------------------------------------------------------- 7. no-new-privileges
section "7. no-new-privileges (compose files must NOT set it)"
nnp_out=$(docker run --rm --security-opt no-new-privileges --cap-drop ALL --cap-add NET_RAW --network "${PROJECT}_mtr" \
  --entrypoint mtr-agent "$AGENT_IMAGE" trace "$PGIP" --protocol icmp --rounds 2 --allow-private-targets 2>&1)
if reached "$nnp_out"; then
  echo "  INFO  with no-new-privileges the image still traces (kernel/runtime keeps the file capability)"
else
  echo "  INFO  with no-new-privileges the file capability is ignored and the agent cannot use raw sockets: $(tail -1 <<<"$nnp_out")"
  echo "        (documented in deploy/docker/README.md: no-new-privileges disables file capabilities and unprivileged ICMP does not rescue on Linux; the image wrapper then runs the plain binary)"
fi
grep -Eq '^[[:space:]]*security_opt' "$COMPOSE_FILE" \
  && fail "compose.stack.yml must not set no-new-privileges" || pass "compose.stack.yml does not set no-new-privileges"

# ---------------------------------------------------------------- 8. systemd
section "8. deploy/systemd/mtr-agent.service under real systemd"
sd_run() { docker exec "$SYSD" "$@"; }
if [ "$NO_SYSTEMD" = 1 ]; then
  skip "systemd unit test" "--no-systemd"
elif ! docker image inspect "$SYSTEMD_IMAGE" >/dev/null 2>&1; then
  skip "systemd unit test" "image $SYSTEMD_IMAGE missing"
else
  docker rm -f "$SYSD" >/dev/null 2>&1
  if docker run -d --name "$SYSD" --hostname sysd-agent --privileged --cgroupns=host \
       -v /sys/fs/cgroup:/sys/fs/cgroup:rw --tmpfs /run --tmpfs /run/lock \
       --network "${PROJECT}_mtr" "$SYSTEMD_IMAGE" >/dev/null 2>&1 \
     && wait_for 40 "systemd boot" bash -c "docker exec $SYSD systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded'"; then
    pass "systemd boots as PID 1 in a container"
    docker create --name "${SYSD}-src" "$AGENT_IMAGE" >/dev/null 2>&1
    docker cp "${SYSD}-src:/usr/local/libexec/mtr-agent/mtr-agent" "$WORK/mtr-agent" >/dev/null 2>&1
    docker rm -f "${SYSD}-src" >/dev/null 2>&1
    docker cp "$WORK/mtr-agent" "$SYSD:/usr/local/bin/mtr-agent" >/dev/null 2>&1
    docker cp "$SYSTEMD_UNIT" "$SYSD:/etc/systemd/system/mtr-agent.service" >/dev/null 2>&1
    # Only deviation from the shipped unit: allow the private container IPs as targets.
    sd_run mkdir -p /etc/systemd/system/mtr-agent.service.d
    sd_run sh -c "printf '[Service]\nEnvironment=MTR_AGENT_ALLOW_PRIVATE_TARGETS=true\n' > /etc/systemd/system/mtr-agent.service.d/lab.conf"
    sd_run systemctl daemon-reload
    sd_run systemd-analyze verify /etc/systemd/system/mtr-agent.service >"$WORK/verify.log" 2>&1
    # ignore the "Failed to create ... in container" noise; real problems mention the unit
    grep -i 'mtr-agent.service' "$WORK/verify.log" | grep -vi 'not executable\|No such file' >/dev/null \
      && fail "systemd-analyze verify" "$(head -3 "$WORK/verify.log" | tr '\n' ' ')" || pass "systemd-analyze verify mtr-agent.service"

    # README flow: enroll as root first, then enable the unit; StateDirectory migrates the dir.
    join=$(mk_join check-sysd)
    if sd_run sh -c "$join --region eu-central-1" >"$WORK/enroll-sysd.log" 2>&1; then pass "enroll as root with the default data dir (/var/lib/mtr-agent)"
    else fail "enroll as root for systemd" "$(tail -2 "$WORK/enroll-sysd.log" | tr '\n' ' ')"; fi
    sd_run systemctl start mtr-agent
    sleep 3
    state=$(sd_run systemctl is-active mtr-agent | tr -d '\r')
    [ "$state" = active ] && pass "mtr-agent.service is active" || { fail "mtr-agent.service is active" "state=$state"; sd_run journalctl -u mtr-agent --no-pager -n 15 | cut -c1-200; }
    pid=$(sd_run systemctl show -p MainPID --value mtr-agent | tr -d '\r')
    if [ -n "$pid" ] && [ "$pid" != 0 ]; then
      st=$(sd_run cat "/proc/$pid/status")
      get() { awk -v k="$1:" '$1==k {print $2}' <<<"$st"; }
      uid=$(get Uid)
      [ -n "$uid" ] && [ "$uid" != 0 ] && pass "unit runs as a dynamic non-root user (uid $uid)" || fail "unit runs as non-root" "uid=$uid"
      [ "$(get CapEff)" = 0000000000002000 ] && [ "$(get CapAmb)" = 0000000000002000 ] && [ "$(get CapBnd)" = 0000000000002000 ] \
        && pass "CapEff/CapAmb/CapBnd == CAP_NET_RAW (AmbientCapabilities works for DynamicUser)" \
        || fail "capability sets of the unit process" "eff=$(get CapEff) amb=$(get CapAmb) bnd=$(get CapBnd)"
      [ "$(get NoNewPrivs)" = 1 ] && pass "NoNewPrivileges=yes applied (ambient caps, no file caps needed)" || fail "NoNewPrivileges applied"
    else fail "unit has a main PID"; fi
    sd_run test -f /var/lib/private/mtr-agent/identity/cert.pem && pass "StateDirectory migrated the root-enrolled identity to /var/lib/private/mtr-agent" \
      || fail "StateDirectory migration of the identity"
    sd_run test -L /var/lib/mtr-agent && pass "/var/lib/mtr-agent is the DynamicUser symlink" || fail "/var/lib/mtr-agent symlink"
    if wait_for 60 "sysd online" bash -c "$(declare -f api); JAR='$JAR'; API='$API'; api GET /agents | jq -e '.[]|select(.name==\"sysd-agent\" and .online==true)'"; then
      pass "systemd-managed agent connects to the server (mTLS gRPC)"
    else fail "systemd-managed agent connects to the server"; fi
    SID=$(agent_id sysd-agent)
    for name in icmp-paris udp-dublin tcp-classic; do
      tid=$(for t in "${TARGETS[@]}"; do [ "${t%%|*}" = "$name" ] && echo "${t##*|}"; done)
      if wait_for 90 "sysd series $name" bash -c "$(declare -f api have_series); JAR='$JAR'; API='$API'; have_series $SID $tid"; then
        pass "systemd agent: $name runs reach the server (hardened unit: seccomp-ish restrictions OK)"
      else fail "systemd agent: $name runs reach the server"; sd_run journalctl -u mtr-agent --no-pager -n 10 | cut -c1-240; fi
    done
    sd_run journalctl -u mtr-agent --no-pager -o cat | grep -q 'run skipped\|panicked' \
      && fail "journal has run failures" "$(sd_run journalctl -u mtr-agent --no-pager -o cat | grep 'run skipped\|panicked' | tail -1 | cut -c1-200)" \
      || pass "journal clean (JSON logs, no skipped runs)"
    sd_run systemctl stop mtr-agent
    res=$(sd_run systemctl show -p Result --value mtr-agent | tr -d '\r')
    [ "$res" = success ] && pass "systemctl stop is clean (Result=success, SIGTERM handled)" || fail "systemctl stop is clean" "Result=$res"
  else
    fail "systemd container boot" "docker run --privileged systemd failed (cgroup v2 + privileged needed)"
  fi
fi

fi # images present

# ---------------------------------------------------------------- summary
[ "$FAILS" -gt 0 ] && diag
echo
echo "================ SUMMARY ================"
for r in "${RESULTS[@]}"; do
  st=${r%%|*}; rest=${r#*|}; nm=${rest%%|*}; dt=${rest#*|}
  [ "$st" = PASS ] || printf '%-6s %s%s\n' "$st" "$nm" "${dt:+  -- $dt}"
done
printf 'PASS=%d FAIL=%d KNOWN-LIMITATION=%d SKIP=%d\n' "$PASSES" "$FAILS" "$KNOWNS" "$SKIPS"
if [ "$FAILS" -gt 0 ]; then echo "RESULT: FAIL"; rc=1
elif [ "$KNOWNS" -gt 0 ]; then echo "RESULT: PASS (with $KNOWNS known limitation(s), see KNOWN-LIMITATION lines; use --strict to fail on them)"; rc=0
else echo "RESULT: PASS"; rc=0; fi
cleanup
exit $rc
