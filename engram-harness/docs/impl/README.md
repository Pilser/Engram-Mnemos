# Engram Harness — Implementation Plan

**Status:** planned · **Scope:** the `engram-harness/` workspace only.

This folder is the **executable plan**. It is written to be:

- **Ordered** — every WP declares what it depends on and what it blocks.
- **Self-contained** — an agent reads its own WP plus the contract it cites.
- **Verifiable** — each WP has acceptance tests that map to a named invariant.
- **Parallelizable** — owned files and frozen contracts, so several subagents work at once
  without collisions.

---

## How to use this plan

| You are | Start here | Then |
|---|---|---|
| Orchestrator / reviewer | this file | [`../BUILD-ORDER.md`](../BUILD-ORDER.md), [`STATUS.md`](STATUS.md) |
| Build agent (foundation) | `WP-H01` → `WP-H02` → `WP-H03` | — |
| Build agent (your WP) | your `WP-H*.md` | the contract it cites |
| Bug reporter | `changes/BUG-<nnn>.md` | — |
| Contract change | `changes/CR-<nnn>.md` | — |

**Rule:** an implementation agent reads only (a) this file, (b) its own `WP-H*.md`, (c) the
contract that WP cites. It does not invent cross-crate APIs. If a contract is missing, it raises
a change request.

**Build rule:** subagents never build. Main runs `cargo check`, CI is the verdict.

---

## Document map

| Doc | Holds |
|---|---|
| [`../README.md`](../README.md) | what the harness is, and is not |
| [`../BUILD-ORDER.md`](../BUILD-ORDER.md) | waves, slots, PR boundaries, stop conditions |
| [`../contracts/external-id.md`](../contracts/external-id.md) | the id contract — **integrator-facing** |
| [`../contracts/data-root.md`](../contracts/data-root.md) | mount layout, ownership, persistence |
| [`../contracts/env-split.md`](../contracts/env-split.md) | every env var, harness vs instance |
| [`../contracts/portal-api.md`](../contracts/portal-api.md) | routes, lifecycle, refusals |
| [`STATUS.md`](STATUS.md) | **live**: what is done, in flight, blocked |
| [`changes/README.md`](changes/README.md) | CR / BUG templates |

## Work packages

| WP | Title | Wave | Owns | Invariants |
|---|---|---|---|---|
| [WP-H01](WP-H01-domain.md) | Domain: ids, specs, state, naming | 1 | `engram-harness-domain` | I-1, I-2 |
| [WP-H02](WP-H02-store.md) | Registry store (turso) | 1 | `engram-harness-store` | I-3 |
| [WP-H03](WP-H03-docker.md) | Docker supervisor (bollard) | 1→2 | `engram-harness-docker` | I-4, I-5 |
| [WP-H04](WP-H04-proxy.md) | Egress proxy | 2 | `engram-harness-proxy` | I-6 |
| [WP-H05](WP-H05-portal.md) | HTTP portal | 2 | `engram-harness-portal` | I-7, I-8 |
| [WP-H06](WP-H06-app.md) | Binary, config, wiring | 3 | `engram-harness-app` | I-9 |
| [WP-H07](WP-H07-verify.md) | Verification harness | 3 | `engram-harness-testkit` | all |

## Invariants

Tests carry `// invariant: I-n`. A test that does not name an invariant is not acceptance.

| ID | Statement | WP |
|---|---|---|
| **I-1** | An invalid external id is rejected with a named refusal, never rewritten | H01 |
| **I-2** | One id → one container name, derived once, identical in create/restart/CLI | H01 |
| **I-3** | One row per external id; a duplicate never touches a live data root | H02 |
| **I-4** | No two containers ever run on one data root | H03 |
| **I-5** | A container is `Running` only after the readiness gate answered | H03 |
| **I-6** | No provider key is readable inside any container | H04 |
| **I-7** | `/instances` never reports `up:true` for an unreachable socket | H05 |
| **I-8** | Status-shaped routes are rebuilt; opaque routes are forwarded verbatim | H05 |
| **I-9** | Graceful shutdown leaves no container running and no stale socket | H06 |
| **I-10** | Every check in the verification harness can fail | H07 |

## Waves

```
Wave 0 (done)         contracts/*.md frozen
Wave 1 (serial)       WP-H01 → WP-H02 → WP-H03
Wave 2 (parallel)     WP-H04   WP-H05 (after H03)
Wave 3 (serial)       WP-H06 → WP-H07
```

- **Wave 1 is serial.** `H01` declares every type; `H02` and `H03` add fields to them.
- **`H04` is independent** of `H02`/`H03` — it is the outbound path and consumes only the
  transport seam that already exists in Engram.
- **`H05` must read `H03`'s state enum first.** A portal that invents a lifecycle the
  supervisor does not have is a second state machine, which is the failure this plan exists to
  prevent.
- **`H07` last, always.** It is the only WP that proves behaviour rather than shape.

## Naming and IDs

- **Work packages:** `WP-H<nn>` — one parallel unit, one owner, one file set.
- **Invariants:** `I-1`–`I-10`. Tests reference them by number.
- **Change requests:** `CR-<nnn>`. **Bugs:** `BUG-<nnn>`.

Never renumber a shipped invariant. Append new ones.

## Contracts

- Change requests: [`changes/README.md`](changes/README.md) — template inside.
- Bugs against another WP: same file.
- Nothing else is shared between WPs.
