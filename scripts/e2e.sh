#!/usr/bin/env bash
# End-to-end test of the whole stack on one machine:
#   dev Postgres -> mtr-server -> enroll + run mtr-agent -> REST/SSE checks.
#
# Usage: scripts/e2e.sh [--keep-running] [--skip-build]
#   --keep-running  leave server and agent running and print URLs + admin password
#   --skip-build    reuse the existing web/dist and target/debug binaries
#
# The admin password is the caller's MTR_ADMIN_PASSWORD when set; otherwise the
# server generates one and the script reads it from <data dir>/admin-password.txt.
#
# MTR_E2E_PRIVILEGE_MODE sets the agent's --privilege-mode (default: unprivileged).
# On Linux use "privileged" after `sudo setcap cap_net_raw+ep target/debug/mtr-agent`
# and pass --skip-build, because a rebuild drops the capability.
#
# Requires: docker (compose), curl, jq, python3, cargo, npm.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

KEEP_RUNNING=0
SKIP_BUILD=0
for arg in "$@"; do
  case "$arg" in
    --keep-running) KEEP_RUNNING=1 ;;
    --skip-build) SKIP_BUILD=1 ;;
    -h | --help)
      sed -n '2,16p' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    *)
      echo "unknown argument: $arg" >&2
      exit 2
      ;;
  esac
done

# shellcheck disable=SC1090
[ -f "$HOME/.cargo/env" ] && source "$HOME/.cargo/env"

COMPOSE=(docker compose -f "$ROOT/deploy/docker-compose.yml")
ADMIN_USER="admin"
# Empty means: let the server generate one and read it from its data dir.
ADMIN_PASSWORD="${MTR_ADMIN_PASSWORD-}"
DB_NAME="mtr_e2e_$(date +%s)_$$"
DB_URL="postgres://mtr:mtr@localhost:5433/${DB_NAME}"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/mtrapp-e2e.XXXXXX")"
JAR="$WORK/cookies.txt"
SERVER_BIN="$ROOT/target/debug/mtr-server"
AGENT_BIN="$ROOT/target/debug/mtr-agent"
PRIVILEGE_MODE="${MTR_E2E_PRIVILEGE_MODE:-unprivileged}"

free_port() {
  python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
}
HTTP_PORT="$(free_port)"
GRPC_PORT="$(free_port)"
BASE="http://127.0.0.1:${HTTP_PORT}"
API="${BASE}/api/v1"

PIDS=()
PASSED=0
FAILED=0
SKIPPED=0
FAILURES=()
RESULTS=()
FINISHED=0

log() { printf '\n==> %s\n' "$*"; }
info() { printf '    %s\n' "$*"; }

pass() {
  PASSED=$((PASSED + 1))
  RESULTS+=("PASS  $1")
  printf '    [PASS] %s\n' "$1"
}
skip() {
  SKIPPED=$((SKIPPED + 1))
  RESULTS+=("SKIP  $1")
  printf '    [SKIP] %s\n' "$1"
}
fail() {
  FAILED=$((FAILED + 1))
  FAILURES+=("$1")
  RESULTS+=("FAIL  $1")
  printf '    [FAIL] %s\n' "$1"
}
# Aborts the run: later steps depend on this one.
die() {
  fail "$1"
  exit 1
}
check() { # check <description> <command...>
  local desc="$1"
  shift
  if "$@"; then pass "$desc"; else fail "$desc"; fi
}

cleanup() {
  local code=$1
  set +e
  local pid
  for pid in ${PIDS[@]+"${PIDS[@]}"}; do
    kill "$pid" 2>/dev/null
  done
  for pid in ${PIDS[@]+"${PIDS[@]}"}; do
    for _ in $(seq 1 50); do
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.1
    done
    kill -9 "$pid" 2>/dev/null
  done
  "${COMPOSE[@]}" exec -T postgres psql -U mtr -d postgres -q \
    -c "DROP DATABASE IF EXISTS \"${DB_NAME}\" WITH (FORCE)" >/dev/null 2>&1
  if [ "$FAILED" -gt 0 ] || [ "$code" -ne 0 ]; then
    echo
    echo "logs kept in $WORK"
  else
    rm -rf "$WORK"
  fi
}
trap 'exit 130' INT TERM

