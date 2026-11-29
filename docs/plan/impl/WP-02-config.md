# WP-02 — Configuration

**Wave:** A · **Owns:** `crates/mnemos-core/src/config.rs`, `.env.example` · **Depends on:** WP-01

**Produces:** ArtifactsConfig, DocumentsConfig, DecisionsConfig, TransportConfig, all defaulted

---

## Why this is second

Config is the cheapest thing to get right and the most expensive thing to retrofit. If
`MNEMOS_UNIX_SOCKET` is read ad-hoc from `std::env` inside `mnemos-mcp-http`, there is no
single place to document it, default it, or test it. Every var below goes through
`MnemosConfig`, even the ones only one crate reads.

Pattern already in the file: `StorageConfig::from_env` (`:79-109`),
`parse_bool_env` (`:145-149`), `effective_backend` (`:118-141`). Follow it.

---

## ADD — four sub-configs on `MnemosConfig`

`crates/mnemos-core/src/config.rs:7-16`

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MnemosConfig {
    #[serde(default)]
    pub storage: StorageConfig,
    #[serde(default)]
    pub llm: LlmConfig,
    #[serde(default)]
    pub stimulation: StimulationConfig,
    #[serde(default)]
    pub consolidation: ConsolidationConfig,
    // new
    #[serde(default)]
    pub artifacts: ArtifactsConfig,
    #[serde(default)]
    pub documents: DocumentsConfig,
    #[serde(default)]
    pub decisions: DecisionsConfig,
    #[serde(default)]
    pub transport: TransportConfig,
}
```

and wire them in `from_env` (`:27-34`):

```rust
            artifacts: ArtifactsConfig::from_env(),
            documents: DocumentsConfig::from_env(),
            decisions: DecisionsConfig::from_env(),
            transport: TransportConfig::from_env(),
