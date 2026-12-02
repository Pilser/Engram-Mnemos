# WP-H02 — Registry store (turso)

**Wave:** 1 · **Owns:** `crates/engram-harness-store/**` · **Depends on:** WP-H01

**Produces:** `HarnessStore`; one connection; `user_version` migrations; one row per instance

---

## Mission

The registry is the contract with external services: it holds `external_id → container + data
root`. It is **not** a memory store — no engrams, no vectors, no artifact bytes live here.

## Non-negotiables

1. **One connection per file.** turso forbids a second connection to the same file. Hold one
   `Arc<tokio::sync::Mutex<turso::Connection>>` and clone the handle.
2. **`external_id` is `UNIQUE`.** A duplicate insert is an error, never an upsert over live data.
3. **Migrations are forward-only** and idempotent across restarts. Never renumber a version.
4. **No `busy_timeout` assumption.** `edu-harness` omits it; if the harness ever has two writers,
   that gap becomes `SQLITE_BUSY`. Single-writer here, so document it rather than set it.

## Dependencies

`engram-harness-domain`, `turso = "0.8"`, `tokio`, `serde_json`, `thiserror`, `chrono`.

Follow `edu-harness`'s verified shape: `turso::Builder::new_local(path).build().await?` then
`database.connect()?`, wrapped in an async mutex.

## ADD — open

```rust
pub struct HarnessStore { conn: Arc<tokio::sync::Mutex<turso::Connection>> }

impl HarnessStore {
    /// Open or create the registry, apply pragmas, run migrations.
    pub async fn open(path: &Path) -> Result<Self, StoreError>;
}
```

Pragma protocol — order matters, and **drain with `query`, not `execute`**:

```rust
// Some pragmas return a row; `execute` rejects them as "unexpected row during execution".
let mut rows = conn.query(sql, ()).await?;
while rows.next().await?.is_some() {}
```

Set `journal_mode=WAL`, `synchronous=FULL`, `page_size=8192` **before the first table**.

## ADD — schema

```sql
CREATE TABLE IF NOT EXISTS instances (
    external_id   TEXT PRIMARY KEY,     -- validated [a-z0-9-]{1,32}
    state         TEXT NOT NULL,        -- creating|running|stopping|starting|failed
    docker_name   TEXT NOT NULL UNIQUE,
    data_dir      TEXT NOT NULL,        -- absolute host path
    control_socket TEXT NOT NULL,
    provider_socket TEXT NOT NULL,
    image         TEXT NOT NULL,
    token         TEXT NOT NULL,        -- MNEMOS_MCP_TOKEN, generated once
    created_at    TEXT NOT NULL,        -- RFC3339
    updated_at    TEXT NOT NULL,
    restarts      INTEGER NOT NULL DEFAULT 0,
    exit_code     INTEGER,              -- NULL until it exits
    last_error    TEXT
);
```

> `PRIMARY KEY` on `external_id` **is** the uniqueness guarantee for
> [`../contracts/external-id.md`](../contracts/external-id.md). There is no second index needed.

## ADD — migrations

Versioned via `PRAGMA user_version`, forward-only, skip-if-applied:

```rust
struct Step { version: u32, ddl: &'static str }

// Runs on every open; `if step.version <= current { continue; }`
```

Plus `CREATE TABLE IF NOT EXISTS` batches that run unconditionally **without** bumping the
version, so an old registry gains a new table on next open. `edu-harness` does exactly this and
documents why (`eduh-store-turso/src/migrate.rs:69-71`).

## ADD — repo

```rust
impl HarnessStore {
    pub async fn insert_creating(&self, spec: &InstanceSpec, token: &str) -> Result<(), StoreError>;
    pub async fn commit_running(&self, id: &ExternalId) -> Result<(), StoreError>;
    pub async fn mark_state(&self, id: &ExternalId, state: InstanceState,
                            error: Option<&str>, exit: Option<i64>) -> Result<(), StoreError>;
    pub async fn get(&self, id: &ExternalId) -> Result<Option<InstanceRow>, StoreError>;
    pub async fn list(&self) -> Result<Vec<InstanceRow>, StoreError>;
    pub async fn delete(&self, id: &ExternalId) -> Result<bool, StoreError>;
    pub async fn bump_restarts(&self, id: &ExternalId) -> Result<u32, StoreError>;
}
```