summary() {
  echo
  echo "================ e2e summary ================"
  local line
  for line in "${RESULTS[@]}"; do echo "  $line"; done
  echo "---------------------------------------------"
  echo "  passed: $PASSED  failed: $FAILED  skipped: $SKIPPED"
  if [ "$FAILED" -eq 0 ]; then
    echo "  RESULT: PASS"
  else
    echo "  RESULT: FAIL"
  fi
  echo "============================================="
}
on_exit_summary() {
  local code=$1
  if [ "$FINISHED" -eq 0 ]; then
    # Aborted before the end: make sure a failure is visible.
    if [ "$FAILED" -eq 0 ]; then fail "script aborted unexpectedly (exit $code)"; fi
    summary
    if [ -f "$WORK/server.log" ]; then
      echo "--- server log (tail) ---"
      tail -n 25 "$WORK/server.log" || true
    fi
    if [ -f "$WORK/agent.log" ]; then
      echo "--- agent log (tail) ---"
      tail -n 25 "$WORK/agent.log" || true
    fi
  fi
}
on_exit() {
  local code=$?
  set +e
  on_exit_summary "$code"
  cleanup "$code"
}
trap on_exit EXIT

# ---- HTTP helpers --------------------------------------------------------

# api METHOD PATH [json-body]: prints the body, sets $HTTP_CODE via a file.
api() {
  local method="$1" path="$2" body="${3-}"
  local args=(-sS -o "$WORK/body.json" -w '%{http_code}' -b "$JAR" -c "$JAR"
    -X "$method" -H 'x-mtr-client: web' "${API}${path}")
  if [ -n "$body" ]; then
    args+=(-H 'content-type: application/json' --data "$body")
  fi
  curl "${args[@]}" >"$WORK/code.txt" 2>"$WORK/curl.err" || {
    cat "$WORK/curl.err" >&2
    echo 000 >"$WORK/code.txt"
  }
  HTTP_CODE="$(cat "$WORK/code.txt")"
}
body() { cat "$WORK/body.json"; }

# wait_for <timeout_s> <description> <command...>
wait_for() {
  local timeout="$1" desc="$2"
  shift 2
  local end=$((SECONDS + timeout))
  while [ "$SECONDS" -lt "$end" ]; do
    if "$@" >/dev/null 2>&1; then return 0; fi
    sleep 1
  done
  info "timed out after ${timeout}s waiting for: $desc"
  return 1
}

pid_alive() { kill -0 "$1" 2>/dev/null; }

# ---- 1. Postgres ---------------------------------------------------------

log "Dev Postgres"
command -v docker >/dev/null || die "docker is not installed"
command -v jq >/dev/null || die "jq is not installed"
"${COMPOSE[@]}" up -d postgres >/dev/null 2>&1 || die "docker compose up postgres failed"
wait_for 60 "postgres ready" "${COMPOSE[@]}" exec -T postgres pg_isready -U mtr -d postgres ||
  die "postgres did not become ready"
"${COMPOSE[@]}" exec -T postgres psql -U mtr -d postgres -q \
  -c "CREATE DATABASE \"${DB_NAME}\"" >/dev/null || die "cannot create database ${DB_NAME}"
pass "fresh database ${DB_NAME}"

# ---- 2. Build ------------------------------------------------------------

if [ "$SKIP_BUILD" -eq 0 ]; then
  log "Build web (embedded UI)"
  (cd "$ROOT/web" && { [ -d node_modules ] || npm ci --no-audit --no-fund; } && npm run build) \
    >"$WORK/web-build.log" 2>&1 || {
    tail -n 30 "$WORK/web-build.log"
    die "web build failed"
  }
  pass "web build"

  log "Build server and agent"
  unset CARGO_TARGET_DIR
  cargo build -p mtr-server -p mtr-agent >"$WORK/cargo-build.log" 2>&1 || {
    tail -n 40 "$WORK/cargo-build.log"
    die "cargo build failed"
  }
  pass "cargo build"
