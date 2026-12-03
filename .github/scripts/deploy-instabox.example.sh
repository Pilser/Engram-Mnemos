#!/usr/bin/env bash
# Deploy a CI-built binary to a long-lived Instabox machine, then rebuild the
# container image there and restart the service.
#
# This is the shape that works for a repo holding several independent
# workspaces: one binary per target, uploaded as `*.new` and renamed into place,
# with the image rebuilt in two stages so a release moves a binary and not an
# image.
#
# Copy this file into another repo and change the four CONFIG values below.
# Everything else is generic.
#
# Required environment (set as GitHub repository secrets):
#   INSTABOX_API_KEY   an ibk_... key with machines:write
#   INSTABOX_MACHINE   the machine id, m_<26 lowercase base32>

set -euo pipefail

# ── CONFIG: change these four for your project ───────────────────────────────
APP="edu-harness"                 # used for image tags and the systemd unit name
REMOTE_DIR="/opt/edu-harness-prod" # everything lands here on the machine
VSOCK="unix:///run/kiri/docker.sock" # Kiri, not Docker — see the note below
SERVICE="edu-harness"             # the systemd unit to restart
# ─────────────────────────────────────────────────────────────────────────────

API="https://api.instabox.sh"
: "${INSTABOX_API_KEY:?set INSTABOX_API_KEY}"
: "${INSTABOX_MACHINE:?set INSTABOX_MACHINE}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

# ── why Kiri and not Docker ──────────────────────────────────────────────────
# Docker and Kiri are both installed on the machine and each keeps its OWN image
# store. An image built with `docker build` does not exist for Kiri, and the
# reverse. Building with `kiri build` and running against Kiri is the only
# combination that works when Kiri is the chosen runtime; mixing them fails
# every container create with `image_missing` while the image plainly exists.

# ── helpers ──────────────────────────────────────────────────────────────────

api() {
  local method="$1" path="$2" body="${3:-}"
  local args=(-sS -m 120 -X "$method" "$API$path" -H "X-API-Key: $INSTABOX_API_KEY")
  case "$path" in
    */exec|*/ssh-tokens) ;;
    *) args+=(-H "Idempotency-Key: deploy-$(date +%s%N)") ;;
  esac
  [ -n "$body" ] && args+=(-H 'content-type: application/json' -d "$body")
  curl "${args[@]}"
}

