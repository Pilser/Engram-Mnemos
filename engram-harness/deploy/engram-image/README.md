# Engram image for the harness verification tier

The H07 testkit needs a real Engram process to prove checks 1, 6, 7 and 8. This
directory produces it from the prebuilt `bin/engram`.

| File | Purpose |
|---|---|
| `Dockerfile` | The readable specification. Use it on any host with registry access. |
| `build-offline.sh` | The path that works **on this machine**. |

## Which one to use here

**`build-offline.sh`.** This host's Docker runs on Kiri with no registry access,
and BuildKit resolves `FROM` metadata even when the base image is already local:

```
ERROR: failed to resolve source metadata for docker.io/library/ubuntu:24.04
       dial tcp 172.17.0.1:47391: i/o timeout
```

`docker build --pull=false`, `kiri build`, `kiri build-with docker` and
`kiri raw run` all still resolve, so none of them work here. The script assembles
the image from the base that is already present (`ubuntu:24.04`, the same image
id as `edu-base:24.04`) with `create` + `cp` + `exec` + `commit`. No registry.

```sh
# from the repository root
engram-harness/deploy/engram-image/build-offline.sh        # -> engram:local
docker images engram
```

The two files must stay in sync: the Dockerfile is the specification, the script
is the offline equivalent.

## What the image guarantees

| Property | Value | Why it matters |
|---|---|---|
| Base | `ubuntu:24.04` (glibc 2.39) | `bin/engram` is dynamically linked; the CI release artifact targets the same glibc |
| Runtime uid | `engram`, uid/gid `10001` | The harness reads `config.user` and chowns the data root to it, so persistence works without world-writable dirs |
| `/data/helix` | exists, owned by 10001 | Engram's `ensure_data_root` only *warns* on failure, so a missing or unwritable root yields a container that boots healthy and then silently fails to persist |
| `HELIX_TELEMETRY_LEVEL` | `off` | Read by the vendored `helix-metrics` crate on every DB open and **defaults to on** — a container holding no provider key would still post query events |
| `DO_NOT_TRACK` | `1` | Overrides every other helix-metrics setting |
| `MNEMOS_TELEMETRY` | `0` | Engram's own JSONL recorder, a separate system |
| `MNEMOS_TCP_ENABLED` | `0` | Socket-only. The harness reaches the container through a mounted Unix socket |
| `OPENAI_API_KEY` | unset | The keyless guarantee: the harness injects auth outbound |
| Reranker seed | `/usr/local/bin/models/reranker-seed.json` | Probed next to the binary, so the reranker works with no network |

## Smoke test

```sh
docker run -d --name engram-smoke -e MNEMOS_TCP_ENABLED=1 engram:local
docker logs engram-smoke
# expect: first-boot setup ok (v2, dim=1536); mnemos-mcp-http listening on ...:4545/cli
docker rm -f engram-smoke
```

## Rebuilding after a new `bin/engram`

Re-run `build-offline.sh`. It rebuilds from scratch each time, so there is no
stale-layer risk. `bin/engram` is git-ignored, so a fresh clone needs either a
CI release artifact or a local `cargo build --release -p mnemos-app` first.
