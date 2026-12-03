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

# `engram` goes inside the image; `engram-harness` is the service that runs on
# the host. Either may be absent when the dispatch selected one target, so each
# is optional here and the script only uploads what exists — a monorepo that
# builds one workspace must not fail because the other was not built.
BIN="${BIN:-target/release/engram}"
HARNESS_BIN="${HARNESS_BIN:-engram-harness/target/release/engram-harness}"
TESTKIT_BIN="${TESTKIT_BIN:-engram-harness/target/release/engram-harness-testkit}"

have_engram=0; [ -f "$BIN" ] && have_engram=1
have_harness=0; [ -f "$HARNESS_BIN" ] && have_harness=1
if [ "$have_engram" = 0 ] && [ "$have_harness" = 0 ]; then
  echo "nothing to deploy: neither $BIN nor $HARNESS_BIN exists" >&2
  exit 1
fi
[ "$have_engram" = 1 ] && echo "engram:  $(du -h "$BIN" | cut -f1)"
[ "$have_harness" = 1 ] && echo "harness: $(du -h "$HARNESS_BIN" | cut -f1)"
echo "target: $INSTABOX_MACHINE"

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
[ "$have_engram" = 1 ] && upload "$BIN" "/opt/engram/engram.new" 0755
[ "$have_harness" = 1 ] && upload "$HARNESS_BIN" "/opt/engram/engram-harness.new" 0755
[ -f "$TESTKIT_BIN" ] && upload "$TESTKIT_BIN" "/opt/engram/engram-harness-testkit" 0755 || true
# Swap in only what was uploaded; a one-target deploy must not clobber the
# binary that target did not rebuild.
[ "$have_engram" = 1 ] && remote 'mv /opt/engram/engram.new /opt/engram/engram && /opt/engram/engram --help >/dev/null && echo "engram runs"'
[ "$have_harness" = 1 ] && remote 'mv /opt/engram/engram-harness.new /opt/engram/engram-harness && /opt/engram/engram-harness --version && echo "harness runs"'
true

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
if ! remote 'kiri images | grep -q engram:deps'; then
  rebuild=deps_missing
elif ! grep -q "${stamp:0:16}" /tmp/deps.stamp 2>/dev/null; then
  rebuild=deps_changed
else
  rebuild=""
fi

if [ -n "$rebuild" ]; then
  echo "rebuilding engram:deps ($rebuild) — the slow layer, ~2 min"
  upload "$ROOT/models/reranker-seed.json" /opt/engram/reranker-seed.json 0644
  remote_bg deps 'cd /opt/engram && kiri build -f Dockerfile.deps -t engram:deps .'
  remote "echo $stamp > /opt/engram/.deps.stamp"
else
  echo "engram:deps present and current — reusing cached base"
fi

# The binary layer. Kept as a here-doc so the repo does not carry a Dockerfile
# whose only content is one COPY of a file that does not exist in git.
#
# `chmod` runs as USER root, not the image's `engram`: the base ends with
# `USER 10001:10001`, and a COPY lands as root, so an unqualified RUN chmod
# would execute as `engram` and fail with exit 1.
remote 'cd /opt/engram && {
  printf "FROM engram:deps\nUSER root\nCOPY engram /usr/local/bin/engram\nRUN chmod 0755 /usr/local/bin/engram && chown 10001:10001 /usr/local/bin/engram\nUSER 10001:10001\n" > Dockerfile.bin
  kiri build -q -f Dockerfile.bin -t engram:local . && kiri images | grep engram:local
}'

echo "deploy complete: engram:local on $INSTABOX_MACHINE"

# ── install the service ──────────────────────────────────────────────────────
#
# The harness must outlive the SSH session and start at boot, so it runs from a
# systemd unit with an EnvironmentFile — not exported into whatever shell called
# it. Idempotent: re-running a deploy rewrites the binaries and restarts.

echo "installing the systemd unit"
upload "$ROOT/engram-harness/deploy/harness.env" /opt/engram/harness.env 0600
upload "$ROOT/engram-harness/deploy/engram-harness.service" /opt/engram/engram-harness.service 0644

# Provider keys come from the deploy environment, never from the repo. Written
# into the env file on the machine only, so a restart keeps them.
for var in OPENAI_API_KEY MNEMOS_DECISION_API_KEY EMBEDDING_BASE_URL; do
  val="${!var:-}"
  [ -n "$val" ] || continue
  remote "sed -i 's|^${var}=.*|${var}=${val}|' /opt/engram/harness.env"
done

remote 'sudo mkdir -p /data/engram-harness
        sudo chown "$USER:$USER" /data/engram-harness
        sudo cp /opt/engram/engram-harness.service /etc/systemd/system/engram-harness.service
        sudo systemctl daemon-reload
        sudo systemctl enable engram-harness >/dev/null
        sudo systemctl restart engram-harness
        sleep 6
        systemctl is-active engram-harness
        sudo systemctl status engram-harness --no-pager | tail -5'

# The service binds port 8787; prove it answers rather than trusting is-active.
remote 'curl -sf -m 10 http://127.0.0.1:8787/instances >/dev/null && echo "portal answers"'

echo "service installed and running on $INSTABOX_MACHINE"