State transitions are **single-statement conditional updates**, never read-then-write:

```rust
let changed = guard.execute(
    "UPDATE instances SET state = ?2, updated_at = ?3 WHERE external_id = ?1 AND state = ?4", ...).await?;
if changed != 1 { return Err(StoreError::InvalidTransition); }
```

## DO NOT

- Do not add a connection pool. turso forbids a second connection; a pool is a bug factory here.
- Do not `unwrap()` on a lock — map `try_lock` failure to a typed error.
- Do not store the bearer token in a log line. It is a credential.
- Do not put engine ids, memory counts, or artifact bytes in this schema.

## Tests

**Filesystem (tempdir):**

1. `// invariant: I-3` insert twice with the same id → second returns `StoreError::Exists` and the
   row still describes the **first** container.
2. Open → migrate → reopen → `user_version` is stable and no step re-runs.
3. An old fixture without a later table gains it on open **without** a version bump.
4. `PRAGMA journal_mode` is `wal` after open.
5. Insert must be visible to a second handle acquired from the same connection (not a second
   connection — assert that opening a second connection is not attempted anywhere).
6. `mark_state` from `Creating` to `Running` succeeds; from `Running` to `Running` is
   `InvalidTransition`.

## Acceptance

- [ ] one connection, enforced by construction
- [ ] duplicate id never mutates the existing row
- [ ] migrations idempotent across two opens
- [ ] pragmas applied before the first table, drained via `query`

## Handoff note

_Appended by the implementing agent; the plan above is not rewritten._

**Landed:** `crates/engram-harness-store` — 8 modules + tests, 917 lines, largest 238
(`repo.rs` 220, `tests.rs` 238). `Cargo.toml` +21.

Schema with `external_id TEXT PRIMARY KEY` as the I-3 guarantee. One
`Arc<tokio::sync::Mutex<turso::Connection>>`, never a second connection. Pragmas drained via
`query` before the first table. Forward-only `user_version` steps plus an unconditional
`CREATE TABLE IF NOT EXISTS` heal batch that does not bump the version. All seven repo ops;
every state change is one conditional `UPDATE` with a `changed != 1` check.

**Tests:** 10, `cargo test -p engram-harness-store` green in CI `46777138322` (2.42s, real
turso files). Includes `Send + Sync`, forward-only-step, and a full round-trip.

**Deviations from this doc:**
- `mark_state` takes no "from" parameter (the doc's signature has none), so source states come
  from a static per-target transition table. `Running → Running` matches no row, which is the
  behaviour the doc's test 6 asks for.
- Duplicate detection uses `ON CONFLICT(external_id) DO NOTHING` + a changed-row count instead
  of matching a `turso::Error` variant — the variant names were not confirmed.
- Std-only `TempDir` helper, so `Cargo.lock` gains no dependency.
- `StoreError::Lock` and the `try_lock` helper exist but no async path calls them; the design
  uses the infallible `lock().await`.
- `engram-harness-domain` moved into `[workspace.dependencies]` now that it has a consumer.

**Opened:** blocker on the dependency, resolved — see the toolchain note below.

### Toolchain pin (no CR needed, but read this)

`turso_core` 0.8.4 **does not compile on the current stable toolchain**. It cfg-splits `DynVec`
on `#[cfg(nightly)]`; on the non-nightly path `DynVec<T> = std::vec::Vec<T>`, so
`DynVec::new_in(alloc)` resolves to std's unstable inherent `Vec::new_in` rather than turso's
`TursoVecInExt` method:

```
error[E0308]: mismatched types
  --> turso_core-0.8.4/index_method/fts/directory.rs:345
      buffer: DynVec::new_in(self.allocator.clone()),
              ^^^^^^^^^^^^^^^^^^ expected `Global`, found `DynAllocator`
```

The workspace and `harness-ci.yml` are pinned to **1.99.1**, the version the reference
workspace builds this crate green on. Do not float back to `stable` without re-verifying.

## Handoff note (original template)