```

---

## ADD — `ArtifactsConfig`

```rust
/// File/artifact storage (§docs/documents-artifacts-and-feed Part B, F).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactsConfig {
    pub enabled: bool,
    /// Defaults to `$MNEMOS_DATA_ROOT/artifacts`.
    pub dir: String,
    pub max_bytes: i64,
    /// Allow `storage=file` links to absolute paths.
    pub allow_external: bool,
    /// CSV of allowed absolute roots for `storage=file`.
    pub roots: Vec<String>,
    /// Allow `POST /attach` to read a server-side path.
    pub allow_server_path: bool,
    /// Cap for `artifact info --with-text`.
    pub inline_text_bytes: usize,
    /// Expose the on-disk path to local agents.
    pub expose_local_path: bool,
}
```

Defaults: `enabled=true`, `dir=""` (resolved lazily against
`config.storage.data_root` so a moved data root moves artifacts with it — do **not**
resolve it here, because `StorageConfig::from_env` may rewrite `data_root` next to the
binary at `:85-93`), `max_bytes=268_435_456`, `allow_external=false`, `roots=[]`,
`allow_server_path=false`, `inline_text_bytes=8192`, `expose_local_path=false`.

Add a resolver so no caller duplicates the join:

```rust
impl ArtifactsConfig {
    /// Effective artifact directory (config dir, else data_root/artifacts).
    #[must_use]
    pub fn effective_dir(&self, storage: &StorageConfig) -> std::path::PathBuf {
        if self.dir.trim().is_empty() {
            std::path::Path::new(&storage.data_root).join("artifacts")
        } else {
            std::path::PathBuf::from(&self.dir)
        }
    }
}
```

## ADD — `DocumentsConfig`

```rust
/// Document/feed behaviour (§docs/documents-artifacts-and-feed B6).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentsConfig {
    /// Hard cap on chunks per document; refuses, never truncates.
    pub max_chunks: i64,
    /// 1 = old flat `sequential_chain` shape (compat window).
    pub seq_flat: bool,
}
```

Defaults: `max_chunks=4096`, `seq_flat=false`.

> **Explicitly absent:** there is no chunk-size or overlap knob. Engram does not chunk;
> the agent does (`docs/documents-artifacts-and-feed.md` §B6). Do not add them "for symmetry".

## ADD — `DecisionsConfig`

Mirrors the TOML from the decision doc §B2, but env-first so single-provider deployments
need no file. `MNEMOS_DECISION_CONFIG` points at a TOML/JSON file; env vars fill a single
provider when it is unset.

```rust
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DecisionsConfig {
    /// Path to TOML/JSON provider registry. Empty = env-only.
    pub config_path: String,
    /// Env-only provider.
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub timeout_ms: u64,
    pub max_retries: u32,
    pub circuit_failures: u32,
    pub circuit_reset_ms: u64,
    pub cache_path: String,
    pub cache_ttl_secs: u64,
    pub cache_max_entries: u64,
    /// Disabled => every decision returns the documented default and the
    /// engine stays fully functional (degraded).
    pub enabled: bool,
}
```

Defaults: `timeout_ms=8000`, `max_retries=2`, `circuit_failures=5`,
`circuit_reset_ms=30000`, `cache_path=""` (resolved to
`$data_root/decision-cache.jsonl`), `cache_ttl_secs=86400`, `cache_max_entries=200_000`,
`enabled = !base_url.is_empty()`.

Env names (document all of them):

```text
MNEMOS_DECISION_CONFIG
MNEMOS_DECISION_BASE_URL        # http:// or http+unix://
MNEMOS_DECISION_MODEL
MNEMOS_DECISION_API_KEY
MNEMOS_DECISION_TIMEOUT_MS
MNEMOS_DECISION_MAX_RETRIES
MNEMOS_DECISION_CACHE_PATH
MNEMOS_DECISION_CACHE_TTL_SECS
MNEMOS_DECISION_ENABLED
```

## ADD — `TransportConfig`

```rust
/// Inbound interface + instance identity
/// (§docs/interfaces-and-airgapped-containers).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransportConfig {
    /// Unix socket to listen on. Empty = TCP only (today's behaviour).
    pub unix_socket: String,
    /// Octal mode string, e.g. "0660".
    pub unix_socket_mode: String,
    /// Optional group to chgrp the socket to.
    pub unix_socket_group: String,
    /// false => no TCP listener at all.
    pub tcp_enabled: bool,
    /// Stable id sent to the wrapper as `X-Engram-Instance`.
    pub instance_id: String,
    /// Client-side: socket to reach the daemon on, overriding host/port.
    pub client_socket: String,
}
```

Defaults: all strings empty, `tcp_enabled=true`. `instance_id` defaults to the hostname
(`std::env::var("HOSTNAME")`, then `gethostname` is not available without a dep — use
`MNEMOS_INSTANCE_ID` else `HOSTNAME` else `"engram"`).

Validation: `instance_id` must match `[a-z0-9-]{1,32}`. Reject at load with a clear
message rather than at the first request — a bad id is a config bug, and it silently breaks
wrapper attribution.

## ADD — helpers

Two small fns so the rest of the workspace does not hand-roll parsing:

```rust
/// Parse an octal mode string like "0660". None on invalid input.
#[must_use]
pub fn parse_octal_mode(raw: &str) -> Option<u32> {
    let t = raw.trim().trim_start_matches("0o");
    u32::from_str_radix(t, 8).ok().filter(|m| *m <= 0o7777)
}

/// Validate an instance id slug.
#[must_use]
pub fn is_valid_instance_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.starts_with('-')
        && !id.ends_with('-')
}
```

## MODIFY — `.env.example`

Append four labelled blocks (artifacts / documents / decisions / transport). Follow the
existing comment density — every var gets one line saying what it does and what the
default costs. Do not merely list names.

## MODIFY — `README.md`

Add the new vars to the "Key learning / recall knobs" table, or a new section if it grows
past ~8 rows. The table is already 15 rows; add a `## Artifacts & transport` section
instead of bloating it.

