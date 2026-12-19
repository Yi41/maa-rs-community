#!/usr/bin/env bash
# Automated daemon lifecycle / discovery / token / restart-reattach checks using the real
# `maad` + `maa` binaries (no GUI). Mirrors scripts/windows/verify-m0.ps1 on Unix.
#
# Prereqs: `cargo build -p maa-daemon -p maa-cli` has been run and vendor resource exists.
# Usage:   scripts/verify-m0-ipc.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

BIN_DIR="${MAA_BIN_DIR:-$ROOT/target/debug}"
MAAD="$BIN_DIR/maad"
MAA="$BIN_DIR/maa"
RESOURCE="${MAA_RS_RESOURCE:-$ROOT/vendor/MaaAssistantArknights/resource}"
ART="${MAA_ART_DIR:-$ROOT/artifacts/verify-m0}"
mkdir -p "$ART"
LOG="$ART/verify-m0.log"
: > "$LOG"

export MAA_RS_DAEMON="$ART/daemon.json"
unset XDG_RUNTIME_DIR || true
rm -f "$MAA_RS_DAEMON" "$ART"/maad-*.log "$ART"/status-*.json "$ART"/daemon-*.json

RUNNING_PID=""
cleanup() {
  if [ -n "$RUNNING_PID" ] && kill -0 "$RUNNING_PID" 2>/dev/null; then
    kill "$RUNNING_PID" 2>/dev/null || true
  fi
}
trap cleanup EXIT

log() { printf '[%s] %s\n' "$(date +%H:%M:%S)" "$*" | tee -a "$LOG"; }
fail() { log "FAIL: $*"; exit 1; }
field() { python3 -c 'import json,sys; print(json.load(open(sys.argv[1], encoding="utf-8"))[sys.argv[2]])' "$1" "$2"; }

[ -x "$MAAD" ] || fail "missing $MAAD (run: cargo build -p maa-daemon -p maa-cli)"
[ -x "$MAA" ] || fail "missing $MAA"
[ -d "$RESOURCE" ] || fail "resource dir missing: $RESOURCE"

log "root=$ROOT resource=$RESOURCE"
log "maa-discovery=$MAA_RS_DAEMON"

start_maad() {
  local tag="$1"
  "$MAAD" --resource "$RESOURCE" >"$ART/maad-$tag.out.log" 2>"$ART/maad-$tag.err.log" &
  RUNNING_PID=$!
  for _ in $(seq 1 120); do
    [ -f "$MAA_RS_DAEMON" ] && { log "maad($tag) pid=$RUNNING_PID wrote discovery"; return 0; }
    kill -0 "$RUNNING_PID" 2>/dev/null || fail "maad($tag) exited early; see $ART/maad-$tag.err.log"
    sleep 0.5
  done
  fail "timeout waiting for discovery file (maad tag=$tag)"
}

stop_maad() {
  "$MAA" rpc daemon.shutdown >/dev/null 2>&1 || true
  for _ in $(seq 1 40); do
    if ! kill -0 "$RUNNING_PID" 2>/dev/null; then break; fi
    sleep 0.25
  done
  kill -0 "$RUNNING_PID" 2>/dev/null && fail "maad did not exit after daemon.shutdown"
  RUNNING_PID=""
  for _ in $(seq 1 20); do
    [ ! -f "$MAA_RS_DAEMON" ] && return 0
    sleep 0.1
  done
  fail "discovery file was not removed on graceful shutdown"
}

# ---------- run #1 ----------
start_maad 1
cp "$MAA_RS_DAEMON" "$ART/daemon-1.json"
"$MAA" status --json > "$ART/status-1.json" || fail "maa status --json failed (run #1)"
"$MAA" ping > "$ART/ping-1.json" || fail "maa ping failed (run #1)"
"$MAA" resource info > "$ART/resource-info.json" || fail "maa resource info failed"
"$MAA" resource resolve StartUp > "$ART/resolve-StartUp.json" || fail "maa resource resolve StartUp failed"
PID1="$(field "$ART/daemon-1.json" pid)"
TOKEN1="$(field "$ART/daemon-1.json" token)"
URL1="$(field "$ART/daemon-1.json" ws_url)"
log "run #1 connected: pid=$PID1 url=$URL1 (token redacted)"
grep -q '"state": "idle"' "$ART/status-1.json" || fail "status #1 state is not idle"
grep -q '"node_count": 4076' "$ART/resource-info.json" || fail "resource.info node_count != 4076"
grep -q '"client_variant": "CN"' "$ART/resource-info.json" || fail "resource.info client_variant != CN"

# wrong token must be rejected (HTTP 401 at WS handshake → maa exits non-zero)
if "$MAA" --url "$URL1" --token "wrong-token" ping > "$ART/wrong-token.log" 2>&1; then
  fail "wrong token was accepted"
fi
log "wrong token rejected as expected"

stop_maad
log "daemon.shutdown cleaned discovery file and exited"
if "$MAA" status --json > "$ART/status-after-stop.log" 2>&1; then
  fail "status must fail after daemon shutdown (no discovery file)"
fi
log "status after shutdown fails cleanly as expected"

# ---------- run #2: daemon restart → new pid / port / token; CLI re-attaches via discovery ----------
start_maad 2
cp "$MAA_RS_DAEMON" "$ART/daemon-2.json"
PID2="$(field "$ART/daemon-2.json" pid)"
TOKEN2="$(field "$ART/daemon-2.json" token)"
URL2="$(field "$ART/daemon-2.json" ws_url)"
[ "$PID1" != "$PID2" ] || fail "restarted daemon reused pid $PID1"
[ "$TOKEN1" != "$TOKEN2" ] || fail "restarted daemon reused token"
[ "$URL1" != "$URL2" ] || fail "restarted daemon reused ws_url $URL1"
"$MAA" status --json > "$ART/status-2.json" || fail "maa status --json failed after restart"
"$MAA" ping > "$ART/ping-2.json" || fail "maa ping failed after restart"
log "run #2 re-attached: pid=$PID2 url=$URL2 (new token, redacted)"

# old token against the new daemon must be rejected
if "$MAA" --url "$URL2" --token "$TOKEN1" ping > "$ART/old-token.log" 2>&1; then
  fail "old token was accepted by restarted daemon"
fi
log "old token rejected by restarted daemon as expected"

stop_maad
log "final shutdown cleaned discovery file"

cat > "$ART/lifecycle-summary.json" <<EOF
{
  "result": "PASS",
  "run1": {"pid": $PID1, "ws_url": "$URL1"},
  "run2": {"pid": $PID2, "ws_url": "$URL2"},
  "checks": ["discovery_written", "status_idle", "ping", "resource_info_4076", "resolve_StartUp", "wrong_token_rejected", "shutdown_cleans_discovery", "status_after_shutdown_fails", "restart_new_pid_token_url", "reattach_status", "old_token_rejected"]
}
EOF
log "PASS: daemon lifecycle / discovery / token / restart-reattach checks all succeeded"
log "artifacts: $ART"