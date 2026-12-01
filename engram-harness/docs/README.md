# Engram Harness

**Status:** Wave 0 — contracts frozen, no code.

The harness spawns Engram containers on demand, gives external services one portal to drive
them over HTTP, and is the only process holding provider credentials. It is the executable
successor to [`../wrapper/`](../wrapper/README.md), which stays as the vision.

Renamed from "wrapper" because the job grew: a wrapper forwards, a harness **creates**.

```
 external service ──HTTP──► harness portal ──unix socket──► engram container
                              │                                  ▲
                              │ dockerd                          │ http+unix
                              ▼                                  │
                           engram containers              provider.sock
```

---

## What it is

| Job | In one sentence |
|---|---|
| **Spawner** | Creates Engram containers on demand, one per external id, each with its own data root, socket, and identity. |
| **Portal** | One HTTP endpoint where external services create, list, and drive a specific Engram by id. |
| **Egress proxy** | The only process holding provider keys. Containers dial it over a unix socket and hold no credentials. |
| **Supervisor** | Keeps containers running. Restarts them safely against a single-writer data root. |

## What it is not

- **Not a memory API.** Engram already has `/cli`, `/mcp`, and an HTTP mirror. The portal
  routes to *a specific instance*; it does not reimplement the surface.
- **Not a decision engine.** It forwards and refuses. It never ranks, retries, or caches
  decisions.
- **Not a data store for memories.** One turso database holds the *instance registry*, not
  engrams, vectors, or artifact bytes.
- **Not required.** A single Engram with a TCP port and a key still works with no harness.

---

## Read in this order

| # | Document | Freezes |
|---|---|---|
| 1 | [`contracts/external-id.md`](contracts/external-id.md) | The id external services send. **Integrator-facing.** |
| 2 | [`contracts/data-root.md`](contracts/data-root.md) | Mount layout, ownership, what survives a recreate. |
| 3 | [`contracts/env-split.md`](contracts/env-split.md) | Every env var: harness-owned vs per-instance. |
| 4 | [`contracts/portal-api.md`](contracts/portal-api.md) | Routes, auth, lifecycle, refusal semantics. |
| 5 | [`BUILD-ORDER.md`](BUILD-ORDER.md) | Waves, agent slots, PR boundaries, stop conditions. |
| 6 | [`impl/README.md`](impl/README.md) | WP map, owned files, agent assignment. |
| 7 | [`impl/STATUS.md`](impl/STATUS.md) | **Live ledger** — what is done, in flight, blocked. |

An implementation agent reads only (a) `impl/README.md`, (b) its own `WP-H*.md`, (c) the
contract that WP cites. It does not invent cross-crate APIs; a missing contract is a CR.

## Code location

This folder **is** the workspace root: `engram-harness/` at the repository root.

```
engram-harness/
├── Cargo.toml                 workspace, resolver 3
├── crates/
│   ├── engram-harness-domain/     ids, specs, state, naming, labels
│   ├── engram-harness-store/      turso registry
│   ├── engram-harness-docker/     bollard supervisor
│   ├── engram-harness-proxy/      egress, provider keys
│   ├── engram-harness-portal/     HTTP portal
│   └── engram-harness-app/        binary, config, wiring
├── deploy/                    compose/env, binary excluded from git
└── docs/                      this plan
```

A **separate workspace**, because the harness has no compile-time dependency on Engram and
must build when Engram does not. Tracked in this repo by explicit `.gitignore` whitelist
entries; `target/` and `deploy/bin/` are excluded, everything else including `deploy/` is
tracked.

## Rules inherited from Engram

1. **No file over 500 lines.** Split by concern in the same change that crosses it.
2. **`lib.rs` is `mod` + re-exports only** (<80 lines).
3. **CI is the only verifier.** No local `cargo` runs; one command per dispatch.
4. **Subagents do not build.** They report files and owning crates.
5. **One owner per file set.** Two agents editing one file is worse than the original bug.

## Decisions already settled

| Decision | Value | Why |
|---|---|---|
| Docker client | `bollard` 0.21 | Prior art in `edu-harness`; typed API. Trade-off recorded in `impl/` when written. |
| Registry store | `turso` 0.8 | Single-connection-per-file, WAL, `user_version` migrations. |
| Id contract | 32 lowercase hex, **no dashes** | Exactly fills Engram's `[a-z0-9-]{1,32}` with no transformation. |
| Runtime uid | Read from image; `ENGRAM_HARNESS_RUNTIME_UID` overrides | Correct by default, pinnable for air-gapped hosts. |
| Engram path fixes | **Follow-up, not prerequisite** | The harness injects paths explicitly and never trusts defaults. |
| Restart | Supervised, three-state | `Running → Stopping → confirm exit → Starting`. |