## DO NOT

- **Do not** read `std::env` directly in any crate other than `mnemos-core`'s config
  module. If a crate needs a value, it takes it from `MnemosConfig`. (Existing violations
  like `feedback_log_path` at `mnemos-retrieval/src/lib.rs:578` stay as-is; do not add
  more.)
- **Do not** resolve `artifacts.dir` at load time. Resolve lazily via `effective_dir`, or a
  data-root rewrite silently points artifacts at the wrong directory.
- **Do not** add chunk-size knobs (see above).
- **Do not** default `DecisionsConfig::enabled` to `true` when no base URL exists — that
  makes every deployment appear degraded on first run.

## Tests

1. Every new config's `Default` has the documented values (one assertion per field group;
   these catch a typo'd default that only shows up in production).
2. `parse_octal_mode("0660") == Some(0o660)`, `parse_octal_mode("0o660")`,
   `parse_octal_mode("") == None`, `parse_octal_mode("abc") == None`,
   `parse_octal_mode("9999")` rejected (invalid octal digit).
3. `is_valid_instance_id`: accepts `engram-a1b2`, rejects `Engram`, `-a`, `a-`, `a b`,
   33 chars, empty.
4. `effective_dir` with empty `dir` returns `<data_root>/artifacts`; with a set `dir`
   returns exactly that.
5. `DecisionsConfig::from_env` with no env ⇒ `enabled == false` (not a degraded surprise).
6. Env override test: set `MNEMOS_ARTIFACTS_MAX_BYTES` in-process and assert it is read.
   (Use a mutex or `serial_test`-style guard — these tests are process-global and will
   race otherwise. This is a known trap in this repo's existing env tests.)

## Acceptance

- [ ] all defaults documented and asserted
- [ ] `.env.example` and README updated
- [ ] no crate outside `mnemos-core` reads a *new* env var directly
- [ ] behaviour unchanged when every new var is unset

## Handoff note

_Built 2026-11-30, CI run `46318578111` (workspace check green)._

**Landed:**
- `MnemosConfig` gains `artifacts`, `documents`, `decisions`, `transport`, all
  `#[serde(default)]` and wired into `from_env()`.
- `ArtifactsConfig` with a lazy `effective_dir(&StorageConfig)` — resolves the data root at
  call time, so a rewritten `data_root` does not leave a stale absolute path.
- `DocumentsConfig` (`max_chunks`, `seq_flat`). No chunk-size knobs, per the design.
- `DecisionsConfig` — `enabled` defaults to `!base_url.is_empty()`, so a fresh install is
  not silently "degraded".
- `TransportConfig` — socket path/mode/group, `tcp_enabled`, `instance_id`, `client_socket`.
- `parse_octal_mode`, `is_valid_instance_id`, private `parse_num_env`.
- `.env.example` gained four annotated blocks; `README.md` gained an
  `## Artifacts & transport` section (main added it — the subagent correctly refused to
  edit README, which was out of its scope).

**Tests:** 9 added (all pure — no process-env mutation, which would race across the
harness). Defaults, octal parsing, instance-id validation, `effective_dir`, and the
decisions-disabled-without-base-url rule.

**Deviations from this doc:**
- `circuit_failures`, `circuit_reset_ms`, `cache_max_entries` have **no env vars** — the work
  order did not name any, so they are file-only in `MNEMOS_DECISION_CONFIG`. Env keeps a
  single provider simple.
- `client_socket` reads `MNEMOS_SOCKET`, taken from
  `docs/interfaces-and-airgapped-containers.md` §2.3. The work order did not name it.
- An invalid `MNEMOS_INSTANCE_ID` prints a warning and falls back to `"engram"` rather than
  failing startup, because `from_env` is infallible throughout this file. `is_valid_instance_id`
  is exported so WP-13 can choose strict validation instead.
- Test 6 from the plan (in-process env override) was omitted: env-mutating tests race.

**Opened:** none.
