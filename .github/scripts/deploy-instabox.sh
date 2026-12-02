#!/usr/bin/env bash
# Ship a CI-built Engram binary to the long-lived Instabox machine and rebuild
# the image there.
#
# Called by `.github/workflows/ci.yml` for `task=deploy`. Requires:
#   INSTABOX_API_KEY   an ibk_... key with machines:write
#   INSTABOX_MACHINE   the machine id, m_<26 lowercase base32>
#
# Why the image is rebuilt rather than pushed: the machine keeps `engram:deps`
# (base OS, uid 10001, /data/helix, air-gap ENV) built once from
# engram-harness/deploy/engram-image/Dockerfile. A deploy copies the binary in
# and rebuilds only the COPY layer, so a 105 MB binary crosses the uplink
# instead of a 128 MB image, and CI stays the only place a binary is built.
#
# The host is Debian 13 (glibc 2.41); the image is ubuntu:24.04 (glibc 2.39),
# so a binary linked on the runner runs there. Do not swap the base without
# checking that.

set -euo pipefail

API="https://api.instabox.sh"
: "${INSTABOX_API_KEY:?set INSTABOX_API_KEY}"
: "${INSTABOX_MACHINE:?set INSTABOX_MACHINE}"

# Repository root, so the script can upload the staged Dockerfile and the model
# seed relative to itself rather than to the caller's CWD.
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

BIN="${BIN:-target/release/engram}"
[ -f "$BIN" ] || { echo "missing $BIN — the release build must run first" >&2; exit 1; }
echo "deploying $(du -h "$BIN" | cut -f1) binary $BIN to $INSTABOX_MACHINE"

# ── helpers ──────────────────────────────────────────────────────────────────

api() {
  local method="$1" path="$2" body="${3:-}"
  local args=(-sS -m 120 -X "$method" "$API$path" -H "X-API-Key: $INSTABOX_API_KEY")
  # Mutations need an idempotency key; exec and ssh-tokens do not.
  case "$path" in
    */exec|*/ssh-tokens) ;;
    *) args+=(-H "Idempotency-Key: deploy-$(date +%s%N)") ;;
  esac
  [ -n "$body" ] && args+=(-H 'content-type: application/json' -d "$body")
  curl "${args[@]}"
}

# Run a command in the machine over the API and return its exit code.
# `exec` returns when the command exits. `timeoutSeconds` is capped at 600 by
# the API, so a longer job (a cold image build) must be started in the
# background and polled — see `remote_bg`.
remote() {
  local cmd="$1" timeout="${2:-300}"
  [ "$timeout" -gt 600 ] && timeout=600
  local payload
  payload=$(python3 -c 'import json,sys; print(json.dumps({"cmd": sys.argv[1], "timeoutSeconds": int(sys.argv[2])}))' "$cmd" "$timeout")
  local out
  out=$(curl -sS -m $((timeout + 60)) -X POST "$API/v1/machines/$INSTABOX_MACHINE/exec" \
    -H "X-API-Key: $INSTABOX_API_KEY" -H 'content-type: application/json' \
    -H 'X-Instabox-Exec-Keepalive: 1' -d "$payload")
  local code
  code=$(printf '%s' "$out" | python3 -c '
import json,sys
raw=sys.stdin.read().lstrip()
try:
    d=json.loads(raw)
except Exception:
    print("0"); raise SystemExit
print(d.get("exitCode", 0))
' 2>/dev/null || echo 0)
  printf '%s' "$out" | python3 -c '
import json,sys
raw=sys.stdin.read().lstrip()
try:
    d=json.loads(raw)
except Exception:
    print(raw[:400]); raise SystemExit
for k in ("stdout","stderr"):
    v=d.get(k) or ""
    if v.strip():
        print(f"--- {k} ---"); print(v.rstrip())
' 2>/dev/null || true
  if [ "$code" != "0" ]; then
    echo "remote command failed (exit $code)" >&2
    return "$code"
  fi
}

# Run a command that may exceed the 600 s exec cap: start it in the background
# writing a log and a sentinel file, then poll for the sentinel.
remote_bg() {
  local label="$1" cmd="$2" max_wait="${3:-1800}"
  remote "rm -f /tmp/$label.done /tmp/$label.log; nohup bash -c '$cmd; echo \$? > /tmp/$label.done' > /tmp/$label.log 2>&1 & echo started"
  local waited=0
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

# Upload a file: `PUT /v1/machines/{id}/files?path=…&mode=…&parents=1` with the
# raw bytes as the body (application/octet-stream). The base64-in-JSON form I
# first guessed does not exist; this is the documented route and it avoids
# inflating the payload by a third.
upload() {
  local src="$1" dest="$2" mode="${3:-0755}"
  local code
  code=$(curl -sS -m 600 -o /tmp/upload.out -w '%{http_code}' \
    -X PUT "$API/v1/machines/$INSTABOX_MACHINE/files?path=$(python3 -c 'import urllib.parse,sys;print(urllib.parse.quote(sys.argv[1],safe=""))' "$dest")&mode=$mode&parents=1" \
    -H "X-API-Key: $INSTABOX_API_KEY" \
    -H 'content-type: application/octet-stream' \
    --data-binary "@$src")
  if [ "$code" != "200" ] && [ "$code" != "201" ]; then
    echo "upload $dest failed: HTTP $code" >&2
    head -c 400 /tmp/upload.out >&2; echo >&2
    return 1
  fi
  echo "uploaded $dest"
}

# ── make sure the machine is running ─────────────────────────────────────────

state=$(api GET "/v1/machines/$INSTABOX_MACHINE" \
  | python3 -c 'import json,sys;print(json.load(sys.stdin).get("state"))')
echo "machine state: $state"
case "$state" in
  running) ;;
  suspended|paused)
    echo "resuming..."
    op=$(api POST "/v1/machines/$INSTABOX_MACHINE/resume" '{}' \
      | python3 -c 'import json,sys;print(json.load(sys.stdin).get("id",""))')
    ;;
  stopped|created)
    echo "starting..."
    op=$(api POST "/v1/machines/$INSTABOX_MACHINE/start" '{}' \
      | python3 -c 'import json,sys;print(json.load(sys.stdin).get("id",""))')
    ;;
  *) echo "machine is '$state'; cannot deploy" >&2; exit 1 ;;
