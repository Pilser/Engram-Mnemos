# Engram Mnemos — Implementation Plan

**Status:** agreed plan · **Created:** 2026-11-29 · **Scope:** the `engram` workspace only.

This folder is the **executable plan**. It is written to be:

- **Ordered** — every work package declares what it depends on and what it blocks.
- **Self-contained** — a build agent reads its own WP doc plus the architecture doc that WP
  cites. It does not need the other 14.
- **Verifiable** — each WP has acceptance tests that map to a named invariant.
- **Parallelizable** — owned files and frozen contracts, so several subagents can work at
  once without collisions.

---

## How to use this plan

| You are | Start here | Then |
|---|---|---|
| Orchestrator / reviewer | this file | [`../BUILD-ORDER.md`](../BUILD-ORDER.md), `STATUS.md` |
| Build agent (foundation) | `WP-01` → `WP-02` → `WP-03` (Wave A, serial) | — |
| Build agent (your WP) | your `WP-*.md` | the architecture doc it cites |
| Bug reporter | `changes/BUG-<nnn>.md` | — |
| Contract change | `impl/changes/CR-<nnn>.md` | — |

**Rule:** an implementation agent reads only (a) this file, (b) its own `WP-*.md`, (c) the
architecture doc that WP cites. It does not invent cross-crate APIs. If a contract is
missing, it raises a change request.

**Build rule:** subagents never build. See the repo `AGENTS.md` — main runs `cargo check`,
and CI is the verdict.

---

## Document map

| Doc | Holds |
|---|---|
| [`../BUILD-ORDER.md`](../BUILD-ORDER.md) | tracks, PR boundaries, stop conditions |
| [`STATUS.md`](STATUS.md) | **live**: what is done, in flight, blocked |
| [`changes/README.md`](changes/README.md) | CR / BUG templates |
| [`../../multi-domain-and-decision-architecture.md`](../../multi-domain-and-decision-architecture.md) | domains, decision gateway, wire format |
| [`../../documents-artifacts-and-feed.md`](../../documents-artifacts-and-feed.md) | order, artifacts, documents, mutation, decision coverage |
| [`../../interfaces-and-airgapped-containers.md`](../../interfaces-and-airgapped-containers.md) | Unix socket, wrapper transport, identity |

## Work packages

| WP | Title | Wave | Owns | Slices |
|---|---|---|---|---|
| [WP-01](WP-01-core-types.md) | Core types | A | `mnemos-core` | T-1 |
| [WP-02](WP-02-config.md) | Configuration | A | `mnemos-core` | T-2 |
| [WP-03](WP-03-indexes.md) | Indexes & setup | A | `mnemos-cli`, `mnemos-app` | T-3 |
| [WP-04](WP-04-order-and-feed.md) | Order & feed | B | ingestion, retrieval, cli | O-1, O-2 |
| [WP-05](WP-05-graph-mutation.md) | Graph mutation | B | storage, cli, app | G-1, G-2 |
| [WP-06a](WP-06a-artifacts-store.md) | Artifacts: store & register | B | `mnemos-artifacts` (new) | A-1, A-2 |
| [WP-06b](WP-06b-artifacts-find.md) | Artifacts: find & download | B | `mnemos-artifacts`, mcp-http | A-3 |
| [WP-07](WP-07-decision-gateway.md) | Decision gateway | B | `mnemos-decision-gateway` (new) | D-1, D-2 |
| [WP-08](WP-08-provider-transport.md) | Provider transport | D | llm-openai, embedding-openai | D-3 |
| [WP-09](WP-09-documents.md) | Documents | C | ingestion, cli | O-3 |
| [WP-10](WP-10-domains.md) | Domains | C | core, ingestion, retrieval, consolidation, cli | D-4, D-5 |
| [WP-11a](WP-11a-decision-ingest.md) | Decision coverage: ingest | C | tagger, scorer, extractor, ingestion | D-6, D-7 |
| [WP-11b](WP-11b-decision-consolidation.md) | Decision coverage: consolid. & recall | C | contradiction, mitosis, consolidation, retrieval | D-8 |
| [WP-12](WP-12-surfaces.md) | Surfaces | D | app, mcp-* | S-1, S-2 |
| [WP-13](WP-13-unix-socket.md) | Unix socket | D | mcp-http, app | S-3 |
| [WP-14](WP-14-telemetry-status.md) | Telemetry & status | E | telemetry, app | S-4 |
| [WP-15](WP-15-testing-gates.md) | Testing & gates | E | tests, CI | S-5 |

## Naming and IDs

- **Work packages:** `WP-<nn>` — one parallel unit, one owner, one file set.
- **Slices:** `T-n` types · `O-n` order · `A-n` artifacts · `G-n` graph · `D-n` decisions ·
  `S-n` surfaces. A slice is the stable, machine-comparable unit; tests carry
  `// slice: O-1`.
- **Invariants:** `C1`–`C14` in WP-15. Tests reference them by number.
- **Change requests:** `CR-<nnn>`. **Bugs:** `BUG-<nnn>`.

Never renumber a shipped slice. Append new ones.

## Waves

```
Wave A (serial)      WP-01 → WP-02 → WP-03            contracts: node shapes + config frozen
Wave B (parallel)    WP-04  WP-05  WP-06a→06b  WP-07
Wave C (parallel)    WP-09  WP-10  WP-11a→11b
Wave D (parallel)    WP-08  WP-12  WP-13
Wave E (serial)      WP-14 → WP-15
```

- **A is serial.** Nothing starts before WP-01 lands: every later WP adds properties to
  nodes declared there.
- **B and C overlap** once A lands. B and C touch disjoint crates except `mnemos-cli`, which
  WP-04, WP-05, WP-09 and WP-10 each extend — those four must not be dispatched at the same
  time on the same branch.
- **WP-07 must land before WP-10 and WP-11.** Domain routing *is* a decision; building WP-10
  first means writing the router twice.
- **WP-08 is independent** of WP-12/13 — it changes outbound calls, they change inbound.

## Agent assignment

| Slot | Wave B | Wave C | Wave D |
|---|---|---|---|
| 1 | WP-04 order & feed | WP-11b decision: consolidation | WP-12 surfaces |
| 2 | WP-06a artifacts store | WP-10 domains | WP-13 unix socket |
| 3 | WP-07 decision gateway | WP-11a decision: ingest | WP-08 provider transport |
| 4 | WP-05 graph mutation | WP-09 documents (after 04) | — |

Wave A is one agent, serial. Wave E is one agent.

## Contracts

- Change requests: [`changes/CR-<nnn>.md`](changes/README.md) — template inside.
- Bugs against another WP: [`changes/BUG-<nnn>.md`](changes/README.md).
- Nothing else is shared between WPs.
