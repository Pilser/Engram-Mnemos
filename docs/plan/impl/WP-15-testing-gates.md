# WP-15 — Testing & Gates

**Wave:** E · **Owns:** `tests/`, `.github/workflows/ci.yml` · **Depends on:** all

**Produces:** Invariant suite C1–C14; per-crate CI dispatch

---

## The problem this solves

Until now the release build was the only CI gate. A binary could ship while `cargo check`
was red — the compiler ran, so "it built". That was survivable when the code was small. It
is not survivable once there are nine indexes, four node types, two transports, and a
decision gateway: a typo'd edge label or a swapped property name compiles fine and fails at
runtime on a customer's graph.

This work order turns the invariants into tests, and makes `cargo check` the push gate.

---

## A. CI gates — current state and what to change

**Landed already** (see `.github/workflows/ci.yml`, `AGENTS.md`):

| Gate | Trigger | Command |
|---|---|---|
| check | every push / PR | `cargo check --workspace --all-targets` |
| test (one crate) | `workflow_dispatch` + `test_crate` | `cargo test -p <crate> --lib` |
| test (workspace) | `workflow_dispatch` + `test_all` | `cargo test --workspace --lib` |
| clippy | `workflow_dispatch` + `run_clippy` | `cargo clippy --workspace --all-targets -- -D warnings` |
| release | `workflow_dispatch` + `build_release` | `cargo build -p mnemos-app --release` |

The release build is **no longer a push gate** — it was the only gate before, which meant a
broken `cargo check` could still ship a binary. `check` on every push is the primary gate
now.

**Per-crate testing is the intended workflow**, not a stopgap. A 20-minute workspace suite
gets ignored; a 40-second crate suite gets run. Dispatch the crate you touched:

```sh
gh workflow run ci.yml -f test_crate=mnemos-ingestion
```

### Remaining steps, in order

```yaml
# 1. next: formatting is cheap and uncontroversial
- cargo fmt --all -- --check

# 2. then: make clippy unconditional (remove the run_clippy input)
- cargo clippy --workspace --all-targets -- -D warnings

# 3. only after §B lands: integration targets in CI
- cargo test --workspace          # not just --lib
```

Do not jump to `cargo test --workspace` on every push. Per-crate dispatch plus `check` is
strictly better than a suite nobody waits for.

`--lib` avoids integration tests that need a live DB until those are made hermetic (see §B).

Recommended `cargo test` marker discipline:

- `#[ignore]` anything that needs a real provider or a real network.
- Everything else must run in CI with no secrets.

## B. Hermetic test DB

Today's DB tests are effectively skipped (`tests/ingestion_tests.rs:20-26` is a config-only
assertion). Build a helper that gives a real store per test:

```rust
/// One in-memory Helix store with indexes already created.
pub async fn test_store() -> Storage;          // EmbeddedMemory + ensure_indexes

/// Same, on a tempdir, for artifact/CAS tests that need a filesystem.
pub async fn test_store_with_dirs() -> (Storage, tempfile::TempDir);
```

Rules:

- Every test gets its own database name; no shared state, no `--test-threads=1`.
- `ensure_indexes` runs in the helper so a test cannot accidentally pass without an index
  and fail in production.
- No test touches `./data/helix`. A test that writes there corrupts a developer's store —
  this has probably already happened once.

## C. The invariant suite

These are the tests that justify the whole plan. Each maps to a claim the architecture docs
make.

### C1. Zero cross-domain leakage (07)

```rust
// seed two domains, query each, assert every returned row's domain ∈ allowed
for q in queries {
    let hits = recall(q, 20, &scope([domain_a])).await?;
    assert!(hits.iter().all(|h| h.domain.as_deref() == Some(domain_a)
                               || h.domain.as_deref() == Some("shared")));
}
```

**This is the headline number.** It must be a hard gate, not a warning.

### C2. `Python` twice (07)

Same concept name in two domains → two `Concept` nodes, and neither's `source_count`
includes the other's engrams.

### C3. Reward isolation (07)

Recall in A, reward −1, recall in B → B's ranking is **byte-identical** to before the
negative reward. Compare serialized results, not just top-1.