fi
[ -x "$SERVER_BIN" ] && [ -x "$AGENT_BIN" ] || die "binaries missing under target/debug"

# ---- 3. Server -----------------------------------------------------------

log "Start server on ${BASE} (gRPC :${GRPC_PORT})"
if [ -n "$ADMIN_PASSWORD" ]; then
  export MTR_ADMIN_PASSWORD="$ADMIN_PASSWORD"
else
  unset MTR_ADMIN_PASSWORD
fi
MTR_DATABASE_URL="$DB_URL" \
  MTR_HTTP_ADDR="127.0.0.1:${HTTP_PORT}" \
  MTR_GRPC_ADDR="127.0.0.1:${GRPC_PORT}" \
  MTR_GRPC_PUBLIC_URL="https://localhost:${GRPC_PORT}" \
  MTR_DATA_DIR="$WORK/server-data" \
  MTR_ADMIN_USERNAME="$ADMIN_USER" \
  MTR_ALLOW_PRIVATE_TARGETS=true \
  RUST_LOG="info,sqlx=warn" \
  "$SERVER_BIN" >"$WORK/server.log" 2>&1 &
SERVER_PID=$!
PIDS+=("$SERVER_PID")
wait_for 60 "server healthz" curl -fsS "${API}/healthz" || die "server did not become healthy"
pid_alive "$SERVER_PID" || die "server exited"
pass "server healthy"

PASSWORD_FILE="$WORK/server-data/admin-password.txt"
if [ -z "$ADMIN_PASSWORD" ]; then
  # Generated bootstrap password: written once to the data dir, never logged.
  [ -s "$PASSWORD_FILE" ] || die "server did not write the generated admin password to $PASSWORD_FILE"
  ADMIN_PASSWORD="$(head -n 1 "$PASSWORD_FILE")"
  [ -n "$ADMIN_PASSWORD" ] || die "admin-password.txt is empty"
  pass "generated admin password read from admin-password.txt"
  check "admin-password.txt is mode 0600" \
    test "$(python3 -c 'import os,sys; print(oct(os.stat(sys.argv[1]).st_mode & 0o777))' "$PASSWORD_FILE")" = 0o600
  check "generated admin password is not in the server log" \
    bash -c '! grep -qF -- "$1" "$2"' _ "$ADMIN_PASSWORD" "$WORK/server.log"
fi

log "Authentication"
api GET /agents
check "unauthenticated request is rejected (401)" test "$HTTP_CODE" = 401
api POST /auth/login "{\"username\":\"$ADMIN_USER\",\"password\":\"wrong-password\"}"
check "wrong password is rejected (401)" test "$HTTP_CODE" = 401
# Login without the CSRF header must be refused.
code="$(curl -sS -o /dev/null -w '%{http_code}' -X POST "${API}/auth/login" \
  -H 'content-type: application/json' \
  --data "{\"username\":\"$ADMIN_USER\",\"password\":\"$ADMIN_PASSWORD\"}")"
check "login without x-mtr-client is rejected (403)" test "$code" = 403
api POST /auth/login "{\"username\":\"$ADMIN_USER\",\"password\":\"$ADMIN_PASSWORD\"}"
[ "$HTTP_CODE" = 200 ] || die "login failed with HTTP $HTTP_CODE: $(body)"
pass "login"
api GET /auth/me
check "/auth/me returns the admin" test "$(body | jq -r '.username + " " + .role')" = "$ADMIN_USER admin"

