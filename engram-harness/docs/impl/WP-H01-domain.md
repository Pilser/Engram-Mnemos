# WP-H01 — Domain: ids, specs, state, naming

**Wave:** 1 · **Owns:** `crates/engram-harness-domain/**` · **Depends on:** Wave 0 contracts

**Produces:** `ExternalId`, `InstanceSpec`, `InstanceState`, the single naming function, label codec

---

## Mission

Every other crate in the workspace speaks these types. Nothing persists or spawns before they
exist, because the failure this plan guards against — two implementations of one contract
drifting — starts with a duplicated `format!`.

## Non-negotiables

1. **One naming function.** `container_name(&InstanceId) -> String` exists exactly once in the
   workspace. A second `format!` for a container name anywhere is a defect.
2. **Validate, never rewrite.** `validate_external_id` returns `Result` and has no normalising
   branch enabled today. See [`../../contracts/external-id.md`](../../contracts/external-id.md).
3. **State is an enum, not strings.** Derive it from the type; never compare against `"Running"`.
4. **No dependency on `bollard` or `turso`.** This crate is types and pure functions, so it can
   be unit-tested with no daemon and no disk.

## Dependencies

`serde`, `serde_json`, `thiserror`, `chrono`, `uuid` (v4 + serde). Nothing else. If you reach for
a fourth, justify it in a CR.

## ADD — types

```rust
/// A validated external id. Construct only through `validate_external_id`.
pub struct ExternalId(String);

/// The full description of one instance, as stored and as spawned.
pub struct InstanceSpec {
    pub id: ExternalId,
    pub image: String,
    pub data_dir: PathBuf,          // host side; container sees /data/helix
    pub control_socket: PathBuf,
    pub provider_socket: PathBuf,
    pub env: Vec<(String, String)>, // already rendered, ordered
}

pub enum InstanceState { Creating, Running, Stopping, Starting, Failed }

pub struct InstanceRow {
    pub id: ExternalId,
    pub state: InstanceState,
    pub docker_name: String,
    pub created_at: DateTime<Utc>,
    pub restarts: u32,
    pub last_error: Option<String>,
    pub exit_code: Option<i64>,
}
```

## ADD — the id function

```rust
/// `[a-z0-9-]{1,32}`, no leading/trailing dash. No normalising branch.
///
/// # Errors
/// `IdError::TooLong`, `::Charset`, `::DashEdge`, `::Empty` — each names the value.
pub fn validate_external_id(raw: &str) -> Result<ExternalId, IdError>;

/// The one naming function. `eng-<id>`.
pub fn container_name(id: &ExternalId) -> String;

/// The one folder function. `<data_dir>/<id>/`.
pub fn data_root(data_dir: &Path, id: &ExternalId) -> PathBuf;
```

## ADD — labels

Discovery never parses a name — it filters labels, so a decoy container is ignored.

```rust
pub const LABEL_ID: &str = "harness.engram.id";
pub const LABEL_STATE: &str = "harness.engram.state";

pub fn labels(id: &ExternalId) -> HashMap<String, String>;
pub fn id_from_labels(map: &HashMap<String, String>) -> Option<ExternalId>;
```

`id_from_labels` re-validates: a label carrying an invalid id is `None`, not a silent accept.

## ADD — env rendering

The registry stores intent; the container gets a rendered list. One function, so the split in
[`env-split.md`](../../contracts/env-split.md) cannot drift from the code.

```rust
/// Render the INJECTED env for one instance. Never includes a provider key.
pub fn instance_env(spec: &InstanceSpec, cfg: &GlobalEnv) -> Vec<String>;
```

Assert in a test that every key in `env-split.md`'s INJECTED table appears, and that no key
matching `*_API_KEY` has a non-empty value.

## DO NOT

- Do not put `PathBuf` for the *container* side here — the container always sees `/data/helix`,
  `/run/engram/<id>.sock`. Those constants live with the renderer.
- Do not add a `Default` impl for `ExternalId`. An empty id must be unrepresentable.
- Do not store `InstanceState` as `String` in serde — use `#[serde(rename_all = "snake_case")]`.

## Tests

**Pure — no daemon, no disk:**

1. `// invariant: I-1` a dashed UUID is rejected as **`TooLong { len: 36 }`** — dashes are
   legal in a slug, so length is the only violation; a 33-char id is also `TooLong`; `A` is
   `Charset`; `-a`, `a-`, `` are rejected.
   > `TooLong` is deliberately checked before `Charset`: the byte length is the fact an
   > integrator needs in the `422` body. This reconciles the earlier wording of this test,
   > which said `Charset` — the frozen contract permits dashes inside a slug.
2. `// invariant: I-1` a 32-char dashless hex UUID is accepted and passes through byte-identical.
3. `// invariant: I-2` `container_name`, `data_root`, and the env renderer all return the same id
   for the same input — assert equality across all three call sites.
4. `instance_env` contains every INJECTED key from the contract and no non-empty `*_API_KEY`.
5. `id_from_labels(labels(id)) == Some(id)`, and a label with a bad id is `None`.

## Acceptance

- [ ] the id is never rewritten
- [ ] one naming function, asserted by a test that would fail on a second one
- [ ] no `bollard`, no `turso`, no filesystem access
- [ ] every INJECTED env var from the contract is rendered

## Handoff note

_Appended by the implementing agent; the plan above is not rewritten._

**Landed:** `engram-harness/Cargo.toml` (workspace), `rust-toolchain.toml`, and
`crates/engram-harness-domain` — 6 modules + tests, 650 lines total, largest file 233.

`ExternalId` has a private field, a validating `Deserialize`, and no `Default`. `container_name`
is the single naming function. `instance_env` renders all 27 INJECTED keys, with five
`*_API_KEY` entries present and empty. Telemetry is off in three separate ways
(`MNEMOS_TELEMETRY=0`, `HELIX_TELEMETRY_LEVEL=off`, `DO_NOT_TRACK=1`).

**Tests:** 5, `cargo test -p engram-harness-domain` green in CI `46775013615`.

**Deviations from this doc:**
- Test 1 said a dashed UUID fails as `Charset`. It is `TooLong { len: 36 }` — dashes are legal
  in a slug, so length is the only violation. Length is also checked *before* charset, because
  the byte count is the fact an integrator needs in the 422 body. Doc and test reconciled.
- `resolver = "3"` in the first draft → `"2"`, matching the Engram workspace.
- `InstanceSpec::env` was `Vec<(String, String)>` while `instance_env` returned `Vec<String>`.
  Both are `Vec<String>` of `KEY=VALUE` now.
- `engram-harness-domain` is **not** in `[workspace.dependencies]` yet: cargo warns on an
  unused workspace dependency. Add it with its first consumer (WP-H02).

**Opened:** none.

## Handoff note (original template)