### C4. No bytes in the graph (04)

Register a file whose content starts with a known 32-byte sentinel. Then dump every node
property and assert the sentinel does not appear. This is crude and very effective.

### C5. Bytes-before-node (04)

Simulate the crash window: store to CAS, do not write the node. `gc` removes the orphan;
`check` reports nothing dangling. Then the reverse: create a node pointing at a missing
file → `check` reports it, download is `410`, recall still returns metadata.

### C6. Order agreement (03, 05)

For a 3-chain fixture with one fan-out level: `recall` annotation, `sequence_info`, and
`feed` all report the same `seq_pos` for the same engram; fan-out siblings are all present.

### C7. No per-row round trip (03)

Wrap `Storage` in a counting decorator; assert a 40-chunk recall performs **0** extra reads
per surfaced row for annotation.

### C8. Dedupe is non-destructive (09)

Ingest the same text twice → one Engram, one `Reinforces` edge, and the original
`episode_raw` is unchanged.

### C9. One decision call per ingest (09)

Counting mock gateway: ingest with 3 candidate concepts → exactly 1 call, carrying ≥ 6
questions.

### C10. Degraded never fails (08, 09)

Every provider unreachable:
- ingest succeeds with documented defaults
- recall returns CRR-only with `degraded: true`
- `status.decayed`… `status.decisions.degraded == true`

### C11. Transport parity (12, 13)

The same request set over TCP and Unix returns equivalent results; the same provider
payload over both produces identical request bytes.

### C12. No dangling edges (06)

Create a web of nodes and edges, delete a node, assert every former neighbour's `links`
output contains no reference to the deleted id.

### C13. IDs are never reused (06)

Create, delete, create → new id > deleted id, and a lookup of the deleted id returns
nothing (not a different node).

### C14. Index completeness (10)

`ensure_indexes` creates all nine; a `find`/`recall` that needs each one succeeds on a fresh
store with no manual setup.

## D. Static gates (cheap, catch the silent bugs)

A tiny script (or a `#[test]` that shells out) asserting:

```text
1. grep -r "Return ONLY a float" crates/        → empty   (09: no untyped prompts)
2. grep -r "Reply with only the number" crates/ → empty
3. grep -rn "get_concept_by_name" crates/       → empty   (07: no name-only lookup)
4. grep -rn "api.typesafe.ai\|api.openai.com" crates/ → empty  (08: no hardcoded endpoints)
5. grep -rn "episode_raw" crates/ | grep set_property → empty  (compression honesty)
```

Each of these encodes a design decision that is invisible in code review.

## E. Eval harness (`crates/mnemos-eval`, later)

Not required to start, but the plan should not pretend it is optional forever. Minimum:

- per-domain golden set: `(query, expected_ids | "none")`
- metrics: precision@k, recall@k, abstention correctness, leakage, p50/p95 latency, cost
- run against a fixture DB, offline, in CI

Mark it `#[ignore]` until the fixture is stable.

## F. Benchmarks (guards against silent regressions)

`criterion`, three only:

1. `ingest` with decisions mocked — guards the batching change.
2. `recall` on a 10k-engram store — guards the domain filter from becoming an O(n) scan.
3. `find` on a 1k-artifact store — guards the fusion from becoming quadratic.

Do not benchmark everything. Three numbers, tracked over time, is worth more than twenty
that nobody reads.

## DO NOT

- **Do not** enable `clippy -D warnings` and the full test suite in the same PR as new
  features. One red build that nobody trusts is worse than a slow gate.
- **Do not** write tests that assert exact probabilities or exact resonance floats. They
  break on any model or threshold change and teach people to ignore failures.
- **Do not** let a test read `./data/helix`.
- **Do not** make CI depend on a provider key.
- **Do not** add a test that only asserts a function was called unless the call *count* is
  the invariant (batching, dedupe). Prefer asserting observable behaviour.

## Acceptance

- [ ] `check` + `fmt` green on every push
- [ ] `clippy -D warnings` green before feature work continues
- [ ] all C1-C14 pass offline
- [ ] the five static greps are enforced
- [ ] no test touches a real store path or a provider

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