log "Roles"
api POST /users '{"username":"e2e-viewer","role":"viewer"}'
check "admin creates a viewer (201)" test "$HTTP_CODE" = 201
VIEWER_JAR="$WORK/viewer.jar"
viewer() { # viewer <method> <path> <json body> -> status code
  curl -sS -o /dev/null -w '%{http_code}' -X "$1" -b "$VIEWER_JAR" -c "$VIEWER_JAR" \
    -H 'x-mtr-client: web' -H 'content-type: application/json' ${3:+-d "$3"} "${API}$2"
}
check "viewer logs in" test "$(viewer POST /auth/login "$(body | jq -c '{username: .user.username, password}')")" = 200
check "viewer reads targets" test "$(viewer GET /targets)" = 200
check "viewer cannot create a target (403)" test "$(viewer POST /targets '{"host":"127.0.0.1"}')" = 403
check "viewer cannot list users (403)" test "$(viewer GET /users)" = 403
check "viewer cannot read the audit log (403)" test "$(viewer GET /audit)" = 403
api GET "/audit?action=user_created&q=e2e-viewer"
check "audit log names who created the user" test "$(body | jq -r '.entries | map(.actor + ">" + .subject) | join(",")')" = "admin>e2e-viewer"
check "the server log has the same entry" grep -q "audit.*UserCreated.*e2e-viewer" "$WORK/server.log"

# ---- 4. Enroll and run the agent ----------------------------------------

log "Enroll agent"
api POST /enrollment-tokens '{"name":"e2e","ttl_hours":1,"max_uses":1}'
[ "$HTTP_CODE" = 201 ] || die "creating the enrollment token failed: HTTP $HTTP_CODE $(body)"
JOIN_CMD="$(body | jq -r .join_command)"
TOKEN_ID="$(body | jq -r .token.id)"
join_cmd_ok() {
  [[ "$JOIN_CMD" == "mtr-agent enroll --server https://localhost:${GRPC_PORT} "* ]] &&
    [[ "$JOIN_CMD" == *"--ca-url ${BASE}/api/v1/ca.pem"* ]] &&
    [[ "$JOIN_CMD" == *"--ca-sha256 "* ]] && [[ "$JOIN_CMD" == *"--token mtr_et_"* ]]
}
if join_cmd_ok; then
  pass "join command has the expected shape"
else
  fail "join command has the expected shape"
  info "got: $JOIN_CMD"
fi
api GET /enrollment-tokens
check "token listing hides the secret" bash -c '! grep -q mtr_et_ "$1"' _ "$WORK/body.json"

