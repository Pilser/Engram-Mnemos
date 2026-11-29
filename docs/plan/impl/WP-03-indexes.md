# WP-03 — Indexes & Setup

**Wave:** A · **Owns:** `crates/mnemos-cli` (setup), `crates/mnemos-app` · **Depends on:** WP-01

**Produces:** `ensure_indexes(dim)` + versioned stamp; ten indexes

---

## Current state

Only one index exists, built by `create_engram_vector_index_request`
(`crates/mnemos-cli/src/lib.rs:121-138`) and guarded by a stamp file
(`mnemos-app/src/main.rs:610-632,658-700`). Everything else — text indexes, equality
indexes — is absent.

Verified index API (`__vendors/helix-db/crates/ast/src/traversal.rs`):

```rust
create_vector_index_nodes(label, property, NonZeroUsize, VectorDistanceMetric, tenant: Option<impl Into<String>>)  // :1711
create_text_index_nodes(label, property, tenant: Option<impl Into<String>>)                                        // :1747
create_index_if_not_exists(IndexSpec)                                                                              // :1671
```

Equality indexes come via `IndexSpec::node_equality(label, property)` /
`node_unique_equality` (`crates/ast/src/index.rs:57-120`).

---

## ADD — `ensure_indexes`

Replace `setup_vector_index(dimension)` (`:645-674`) with a versioned, all-indexes call.
Keep the old method as a thin wrapper for the `/setup` route until 11 migrates it.

```rust
/// Every index the engine needs. Idempotent (`create_index_if_not_exists`).
///
/// Returns a report so `setup`/`status` can show what was created.
pub async fn ensure_indexes(&self, dim: std::num::NonZeroUsize) -> Result<IndexReport>;

pub struct IndexReport {
    pub version: u32,
    pub created: Vec<String>,   // e.g. ["Engram.embedding", "Artifact.description"]
    pub present: Vec<String>,
}
```

Required set for this plan:

| Index | Type | Needed by |
|---|---|---|
| `Engram.embedding` | vector (dim) | recall (exists) |
| `Engram.domain` | equality | 07 scoped recall |
| `Engram.document_id` | equality | 05 `--within`, `feed` |
| `Engram.seq_ord` | range/equality | 03 order |
| `Artifact.embedding` | vector (dim) | 04 `find` |
| `Artifact.description` | text | 04 `find` |
| `Artifact.sha256` | equality | 04 dedupe |
| `Artifact.domain` | equality | 04 scoped `find` |
| `Concept.name` | equality | 07 scoped concept lookup |
| `Concept.domain` | equality | 07 scoped concept lookup |

**`Concept` needs two indexes, not one.** Verified in
`__vendors/helix-db/crates/ast/src/index.rs:57-120`: `IndexSpec::NodeEquality` indexes
**one** property per spec (`{label, property, unique}`). There is no composite/multi-property
index. So `(domain, name)` uniqueness is enforced by the *write path* (lookup-then-create at
`mnemos-ingestion/src/lib.rs:266-299`), and the indexes just make both halves of that lookup
fast. Do not attempt a `(domain,name)` spec — it does not exist.

**`Concept.name` is the one that must not be skipped.** Without it, every scoped concept
lookup scans the label, and ingest cost grows with the concept count. It is also
pre-existing behaviour: today's unscoped lookup relies on the same scan.

## ADD — stamp versioning

`index_stamp_path` (`:610-632`) writes one file. Make it versioned so an upgrade re-runs
setup once:

```text
$data_root/.indexes-v2.ok        ← contains {"version":2,"dim":384,"at":"..."}
```

Rules:

- Stamp missing → run `ensure_indexes`.
- Stamp version < `INDEX_VERSION` → run `ensure_indexes` (idempotent), rewrite stamp.
- Stamp `dim` ≠ configured `EMBEDDING_DIM` → **refuse to start** with a clear message. A
  store built at 384 dims cannot be queried at 1536; failing loudly here prevents a class of
  silently-garbage results.
- Ephemeral/object backends (`index_stamp_path` returns `None`) → run every boot, as today.

## ADD — backfill (the only migration)

