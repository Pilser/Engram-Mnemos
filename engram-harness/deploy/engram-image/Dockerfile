# Engram runtime image for the harness verification tier.
#
# Built from the prebuilt `bin/engram` at the repo root, not from source: the
# harness has no compile-time dependency on Engram, and building Engram here
# would make the harness depend on Engram's toolchain.
#
#   docker build -f engram-harness/deploy/engram-image/Dockerfile -t engram:local .
#
# Build context is the REPOSITORY ROOT because `bin/engram` lives there.

# Pinned by image ID, not tag. This host has no registry access, and the local
# `ubuntu:24.04` / `edu-base:24.04` image (id 2b147973fd86) IS this base. Using
# the ID avoids a manifest lookup entirely.
#
# The base already provides everything the binary needs — verified in the image:
#   glibc 2.39, /usr/lib/x86_64-linux-gnu/libstdc++.so.6, groupadd, useradd
# so there is no `apt-get` step. An air-gapped build host cannot reach a distro
# mirror either, and installing what is already present would fail for no gain.
FROM ubuntu:24.04

# A fixed non-root uid. The harness reads this from the image config at create
# time and chowns the per-instance data root to it, so a container can persist
# without the host directory being world-writable.
ARG ENGRAM_UID=10001
ARG ENGRAM_GID=10001
RUN groupadd --gid "${ENGRAM_GID}" engram \
 && useradd --uid "${ENGRAM_UID}" --gid "${ENGRAM_GID}" \
            --no-create-home --shell /usr/sbin/nologin engram

COPY bin/engram /usr/local/bin/engram
RUN chmod 0755 /usr/local/bin/engram

# The model seed is probed next to the binary first, then in CWD. Shipping it
# beside the binary means the reranker works with no network at all.
COPY models/reranker-seed.json /usr/local/bin/models/reranker-seed.json

# Per-instance data root. The harness bind-mounts a host directory here, so the
# path must exist and belong to the runtime uid: Engram's `ensure_data_root` is
# best-effort and only warns, which would produce a container that boots healthy
# and then silently fails to persist.
RUN mkdir -p /data/helix /run/engram /run/wrap \
 && chown -R "${ENGRAM_UID}:${ENGRAM_GID}" /data/helix /run/engram /run/wrap

# Air-gap defaults. `HELIX_TELEMETRY_LEVEL` is read by the vendored helix-metrics
# crate on every DB open and DEFAULTS TO ON; leaving it unset lets a container
# that holds no provider key still post query events to a remote endpoint.
# `DO_NOT_TRACK` overrides every other helix-metrics setting.
#
# `MNEMOS_TELEMETRY` is a DIFFERENT system: Engram's own local counters, no
# egress. It must stay `1`, not `0`. `/status` derives `degraded` and
# `providers.*.errors` from those counters, so `0` silently blinds degradation
# reporting — a container with a dead provider reports `degraded: false, []`
# and every provider at 0/0. Proven by A/B on this image: with `1`, one failed
# ingest yields `degraded: true, ["embedding"]` and `embedding (1,1)`.
ENV MNEMOS_BACKEND=disk \
    MNEMOS_DATA_ROOT=/data/helix \
    MNEMOS_TCP_ENABLED=0 \
    MNEMOS_TELEMETRY=1 \
    HELIX_TELEMETRY_LEVEL=off \
    DO_NOT_TRACK=1

USER engram:engram
WORKDIR /data/helix

# Sockets, not ports: the harness reaches this container over a mounted Unix
# socket, and the container dials the harness's provider socket for providers.
VOLUME ["/data/helix"]

ENTRYPOINT ["/usr/local/bin/engram"]
CMD ["serve"]