AGENT_DIR="$WORK/agent-data"
# shellcheck disable=SC2086
"$AGENT_BIN" ${JOIN_CMD#mtr-agent } --data-dir "$AGENT_DIR" --region e2e >"$WORK/enroll.log" 2>&1 || {
  cat "$WORK/enroll.log"
  die "agent enroll failed"
}
pass "agent enrolled"
api GET "/audit?action=agent_enrolled"
check "audit log has the enrollment and its token" test "$(body | jq -r '.entries[0].details.token')" = e2e
# The token is single-use: a second enrollment with a fresh data dir must fail.
# shellcheck disable=SC2086
if "$AGENT_BIN" ${JOIN_CMD#mtr-agent } --data-dir "$WORK/agent-data-2" >"$WORK/enroll2.log" 2>&1; then
  fail "a used-up token enrolled a second agent"
else
  pass "single-use token cannot be reused"
fi
api GET /enrollment-tokens
check "token shows one use" test "$(body | jq -r --arg id "$TOKEN_ID" '.[] | select(.id==$id) | .uses')" = 1

log "Run agent (${PRIVILEGE_MODE})"
"$AGENT_BIN" run --privilege-mode "$PRIVILEGE_MODE" --allow-private-targets \
  --data-dir "$AGENT_DIR" >"$WORK/agent.log" 2>&1 &
AGENT_PID=$!
PIDS+=("$AGENT_PID")

agent_online() {
  api GET /agents
  [ "$HTTP_CODE" = 200 ] && [ "$(body | jq -r '[.[] | select(.online)] | length')" = 1 ]
}
wait_for 60 "agent online" agent_online || die "agent did not come online"
pid_alive "$AGENT_PID" || die "agent exited"
AGENT_ID="$(body | jq -r '.[0].id')"
pass "agent ${AGENT_ID} is online"
check "agent metadata is filled" \
  test "$(body | jq -r '.[0] | [.hostname != "", .os != "", .version != "", .region == "e2e", .status == "active"] | all')" = true

# Start the fleet SSE listener before generating traffic.
curl -sS -N -b "$JAR" -H 'accept: text/event-stream' "${API}/events" \
  >"$WORK/fleet-events.txt" 2>/dev/null &
FLEET_PID=$!
PIDS+=("$FLEET_PID")

# ---- 5. Can this machine send ICMP? -------------------------------------

log "Probe capability"
icmp_ok() {
  ping -c 1 -t 3 "$1" >/dev/null 2>&1 || ping -c 1 -W 3 "$1" >/dev/null 2>&1
}
OUTBOUND=0
if icmp_ok 1.1.1.1; then OUTBOUND=1; fi
if [ "$OUTBOUND" -eq 1 ]; then
  info "outbound ICMP to 1.1.1.1 works"
else
  info "outbound ICMP to 1.1.1.1 does not work from here (sandbox or firewall)"
fi

# ---- 6. Targets ----------------------------------------------------------

log "Targets"
api POST /targets '{"name":"loopback","host":"127.0.0.1","protocol":"icmp","interval_s":10,"rounds":3,"max_ttl":8}'
[ "$HTTP_CODE" = 201 ] || die "creating the loopback target failed: HTTP $HTTP_CODE $(body)"
LOCAL_TARGET="$(body | jq -r .id)"
check "target echoes its settings" \
  test "$(body | jq -r '[.interval_s == 10, .rounds == 3, .all_agents == true, .enabled == true] | all')" = true
pass "created loopback target ${LOCAL_TARGET}"

api POST /targets '{"host":"127.0.0.1","interval_s":5}'
check "interval below 10 s is rejected (400)" test "$HTTP_CODE" = 400
check "error body has error+message" \
  test "$(body | jq -r '[has("error"), has("message")] | all')" = true
api POST /targets '{"host":"not a host!!"}'
check "invalid host is rejected (400)" test "$HTTP_CODE" = 400

INET_TARGET=""
if [ "$OUTBOUND" -eq 1 ]; then
  api POST /targets '{"name":"cloudflare","host":"1.1.1.1","protocol":"icmp","interval_s":10,"rounds":3,"max_ttl":20}'
  [ "$HTTP_CODE" = 201 ] || die "creating the 1.1.1.1 target failed: HTTP $HTTP_CODE $(body)"
  INET_TARGET="$(body | jq -r .id)"
  pass "created internet target ${INET_TARGET}"
else
  skip "internet target 1.1.1.1 (no outbound ICMP here)"
fi

api GET /targets
check "target listing contains the new targets" \
  test "$(body | jq -r --arg t "$LOCAL_TARGET" '[.[] | select(.id==$t)] | length')" = 1

# The agent must acknowledge the pushed config.
config_applied() {
  api GET "/agents/${AGENT_ID}"
  [ "$(body | jq -r '.config_applied_version >= 1 and .config_applied_version == .config_version')" = true ]
}
if wait_for 30 "agent applied config" config_applied; then
  pass "agent applied the pushed configuration"
else
  fail "agent never acknowledged the configuration"
fi
api GET "/agents/${AGENT_ID}"
check "agent rejected no targets" test "$(body | jq -r '.rejected_targets | length')" = 0

# ---- 7. Telemetry --------------------------------------------------------

log "Run summaries and paths (interval 10 s)"
series_points() { # series_points <target> -> number of points
  api GET "/series?agent_id=${AGENT_ID}&target_id=$1"
  [ "$HTTP_CODE" = 200 ] || return 1
  body | jq -r '.points | length'
}
have_points() { [ "$(series_points "$1" 2>/dev/null || echo 0)" -ge "$2" ]; }

if wait_for 90 "run summaries for loopback" have_points "$LOCAL_TARGET" 2; then
  pass "run summaries arrive for 127.0.0.1"
else
  fail "no run summaries for 127.0.0.1 (agent log: $WORK/agent.log)"
fi
api GET "/series?agent_id=${AGENT_ID}&target_id=${LOCAL_TARGET}"
check "series point has the contract fields" \
  test "$(body | jq -r '.points[0] | [has("t"), has("rtt_avg_ms"), has("rtt_best_ms"), has("rtt_worst_ms"), has("loss_pct"), has("dest_reached"), has("path_hash")] | all')" = true
check "loopback destination is reached" test "$(body | jq -r '.points[0].dest_reached')" = true
check "loopback RTT is sane (0 < avg < 50 ms)" \
  test "$(body | jq -r '.points[0].rtt_avg_ms | . != null and . > 0 and . < 50')" = true
check "loopback loss is 0 %" test "$(body | jq -r '.points[0].loss_pct == 0')" = true

paths_nonempty() {
  api GET "/paths?agent_id=${AGENT_ID}&target_id=$1"
  [ "$HTTP_CODE" = 200 ] && [ "$(body | jq -r 'length')" -ge 1 ]
}
if wait_for 30 "paths for loopback" paths_nonempty "$LOCAL_TARGET"; then
  pass "paths reported for 127.0.0.1"
  check "path has hops and a hash" \
    test "$(body | jq -r '.[0] | [(.path_hash | length) > 0, (.hops | length) >= 1, has("as_path"), has("first_seen_at"), has("run_count")] | all')" = true
else
  fail "no paths for 127.0.0.1"
fi

if [ -n "$INET_TARGET" ]; then
  if wait_for 90 "run summaries for 1.1.1.1" have_points "$INET_TARGET" 1; then
    pass "run summaries arrive for 1.1.1.1"
    api GET "/series?agent_id=${AGENT_ID}&target_id=${INET_TARGET}"
    check "1.1.1.1 is reached" test "$(body | jq -r '[.points[].dest_reached] | any')" = true
    if wait_for 30 "paths for 1.1.1.1" paths_nonempty "$INET_TARGET"; then
      pass "multi-hop path reported for 1.1.1.1"
      info "hops: $(body | jq -r '.[0].hops | length'), as_path: $(body | jq -c '.[0].as_path')"
    else
      fail "no paths for 1.1.1.1"
    fi
  else
    fail "no run summaries for 1.1.1.1"
  fi
fi

api GET "/series?agent_id=${AGENT_ID}&target_id=${LOCAL_TARGET}&max_points=1"
check "series downsamples to max_points" \
  test "$(body | jq -r '(.points | length) <= 1 and (.bucket_s != null)')" = true
api GET "/series?agent_id=${AGENT_ID}"
check "series without target_id is rejected (400)" test "$HTTP_CODE" = 400

# ---- 8. Ad-hoc MTR -------------------------------------------------------

log "Ad-hoc MTR"
api POST /mtr "{\"agent_ids\":[\"${AGENT_ID}\"],\"host\":\"127.0.0.1\",\"rounds\":3,\"max_ttl\":8}"
if [ "$HTTP_CODE" != 201 ]; then
  fail "POST /mtr returned HTTP $HTTP_CODE: $(body)"
else
  SESSION_ID="$(body | jq -r '.sessions[0].session_id')"
  if [ "$SESSION_ID" = null ] || [ -z "$SESSION_ID" ]; then
    fail "POST /mtr gave no session: $(body)"
  else
    pass "ad-hoc session ${SESSION_ID} started"
    curl -sS -N --max-time 60 -b "$JAR" -H 'accept: text/event-stream' \
      "${API}/mtr/${SESSION_ID}/events" >"$WORK/adhoc-sse.txt" 2>"$WORK/adhoc-sse.err" || true
    check "SSE stream uses the 'update' event" grep -q '^event: update' "$WORK/adhoc-sse.txt"
    LAST="$(grep '^data:' "$WORK/adhoc-sse.txt" | tail -n 1 | sed 's/^data: *//')"
    if [ -z "$LAST" ]; then
      fail "ad-hoc SSE stream carried no data"
    else
      check "ad-hoc stream ends with done=true" test "$(jq -r .done <<<"$LAST")" = true
      check "ad-hoc finished without error" \
        test "$(jq -r '.error // "" ' <<<"$LAST")" = ""
      check "ad-hoc reports hops" test "$(jq -r '.hops | length' <<<"$LAST")" -ge 1
      check "ad-hoc completed all 3 rounds" test "$(jq -r '.round' <<<"$LAST")" -ge 3
      check "ad-hoc resolved the host" test "$(jq -r '.resolved_ip' <<<"$LAST")" = 127.0.0.1
    fi
  fi
fi
api POST /mtr "{\"agent_ids\":[\"${AGENT_ID}\"],\"host\":\"127.0.0.1\",\"rounds\":500}"
check "ad-hoc with too many rounds is rejected (400)" test "$HTTP_CODE" = 400
api POST /mtr "{\"agent_ids\":[\"${AGENT_ID}\"],\"host\":\"127.0.0.1\",\"rounds\":100}"
if [ "$HTTP_CODE" = 201 ]; then
  CANCEL_SESSION="$(body | jq -r '.sessions[0].session_id')"
  api DELETE "/mtr/${CANCEL_SESSION}"
  check "ad-hoc session can be cancelled (204)" test "$HTTP_CODE" = 204
fi

# ---- 9. On-demand per-hop query -----------------------------------------

log "On-demand run detail from the agent"
api GET "/agents/${AGENT_ID}/runs?target_id=${LOCAL_TARGET}&limit=5&include_hops=true"
if [ "$HTTP_CODE" = 200 ]; then
  check "agent returns runs" test "$(body | jq -r '.runs | length')" -ge 1
  check "runs carry per-hop detail" test "$(body | jq -r '.runs[0].hops | length')" -ge 1
  check "run detail has summary + hops" \
    test "$(body | jq -r '.runs[0] | [has("summary"), has("hops"), (.summary.target_id != null)] | all')" = true
  check "hop stats have the contract fields" \
    test "$(body | jq -r '.runs[0].hops[0] | [has("ttl"), has("addrs"), has("sent"), has("recv"), has("loss_pct"), has("avg_ms")] | all')" = true
else
  fail "GET /agents/{id}/runs returned HTTP $HTTP_CODE: $(body)"
fi
api GET "/agents/${AGENT_ID}/runs?target_id=${LOCAL_TARGET}&include_hops=false"
check "include_hops=false drops the hops" \
  test "$(body | jq -r '[.runs[].hops | length] | all(. == 0)')" = true

# ---- 10. Overview, route changes, UI, fleet SSE -------------------------

log "Overview, route changes, embedded UI"
api GET /overview
check "overview counts the agent and targets" \
  test "$(body | jq -r '[.agents_total >= 1, .agents_online == 1, .targets_total >= 1, .targets_enabled >= 1, has("route_changes_24h"), has("flapping_24h"), (.recent_changes | type == "array")] | all')" = true
api GET /route-changes
check "route-changes returns an array (200)" \
  bash -c '[ "$1" = 200 ] && [ "$(jq -r "type" "$2")" = array ]' _ "$HTTP_CODE" "$WORK/body.json"
api GET "/route-changes?kind=bogus"
check "unknown change kind is rejected (400)" test "$HTTP_CODE" = 400
api GET /settings
check "settings are readable" test "$HTTP_CODE" = 200

curl -sS -D "$WORK/index.hdr" -o "$WORK/index.html" "${BASE}/" || true
check "GET / serves the embedded UI" \
  bash -c 'grep -qi "text/html" "$1" && grep -qi "<div id=\"root\"" "$2"' _ "$WORK/index.hdr" "$WORK/index.html"
ASSET="$(grep -o '/assets/[^"]*\.js' "$WORK/index.html" | head -n 1 || true)"
if [ -n "$ASSET" ]; then
  check "embedded JS bundle is served" \
    test "$(curl -sS -o /dev/null -w '%{http_code}' "${BASE}${ASSET}")" = 200
