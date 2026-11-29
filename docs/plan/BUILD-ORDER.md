# Build Order — tracks and PR boundaries

The dependency table is in [`impl/README.md`](impl/README.md). The live state is
[`impl/STATUS.md`](impl/STATUS.md). This file is the **shape of the work**: what can run at
the same time, and where to split PRs.

---

## Track A — foundations (serial, blocks everything)

```text
WP-01 core types ──► WP-02 config ──► WP-03 indexes
```

One agent, in order. `WP-01` declares every node shape; nothing else may write data before
it lands. `WP-03` cannot reasonably wait, because every artifact and domain query needs an
index to exist.

**Checkpoint:** `cargo check` green, legacy fixture parses, `ingest`/`recall` output
byte-identical to before.

---

## Track B — adapters (parallel, 4 slots)

```text
slot 1  WP-04 order & feed
slot 2  WP-06 artifacts
slot 3  WP-07 decision gateway
slot 4  WP-05 graph mutation        ← can start before Track B if someone is idle
```

`WP-04` and `WP-05` both touch `mnemos-cli`. `WP-06` and `WP-07` both create a crate. They
do not otherwise overlap.

---

## Track C — capability (parallel, 3 slots)

```text
slot 1  WP-11 decision coverage     (largest behavioural change)
slot 2  WP-10 domains
slot 3  WP-09 documents
```

**`WP-07` must be done before `WP-10` and `WP-11`.** Domain routing is a decision; the
reverse order means writing the router twice.

`WP-09` and `WP-10` both extend `mnemos-cli`. Do not dispatch them on the same branch.

---

## Track D — interfaces (parallel, 3 slots)

```text
slot 1  WP-12 surfaces
slot 2  WP-13 unix socket
slot 3  WP-08 provider transport    ← independent of the other two
```

`WP-13` (inbound socket) and `WP-08` (outbound transport) are unrelated and can ship in
either order.

---

## Track E — hardening (serial)

```text
WP-14 telemetry & status ──► WP-15 testing & gates
```

---

## Suggested PR boundaries

Each row is one reviewable PR. Larger than this and review quality collapses.

| PR | Contents | Rough size |
|---|---|---|
| 1 | WP-01 types + edge constants | ~350 |
| 2 | WP-02 config + `.env.example` | ~300 |
| 3 | WP-03 ensure_indexes + stamp | ~200 |
| 4 | WP-04 order at write + read | ~400 |
| 5 | WP-05 mutation helpers + CLI verbs | ~350 |
| 6 | WP-06 artifacts crate | ~800 |
| 7 | WP-07 gateway crate + mock | ~700 |
| 8 | WP-09 documents | ~300 |
| 9 | WP-10 domains | ~500 |
| 10 | WP-11 decision coverage | ~700 |
| 11 | WP-12 surfaces | ~400 |
| 12 | WP-13 unix socket | ~300 |
| 13 | WP-08 provider transport | ~350 |
| 14 | WP-14 telemetry + status | ~250 |
| 15 | WP-15 tests + CI gates | ~600 |

**Do not merge WP-11 with anything else.** It changes ranking behaviour; a regression hidden
inside a 1200-line PR is the most likely way this plan goes wrong.

---

## What to verify after each PR

```sh
cargo check --workspace --all-targets
gh workflow run ci.yml -f test_crate=<crate>
```

| After | Prove |
|---|---|
| WP-03 | all nine indexes exist; dim mismatch refuses to start |
| WP-04 | fan-out siblings appear; no per-row read for annotation |
| WP-06 | no file bytes in any node; dedupe costs no provider call |
| WP-09 | crash-resume produces no duplicate chunk |
| WP-10 | zero cross-domain leakage |
| WP-11 | one gateway call per ingest; degraded = CRR-only, not a failure |
| WP-13 | endpoint parity TCP ↔ socket |
| WP-08 | identical provider payload both transports |
| WP-15 | all C1–C14 green offline |

---

## Stop conditions

Flag these rather than pushing through:

1. **WP-11 regresses ranking on a fixture.** The decision rerank is meant to beat CRR-only.
   If it does not, the question wording is wrong — fix it, do not tune thresholds into a
   fake win.
2. **Ingest latency more than doubles.** One batched call should not. If it does, batching
   silently became per-question calls.
3. **WP-06's `find` needs a provider.** A decision leaked onto the hot path. Remove it.
4. **Any `unwrap()` on a request path.** Promote to a real error before merge.
5. **`cargo check` is red but "it's just the old error".** There is no such thing. Fix it or
   revert.
