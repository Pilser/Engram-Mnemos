#!/usr/bin/env bash
# Run Engram with every provider call going through the Python proxy.
#
# This is the whole point of the rig: the `engram` process holds **no** provider
# key. It dials the proxy over a unix socket; the proxy holds the keys and makes
# the only outbound HTTPS calls.
#
#   ./deploy/run-local.sh up      # start proxy + daemon, wait for the socket
#   ./deploy/run-local.sh down    # stop both, remove sockets
#   ./deploy/run-local.sh env     # print the environment Engram will use
#
# Keys are read from deploy/.env when present, else from the repo .env, and are
# passed ONLY to the proxy process. Engram receives them blanked.
set -euo pipefail

cd "$(dirname "$0")/.."

PROXY_SOCKET="${PROXY_SOCKET:-/tmp/engram-provider.sock}"
ENGRAM_SOCKET="${MNEMOS_UNIX_SOCKET:-/tmp/engram.sock}"
RUN_DIR="${RUN_DIR:-/tmp/engram-run}"
KEY_SOURCE="${KEY_SOURCE:-}"
PROXY_PID="$RUN_DIR/proxy.pid"
DAEMON_PID="$RUN_DIR/daemon.pid"

# Keys the proxy owns. Never exported into Engram's environment.
KEY_VARS=(OPENAI_API_KEY XAI_API_KEY DEEPSEEK_API_KEY ANTHROPIC_API_KEY MNEMOS_DECISION_API_KEY)

pick_env_file() {
  if [ -n "$KEY_SOURCE" ] && [ -f "$KEY_SOURCE" ]; then echo "$KEY_SOURCE"; return; fi
  if [ -f deploy/.env ]; then echo deploy/.env; return; fi
  echo .env
}

# Read one key without sourcing the file (it may contain shell-unsafe values).
#
# `|| true` on the pipeline: a missing key makes `grep` exit 1, and under
# `set -e` a command substitution inherits that, aborting startup for every
# deployment that uses only some providers.
read_key() {
  local name="$1" file="$2"
  { grep -E "^${name}=" "$file" 2>/dev/null || true; } | tail -1 | cut -d= -f2- | tr -d '\r'
}

cmd_env() {
  local file; file="$(pick_env_file)"
  echo "# key source: $file (proxy only)"
  echo "PROXY_SOCKET=$PROXY_SOCKET"
  echo
  echo "# Engram environment: no provider key, every base URL points at the proxy"
  cat <<EOF
MNEMOS_UNIX_SOCKET=$ENGRAM_SOCKET
MNEMOS_TCP_ENABLED=0
MNEMOS_SOCKET=$ENGRAM_SOCKET
OPENAI_BASE_URL=http+unix://$PROXY_SOCKET?host=localhost
EMBEDDING_BASE_URL=http+unix://$PROXY_SOCKET?host=localhost
MNEMOS_DECISION_BASE_URL=http+unix://$PROXY_SOCKET?host=localhost
OPENAI_API_KEY=
MNEMOS_DECISION_API_KEY=
EOF
  # Non-secret settings pass through unchanged.
  grep -E '^(LLM_PROVIDER|LLM_MODEL|EMBEDDING_PROVIDER|EMBEDDING_MODEL|EMBEDDING_DIM|MNEMOS_DECISION_MODEL|MNEMOS_BACKEND|MNEMOS_DATABASE)=' "$file" 2>/dev/null || true
}