else
  fail "index.html references no JS bundle"
fi
check "SPA fallback serves index.html for client routes" \
  test "$(curl -sS -o /dev/null -w '%{http_code}' "${BASE}/targets/some-id")" = 200
check "unknown /api path is 404, not the SPA" \
  test "$(curl -sS -o /dev/null -w '%{http_code}' -b "$JAR" "${API}/does-not-exist")" = 404
check "CA is public and pinned by the join command" \
  bash -c 'sha=$(curl -fsS "$1/api/v1/ca.pem" | openssl x509 -outform DER | openssl dgst -sha256 | awk "{print \$NF}"); [[ "$2" == *"$sha"* ]]' _ "$BASE" "$JOIN_CMD"

# ---- 11. Disable / re-enable --------------------------------------------

log "Disable and re-enable the agent"
agent_offline() {
  api GET "/agents/${AGENT_ID}"
  [ "$(body | jq -r '.online')" = false ]
}
api PATCH "/agents/${AGENT_ID}" '{"status":"disabled"}'
check "PATCH status=disabled succeeds" test "$HTTP_CODE" = 200
if wait_for 30 "agent offline" agent_offline; then
  pass "disabled agent goes offline"
  check "status is 'disabled'" test "$(body | jq -r '.status')" = disabled
else
  fail "disabled agent stayed online"
