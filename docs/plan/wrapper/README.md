# Engram Wrapper — Vision

Status: **vision only. No implementation plan, no code.** This folder exists so the idea is
captured before anyone starts building it, and so the Engram-side contracts it depends on
are written down while they are fresh.

What lives here:

- [`README.md`](README.md) — what the wrapper is, and what it is not
- [`01-spawning-containers.md`](01-spawning-containers.md) — one control plane, many Engram
  containers
- [`02-control-interface.md`](02-control-interface.md) — what "internal UI controls" means
  and how a caller reaches it

The Engram-side half of this contract is implemented in
`docs/plan/impl/12-unix-socket.md` (inbound socket) and
`docs/plan/impl/13-provider-transport.md` (outbound through the wrapper). Nothing in this
folder changes those; it consumes them.

---

## 1. What it is

A single process that does three jobs at once:

| Job | In one sentence |
|---|---|
| **Egress proxy** | The only thing in the deployment that talks to LLM/decision providers. |
| **Container supervisor** | Spawns, configures, and reaps N Engram containers, each with its own identity and storage. |
| **Control plane** | Exposes one endpoint through which every spawned Engram's internal UI/control surface is reachable. |

```text
                        ┌──────────── wrapper ─────────────────────────────┐
                        │                                                  │
   operator/agent ─────►│  control plane   /ui, /instances, /instances/<id>│
                        │                                                  │
                        │  supervisor      docker API                      │
                        │    ├─ engram-a1b2  (socket, own data root)       │
                        │    ├─ engram-c3d4  (socket, own data root)       │
                        │    └─ engram-e5f6  (socket, own data root)       │
                        │                                                  │
                        │  provider proxy  /v1/systemone, /v1/embeddings    │
                        └───────────────┬──────────────────────────────────┘
                                        │ HTTPS (the only egress)
                                        ▼
                                  provider APIs
```

## 2. What it is not

Naming these up front prevents scope creep, which is the main risk with a component like
this.

- **Not a new API for memory.** Engram already has a CLI, an HTTP mirror, and three MCP
  surfaces. The wrapper multiplexes *configuration and control*, not memory operations.
- **Not a decision engine.** It does not answer questions, choose domains, or rank results.
  It forwards.
- **Not a data store.** It holds no memories, no vectors, no artifact bytes. Every Engram
  container owns its own.
- **Not an orchestrator.** No scheduling, no autoscaling, no service mesh. Docker's API is
  used to create/start/stop/inspect; that is the whole remit.
- **Not required.** Every Engram feature must work without a wrapper. If the wrapper is
  down, Engram degrades (CRR-only recall) rather than failing.

## 3. Why it exists

Two concrete pressures:

1. **Air-gapped containers.** A container with no egress still needs LLM and decision calls.
   Something outside must place them. Putting a proxy *outside* is safer than putting a key
   *inside*.
2. **Many instances, one operator.** Running five Engram containers (per project, per team,
   per domain) means five data roots, five sockets, five sets of health checks. A wrapper
   turns that into one endpoint and one place to look.

## 4. The contracts it depends on (already specified in `impl/`)

| Contract | Spec | Why it matters here |
|---|---|---|
| Engram listens on `MNEMOS_UNIX_SOCKET` | `12-unix-socket.md` | The wrapper mounts this socket into the container. |
| Engram dials `http+unix://…` for providers | `13-provider-transport.md` | The wrapper listens on that socket. |
| `MNEMOS_INSTANCE_ID` → `X-Engram-Instance` | `02-config-env.md`, `13` | Per-instance policy and cost attribution. |
| Socket path is the identity authority | `interfaces-and-airgapped-containers.md §3.2` | The mount decides identity; the header corroborates. |
| `status` reports `degraded`, transport, decisions | `14-telemetry-and-status.md` | The wrapper aggregates these; it does not invent them. |

## 5. Hard rules for whoever builds it

These come from the Engram side and are not negotiable, because Engram's behaviour depends
on them.

1. **No provider key ever enters an Engram container.** The wrapper injects it outbound.
2. **The wrapper is dumb and fast.** It must not retry, cache, or reinterpret decisions.
   Engram owns retry and circuit breaking (`impl/08`). Two retry layers multiply traffic.
3. **A wrapper failure is a degradation, not a crash.** Engram already handles an unreachable
   provider; do not turn that into an error the operator sees as "Engram is broken".
4. **Never buffer a whole response to inspect it.** Stream where the protocol allows. The
   wrapper is on the hot path of every ingest.
5. **Log identity + usage, never content.** Same rule as the decision cache: hashes and
   counts, not text.

## 6. Open questions (to settle before any implementation planning)

1. **Language and packaging.** Rust (shares the workspace, single binary) vs a small Go
   service (better Docker API ergonomics). Not decided here.
2. **Docker socket exposure.** The wrapper needs `/var/run/docker.sock`, which is
   root-equivalent. Is running *it* in a container acceptable, or must it be a host process?
   This decision shapes the whole security story.
3. **Control-plane auth.** Who may call `/instances/<id>/…`? Bearer token, mTLS, or
   filesystem permissions on the control socket?
4. **Instance lifecycle ownership.** Does the wrapper restart a dead Engram container, or
   only report it? Auto-restart means it owns state recovery, which means it must understand
   Engram's single-writer rule.
5. **Data-root strategy.** One volume per instance, or one volume with per-instance
   subdirectories? The latter is easier to back up, the former isolates blast radius.