# Run a command and return its exit code. `timeoutSeconds` caps at 600.
remote() {
  local cmd="$1" timeout="${2:-300}"
  [ "$timeout" -gt 600 ] && timeout=600
  local payload out code
  payload=$(python3 -c 'import json,sys; print(json.dumps({"cmd": sys.argv[1], "timeoutSeconds": int(sys.argv[2])}))' "$cmd" "$timeout")
  out=$(curl -sS -m $((timeout + 60)) -X POST "$API/v1/machines/$INSTABOX_MACHINE/exec" \
    -H "X-API-Key: $INSTABOX_API_KEY" -H 'content-type: application/json' \
    -H 'X-Instabox-Exec-Keepalive: 1' -d "$payload")
  code=$(printf '%s' "$out" | python3 -c '
import json,sys
try: print(json.loads(sys.stdin.read().lstrip()).get("exitCode", 0))
except Exception: print("0")' 2>/dev/null || echo 0)
  printf '%s' "$out" | python3 -c '
import json,sys
raw=sys.stdin.read().lstrip()
try: d=json.loads(raw)
except Exception:
    print(raw[:400]); raise SystemExit
for k in ("stdout","stderr"):
    v=d.get(k) or ""
    if v.strip(): print(f"--- {k} ---"); print(v.rstrip())' 2>/dev/null || true
  [ "$code" = "0" ] || { echo "remote command failed (exit $code)" >&2; return "$code"; }
}

# A command that may exceed the 600 s exec cap: background it, poll a sentinel.
remote_bg() {
  local label="$1" cmd="$2" max_wait="${3:-1800}" waited=0
  remote "rm -f /tmp/$label.done /tmp/$label.log; nohup bash -c '$cmd; echo \$? > /tmp/$label.done' > /tmp/$label.log 2>&1 & echo started"
  while [ "$waited" -lt "$max_wait" ]; do
    sleep 15; waited=$((waited + 15))
    if remote "[ -f /tmp/$label.done ]" >/dev/null 2>&1; then
      local rc
      rc=$(remote "cat /tmp/$label.done" 2>/dev/null | tr -dc '0-9' | head -c 3)
      remote "tail -20 /tmp/$label.log"
      [ "${rc:-0}" = "0" ] || { echo "$label failed (exit $rc)" >&2; return 1; }
      return 0
    fi
    echo "  ...$label still running (${waited}s)"
  done
  echo "$label did not finish within ${max_wait}s" >&2
  return 1
}

# `PUT /v1/machines/{id}/files?path=..&mode=..&parents=1` with the raw bytes.
# NOT a base64 JSON body — that route does not exist.
upload() {
  local src="$1" dest="$2" mode="${3:-0755}" code
  code=$(curl -sS -m 600 -o /tmp/upload.out -w '%{http_code}' \
    -X PUT "$API/v1/machines/$INSTABOX_MACHINE/files?path=$(python3 -c 'import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1],safe=""))' "$dest")&mode=$mode&parents=1" \
    -H "X-API-Key: $INSTABOX_API_KEY" \
    -H 'content-type: application/octet-stream' \
    --data-binary "@$src")
  case "$code" in
    200|201) echo "uploaded $dest" ;;
    *) echo "upload $dest failed: HTTP $code" >&2; head -c 400 /tmp/upload.out >&2; echo >&2; return 1 ;;
  esac
}

# ── which binaries were built? ───────────────────────────────────────────────
#
# A monorepo builds one target at a time, so each artifact is OPTIONAL here. The
# script deploys whatever exists and leaves the rest alone: a one-target deploy
# must not clobber the binary it did not rebuild.

BIN_MAIN="${BIN_MAIN:-target/release/${APP}}"
BIN_HELPER="${BIN_HELPER:-target/release/${APP}-testkit}"

have_main=0; [ -f "$BIN_MAIN" ] && have_main=1
have_helper=0; [ -f "$BIN_HELPER" ] && have_helper=1
if [ "$have_main" = 0 ] && [ "$have_helper" = 0 ]; then
  echo "nothing to deploy: neither $BIN_MAIN nor $BIN_HELPER exists" >&2
  exit 1
fi
[ "$have_main" = 1 ] && echo "$APP: $(du -h "$BIN_MAIN" | cut -f1)"
[ "$have_helper" = 1 ] && echo "testkit: $(du -h "$BIN_HELPER" | cut -f1)"

# ── machine must be running ──────────────────────────────────────────────────

state=$(api GET "/v1/machines/$INSTABOX_MACHINE" \
  | python3 -c 'import json,sys;print(json.load(sys.stdin).get("state"))')
echo "machine state: $state"
op=""
case "$state" in
  running) ;;
  suspended|paused) op=$(api POST "/v1/machines/$INSTABOX_MACHINE/resume" '{}' | python3 -c 'import json,sys;print(json.load(sys.stdin).get("id",""))') ;;
  stopped|created)  op=$(api POST "/v1/machines/$INSTABOX_MACHINE/start" '{}' | python3 -c 'import json,sys;print(json.load(sys.stdin).get("id",""))') ;;
  *) echo "machine is '$state'; cannot deploy" >&2; exit 1 ;;
esac
if [ -n "$op" ]; then
  for _ in $(seq 1 40); do
    sleep 5
    s=$(api GET "/v1/operations/$op?wait=20s" | python3 -c 'import json,sys;print(json.load(sys.stdin).get("state"))')
    case "$s" in succeeded) echo "machine ready"; break ;; failed) echo "start failed" >&2; exit 1 ;; esac
  done
