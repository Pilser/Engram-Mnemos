#!/usr/bin/env bash
# Build the Engram runtime image from the prebuilt `bin/engram`.
#
# WHY THIS IS NOT `docker build`
# ------------------------------
# This host's Docker runs on Kiri with no registry access. BuildKit insists on
# resolving `FROM` metadata even when the base image is already local, and fails:
#
#   ERROR: failed to resolve source metadata for docker.io/library/ubuntu:
#          dial tcp 172.17.0.1:47391: i/o timeout
#
# `docker build --pull=false`, `kiri build`, and `kiri raw run` all still
# resolve. So this script assembles the image from the base that is already
# present (ubuntu:24.04, which is the same image id as edu-base:24.04) with
# `docker create` + `docker exec` + `docker commit`. Every step is offline.
#
# On a host with registry access, `docker build -f Dockerfile -t engram:local .`
# from the repo root is equivalent — the Dockerfile and this script must stay in
# sync. The Dockerfile is the readable specification; this is the offline path.
#
# Usage:  engram-harness/deploy/engram-image/build-offline.sh [IMAGE_TAG]
# Run from: the repository root.

set -euo pipefail

TAG="${1:-engram:local}"
BASE="ubuntu:24.04"
UID_GID="${ENGRAM_UID:-10001}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
BIN="$ROOT/bin/engram"
SEED="$ROOT/models/reranker-seed.json"

[ -f "$BIN" ]  || { echo "missing $BIN — build Engram first (CI task=release)" >&2; exit 1; }
[ -f "$SEED" ] || echo "warning: $SEED missing; the reranker seed will not be baked in" >&2

echo "base:  $BASE (must already exist locally)"
echo "image: $TAG"
echo "binary: $BIN ($(du -h "$BIN" | cut -f1))"

container="$(docker create "$BASE" sleep infinity)"
cleanup() { docker rm -f "$container" >/dev/null 2>&1 || true; }
trap cleanup EXIT

docker cp "$BIN" "$container:/usr/local/bin/engram"
if [ -f "$SEED" ]; then
  docker cp "$SEED" "$container:/usr/local/share/reranker-seed.json"
fi

docker start "$container" >/dev/null

docker exec "$container" sh -euc "
  chmod 0755 /usr/local/bin/engram
  mkdir -p /usr/local/bin/models
  if [ -f /usr/local/share/reranker-seed.json ]; then
    mv /usr/local/share/reranker-seed.json /usr/local/bin/models/reranker-seed.json
  fi
  groupadd --gid $UID_GID engram
  useradd --uid $UID_GID --gid $UID_GID --no-create-home --shell /usr/sbin/nologin engram
  mkdir -p /data/helix /run/engram /run/wrap
  chown -R $UID_GID:$UID_GID /data/helix /run/engram /run/wrap
  /usr/local/bin/engram --help > /dev/null
"

docker stop "$container" >/dev/null

docker commit \
  --change "USER $UID_GID:$UID_GID" \
  --change 'WORKDIR /data/helix' \
  --change 'ENV MNEMOS_BACKEND=disk' \
  --change 'ENV MNEMOS_DATA_ROOT=/data/helix' \
  --change 'ENV MNEMOS_TCP_ENABLED=0' \
  --change 'ENV MNEMOS_TELEMETRY=1' \
  --change 'ENV HELIX_TELEMETRY_LEVEL=off' \
  --change 'ENV DO_NOT_TRACK=1' \
  --change 'ENTRYPOINT ["/usr/local/bin/engram"]' \
  --change 'CMD ["serve"]' \
  --change 'VOLUME ["/data/helix"]' \
  "$container" "$TAG" >/dev/null

echo
echo "built $TAG"
docker images "$TAG" --format '  {{.Repository}}:{{.Tag}}  {{.ID}}  {{.Size}}'
echo
echo "smoke test:  docker run --rm -e MNEMOS_TCP_ENABLED=1 $TAG"
echo "then:        curl -s localhost:4545/health"