fi
api POST /mtr "{\"agent_ids\":[\"${AGENT_ID}\"],\"host\":\"127.0.0.1\",\"rounds\":1}"
check "ad-hoc on a disabled agent reports an error" \
  test "$(body | jq -r '.sessions[0].error != null')" = true

api PATCH "/agents/${AGENT_ID}" '{"status":"active"}'
check "PATCH status=active succeeds" test "$HTTP_CODE" = 200
if wait_for 90 "agent back online" agent_online; then
  pass "re-enabled agent reconnects (agent process survived: $(pid_alive "$AGENT_PID" && echo yes || echo no))"
else
  fail "re-enabled agent did not reconnect"
fi
before="$(series_points "$LOCAL_TARGET")"
more_points() { [ "$(series_points "$LOCAL_TARGET")" -gt "$before" ]; }
if wait_for 60 "new run summaries after re-enable" more_points; then
  pass "telemetry resumes after re-enable"
else
  fail "no new run summaries after re-enable"
fi

api PATCH "/agents/${AGENT_ID}" '{"name":"e2e-agent","lat":52.5,"lon":13.4,"labels":{"env":"e2e"}}'
check "agent metadata can be edited" \
  test "$(body | jq -r '[.name == "e2e-agent", .lat == 52.5, .lon == 13.4, .labels.env == "e2e"] | all')" = true