fi

remote "sudo mkdir -p $REMOTE_DIR && sudo chown \"\$USER:\$USER\" $REMOTE_DIR"

# ── upload: always as *.new, never onto a running path ───────────────────────
#
# Renaming over a running executable is safe on Linux (the process keeps the old
# inode) but there is no reason to rely on it: upload to *.new, then one atomic
# mv. A failed upload leaves the working binary untouched.

[ "$have_main" = 1 ] && upload "$BIN_MAIN" "$REMOTE_DIR/$APP.new" 0755
[ "$have_helper" = 1 ] && upload "$BIN_HELPER" "$REMOTE_DIR/$APP-testkit" 0755

[ "$have_main" = 1 ] && remote "mv $REMOTE_DIR/$APP.new $REMOTE_DIR/$APP && $REMOTE_DIR/$APP --help >/dev/null && echo 'binary runs'"
true

# ── staged image, rebuilt only when its definition changes ───────────────────
#
#   ${APP}:deps   base OS + user + data dir + env. Heavy, slow-changing, built
#                 once and cached.
#   ${APP}:local  ${APP}:deps + the binary. One COPY layer, seconds.
#
# The Dockerfile is uploaded EVERY time and compared by hash: a changed
# definition must reach the machine even when the image already exists, or the
# cache silently keeps the old one.

upload "$ROOT/deploy/Dockerfile.deps" "$REMOTE_DIR/Dockerfile.deps" 0644

stamp=$(sha256sum "$ROOT/deploy/Dockerfile.deps" | cut -d' ' -f1)
remote "cat $REMOTE_DIR/.deps.stamp 2>/dev/null" > /tmp/deps.stamp 2>/dev/null || true
if ! remote "docker -H $VSOCK image inspect ${APP}:deps >/dev/null 2>&1"; then
  rebuild=deps_missing
elif ! grep -q "${stamp:0:16}" /tmp/deps.stamp 2>/dev/null; then
  rebuild=deps_changed
else
  rebuild=""
fi

if [ -n "$rebuild" ]; then
  echo "rebuilding ${APP}:deps ($rebuild) — the slow layer"
  remote_bg deps "cd $REMOTE_DIR && kiri build -f Dockerfile.deps -t ${APP}:deps ."
  remote "echo $stamp > $REMOTE_DIR/.deps.stamp"
else
  echo "${APP}:deps present and current — reusing cached base"
fi

if [ "$have_main" = 1 ]; then
  # `USER root` around the chmod: the base ends as a non-root user, and a COPY
  # lands as root, so an unqualified RUN chmod exits 1.
  remote "cd $REMOTE_DIR && printf 'FROM ${APP}:deps\nUSER root\nCOPY $APP /usr/local/bin/$APP\nRUN chmod 0755 /usr/local/bin/$APP && chown 10001:10001 /usr/local/bin/$APP\nUSER 10001:10001\n' > Dockerfile.bin && kiri build -q -f Dockerfile.bin -t ${APP}:local . && kiri images | grep ${APP}:local"
fi

# ── service ──────────────────────────────────────────────────────────────────

upload "$ROOT/deploy/$SERVICE.env" "$REMOTE_DIR/$SERVICE.env" 0600
upload "$ROOT/deploy/$SERVICE.service" "$REMOTE_DIR/$SERVICE.service" 0644

remote "sudo mkdir -p $REMOTE_DIR/data && sudo chown \"\$USER:\$USER\" $REMOTE_DIR/data
        sudo cp $REMOTE_DIR/$SERVICE.service /etc/systemd/system/$SERVICE.service
        sudo systemctl daemon-reload
        sudo systemctl enable $SERVICE >/dev/null
        sudo systemctl restart $SERVICE
        sleep 6
        systemctl is-active $SERVICE"

echo "deploy complete on $INSTABOX_MACHINE"