cmd_up() {
  local file; file="$(pick_env_file)"
  mkdir -p "$RUN_DIR"
  rm -f "$PROXY_SOCKET" "$ENGRAM_SOCKET"

  echo "keys:   $file -> proxy only"
  echo "proxy:  $PROXY_SOCKET"
  echo "engram: $ENGRAM_SOCKET"

  # 1. Proxy gets the keys and its upstream URLs. `env` keeps both out of this
  # shell. The base URLs are as important as the keys: without them the proxy
  # falls back to api.openai.com and sends an inception key to OpenAI, which
  # returns a perfectly truthful 401 about the wrong vendor.
  local proxy_args=(PROXY_SOCKET="$PROXY_SOCKET" PROXY_VERBOSE="${PROXY_VERBOSE:-0}")
  for name in "${KEY_VARS[@]}" LLM_PROVIDER OPENAI_BASE_URL EMBEDDING_PROVIDER \
              EMBEDDING_BASE_URL MNEMOS_DECISION_BASE_URL; do
    local value; value="$(read_key "$name" "$file")"
    # `[ ... ] && ...` as the last statement would return 1 for an absent key
    # and `set -e` would abort the script mid-startup.
    if [ -n "$value" ]; then
      proxy_args+=("$name=$value")
    fi
  done
  setsid env "${proxy_args[@]}" python3 -m deploy.proxy >"$RUN_DIR/proxy.log" 2>&1 < /dev/null &
  echo $! > "$PROXY_PID"

  # 2. Engram gets base URLs and NO keys.
  local engram_env=(
    MNEMOS_UNIX_SOCKET="$ENGRAM_SOCKET"
    MNEMOS_TCP_ENABLED=0
    MNEMOS_SOCKET="$ENGRAM_SOCKET"
    MNEMOS_BACKEND="${MNEMOS_BACKEND:-memory}"
    MNEMOS_TELEMETRY="${MNEMOS_TELEMETRY:-1}"
    # The embedded Helix engine posts query events to
    # telemetry.helix-db.com/v1/events on its own. Values are redacted (a
    # canary never appeared), but it is still a fourth-vendor egress from the
    # process that is supposed to only ever dial the proxy. `off` is the
    # documented switch (`HELIX_TELEMETRY_LEVEL`, metrics/src/cli/config.rs).
    HELIX_TELEMETRY_LEVEL=off
    OPENAI_BASE_URL="http+unix://$PROXY_SOCKET?host=localhost"
    EMBEDDING_BASE_URL="http+unix://$PROXY_SOCKET?host=localhost"
    MNEMOS_DECISION_BASE_URL="http+unix://$PROXY_SOCKET?host=localhost"
    OPENAI_API_KEY=
    MNEMOS_DECISION_API_KEY=
  )
  while IFS= read -r line; do
    case "$line" in
      LLM_PROVIDER=*|LLM_MODEL=*|EMBEDDING_PROVIDER=*|EMBEDDING_MODEL=*|EMBEDDING_DIM=*|MNEMOS_DECISION_MODEL=*)
        engram_env+=("$line") ;;
    esac
  done < "$file"

  setsid env "${engram_env[@]}" ./bin/engram serve >"$RUN_DIR/engram.log" 2>&1 < /dev/null &
  echo $! > "$DAEMON_PID"

  # 3. Wait for both sockets to accept.
  for _ in $(seq 1 100); do
    [ -S "$PROXY_SOCKET" ] && [ -S "$ENGRAM_SOCKET" ] && break
    sleep 0.1
  done
  [ -S "$ENGRAM_SOCKET" ] || { echo "engram socket never appeared; see $RUN_DIR/engram.log" >&2; exit 1; }
  echo
  echo "engram ready. logs: $RUN_DIR"
  echo "  proxy  $(cat "$PROXY_PID")  $(tail -1 "$RUN_DIR/proxy.log" 2>/dev/null)"
  echo "  daemon $(cat "$DAEMON_PID")  $(tail -1 "$RUN_DIR/engram.log" 2>/dev/null)"
}

cmd_down() {
  for f in "$DAEMON_PID" "$PROXY_PID"; do
    [ -f "$f" ] && kill "$(cat "$f")" 2>/dev/null || true
    rm -f "$f"
  done
  # Fall back to a pattern kill so a stale pid file cannot leak a process.
  pkill -f "bin/engram serve" 2>/dev/null || true
  pkill -f "deploy.proxy" 2>/dev/null || true
  rm -f "$PROXY_SOCKET" "$ENGRAM_SOCKET"
  echo "stopped"
}

case "${1:-}" in
  up) cmd_up ;;
  down) cmd_down ;;
  env) cmd_env ;;
  *) echo "usage: $0 up|down|env" >&2; exit 2 ;;
esac