# Fleet SSE: events collected since the agent came up.
sleep 1
check "fleet SSE delivered agent_status" grep -q '^event: agent_status' "$WORK/fleet-events.txt"
check "fleet SSE delivered run_summary" grep -q '^event: run_summary' "$WORK/fleet-events.txt"
check "fleet SSE delivered config_changed" grep -q '^event: config_changed' "$WORK/fleet-events.txt"

# ---- 12. Logout ----------------------------------------------------------

api POST /auth/logout
check "logout (204)" test "$HTTP_CODE" = 204
api GET /agents
check "session is gone after logout (401)" test "$HTTP_CODE" = 401

# ---- done ----------------------------------------------------------------

FINISHED=1
summary
if [ "$OUTBOUND" -eq 0 ]; then
  echo "  note: outbound ICMP is unavailable here, so only 127.0.0.1 was exercised;"
  echo "        the whole pipeline (enroll, mTLS session, config, probe, outbox, telemetry,"
  echo "        ad-hoc, on-demand query, SSE, UI) is still covered."
fi

if [ "$FAILED" -eq 0 ] && [ "$KEEP_RUNNING" -eq 1 ]; then
  # Fresh session for the human, the e2e one was logged out.
  echo
  echo "Stack left running (stop with: kill $SERVER_PID $AGENT_PID):"
  echo "  UI:        ${BASE}/"
  echo "  API:       ${API}"
  echo "  gRPC:      https://localhost:${GRPC_PORT}"
  echo "  login:     ${ADMIN_USER} / ${ADMIN_PASSWORD}"
  echo "  database:  ${DB_URL}"
  echo "  data dir:  ${WORK}"
  echo "  logs:      ${WORK}/server.log ${WORK}/agent.log"
  kill "$FLEET_PID" 2>/dev/null || true
  trap - EXIT
  exit 0
fi

[ "$FAILED" -eq 0 ]