Per `01`, all new properties are optional, so **no data migration is required**. One
backfill is genuinely useful and is opt-in:

```sh
engram migrate backfill-domain --to shared [--dry-run]
```

Sets `domain = "shared"` on Engrams/Concepts/Identities that lack it, in batches, with a
`migrate.backfill` telemetry line at the end. It is **not** required for correctness:
readers treat a missing domain as `shared` (`07 §C`). Ship it for operators who want the
property present for range queries.

> Do not make the read path depend on the backfill having run. That couples correctness to
> an operation someone will forget.

## MODIFY — first boot

`ensure_vector_index` (`main.rs:658-700`) becomes `ensure_indexes` + the version check.
Keep the current ordering guarantee: **bind before opening storage**
(`main.rs:886-889` comment; a second daemon must fail at the port before touching the DB).

## MODIFY — `/setup` and `status`

- `/setup` → calls `ensure_indexes`, returns `IndexReport` as JSON.
- `/status` → includes `indexes: {version, dim, ok}` so a missing index is visible without
  reading logs.

## DO NOT

- **Do not** auto-backfill on open. Optional properties must mean the read path is
  independent of the backfill.
- **Do not** create indexes inside a write path. Setup is a boot-time operation.
- **Do not** mix embedding dimensions. Refuse on mismatch.
- **Do not** drop and recreate an index to "refresh" it — that is minutes of downtime and
  the index is already maintained incrementally.

## Tests

1. `ensure_indexes` twice → second call reports everything in `present`, nothing created.
2. Stamp missing → runs; stamp present with the current version → skips (assert via a
   counting wrapper).
3. Stamp with a different `dim` → startup refuses with a message naming both values.
4. `Concept` scoped lookup uses the indexes: on a 10k-concept fixture, a lookup by
   `(domain, name)` is measurably faster than a full scan. Assert on a query plan counter if
   one is available; otherwise a generous wall-clock bound, marked `#[ignore]` for CI if it
   is flaky.
5. `backfill-domain --dry-run` reports the count and writes nothing.
6. Ephemeral backend runs setup every boot with no stamp file created.

## Acceptance

- [ ] all ten indexes exist after setup
- [ ] upgrade path re-runs setup once, guarded by version
- [ ] dim mismatch fails loudly before serving
- [ ] no correctness dependency on the backfill

## Handoff note

_Built 2026-11-30, commit `4cd998d`, CI run `46319163858` (workspace check green)._

**Landed:**
- `INDEX_VERSION = 2` and `IndexReport { version, created, present }`.
- `create_index_request(IndexSpec, name)` — hand-built `QueryRequest`, same reason the old
  single-vector-index builder was: the `#[query]` macro cannot express `NonZeroUsize`.
- `index_specs(dim)` — the ten indexes in documented order.
- `Cli::ensure_indexes(dim)`; `setup_vector_index(usize)` kept as a thin wrapper so the
  `/setup` route and existing callers are unchanged.
- `mnemos-app`: `StampState { Fresh, Upgrade, Current, DimMismatch }` + pure
  `stamp_state(json, dim)`; versioned stamp `{version,dim,at}` at `.indexes-v2.ok`;
  `index_status()` for `/status` (reads the file, never the DB).

**Failure policy (deliberate):** a vector-index failure **aborts** with the index named —
recall cannot work without it. Any other index failure is recorded and the loop continues,
so one bad label cannot block startup.

**Dimension is checked before version** in `stamp_state`. A store built at 384 cannot be
queried at 1536; checking version first would "upgrade" the stamp and then produce garbage
instead of refusing.

**Deviations from this doc:**
- `Concept.name` and `Concept.domain` are two single-property equality indexes, not one
  composite. Verified `IndexSpec::NodeEquality` takes one property
  (`__vendors/helix-db/crates/ast/src/index.rs:57-120`); no composite form exists.
  Consequence stated in the WP: `(domain,name)` uniqueness stays a write-path concern.
- `find`/`artifact.*` indexes are created now even though WP-06 is what uses them. Creating
  an index on a label with no nodes is a no-op, and it means WP-06 never has to touch setup.

**Opened:** none.