esac

if [ -n "${op:-}" ]; then
  for _ in $(seq 1 40); do
    sleep 5
    s=$(api GET "/v1/operations/$op?wait=20s" \
      | python3 -c 'import json,sys;print(json.load(sys.stdin).get("state"))')
    case "$s" in
      succeeded) echo "machine ready"; break ;;
      failed)    echo "start/resume failed" >&2; exit 1 ;;
    esac
  done
fi

# ── lay the binary down ──────────────────────────────────────────────────────

remote 'sudo mkdir -p /opt/engram/bin && sudo chown $USER /opt/engram/bin && echo ok'
upload "$BIN" "/opt/engram/engram.new" 0755
remote 'chmod +x /opt/engram/engram.new && mv /opt/engram/engram.new /opt/engram/engram && /opt/engram/engram --help >/dev/null && echo "binary runs"'

# ── rebuild the image: staged base first, then the binary layer ──────────────
#
# Two images, two lifetimes:
#
#   engram:deps   ubuntu + uid 10001 + /data/helix + air-gap ENV. Heavy (118 MB)
#                 and slow-changing, so it is built ONCE and cached.
#   engram:local  engram:deps + the CI-built binary. One COPY layer, seconds.
#
# Building the base here (rather than expecting an operator to have done it)
# means `task=deploy` is the only command anyone runs. The target host has
# registry access, so this works even though the dev laptop does not.

# The Dockerfile is uploaded every time: a change to it must reach the machine
# even when `engram:deps` already exists, or the cached base silently keeps the
# old definition. The stamp decides whether to rebuild.
upload "$ROOT/engram-harness/deploy/engram-image/Dockerfile.deps" /opt/engram/Dockerfile.deps 0644

stamp=$(sha256sum "$ROOT/engram-harness/deploy/engram-image/Dockerfile.deps" | cut -d' ' -f1)
remote "cat /opt/engram/.deps.stamp 2>/dev/null" > /tmp/deps.stamp 2>/dev/null || true
if ! remote 'docker image inspect engram:deps >/dev/null 2>&1'; then
  rebuild=deps_missing
elif ! grep -q "${stamp:0:16}" /tmp/deps.stamp 2>/dev/null; then
  rebuild=deps_changed
else
  rebuild=""
fi

if [ -n "$rebuild" ]; then
  echo "rebuilding engram:deps ($rebuild) — the slow layer, ~2 min"
  upload "$ROOT/models/reranker-seed.json" /opt/engram/reranker-seed.json 0644
  remote_bg deps 'cd /opt/engram && docker build -f Dockerfile.deps -t engram:deps .'
  remote "echo $stamp > /opt/engram/.deps.stamp"
else
  echo "engram:deps present and current — reusing cached base"
fi

# The binary layer. Kept as a here-doc so the repo does not carry a Dockerfile
# whose only content is one COPY of a file that does not exist in git.
#
# `chmod` runs as USER root, not the image's `engram`: the base ends with
# `USER engram:engram`, and a COPY lands as root, so an unqualified RUN chmod
# would execute as `engram` and fail with exit 1.
remote 'cd /opt/engram && {
  printf "FROM engram:deps\nUSER root\nCOPY engram /usr/local/bin/engram\nRUN chmod 0755 /usr/local/bin/engram && chown 10001:10001 /usr/local/bin/engram\nUSER engram:engram\n" > Dockerfile.bin
  docker build -q -f Dockerfile.bin -t engram:local . && docker images engram:local --format "built {{.Repository}}:{{.Tag}} {{.Size}}"
}'

echo "deploy complete: engram:local on $INSTABOX_MACHINE"
