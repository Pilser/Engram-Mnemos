# WP-H06 — Binary, config, wiring

**Wave:** 3 · **Owns:** `crates/engram-harness-app/**`, `engram-harness/deploy/**` · **Depends on:** WP-H03, H04, H05

**Produces:** `engram-harness` binary, `HarnessConfig`, boot order, signal handling, `.env.example`

---

## Mission

Wiring only. Every decision already lives in a crate; this one assembles them and shuts them
down cleanly. Mirrors `mnemos-app`'s shape and should stay small.

## Non-negotiables

1. **Bind before touching anything.** Portal listener and provider socket both bind before the
   registry opens — a second harness fails at the bind, not after opening the DB.
2. **One registry connection.** Open once, share the handle.
3. **Graceful shutdown stops every container.** `SIGTERM` → stop all → confirm → close. A hard
   kill leaves containers running and a stale socket.
4. **`.env.example` is mandatory.** A new env var without an example entry is an incomplete
   change.

## Dependencies

`engram-harness-{domain,store,docker,proxy,portal}`, `tokio` (incl. `signal`), `dotenvy`,
`serde`, `thiserror`, `tracing` or `eprintln` (match Engram's choice).

## ADD — config

```rust
pub struct HarnessConfig {
    pub data_dir: PathBuf,          // ENGRAM_HARNESS_DATA_DIR, canonicalised
    pub state_db: PathBuf,          // ENGRAM_HARNESS_STATE_DB
    pub provider_socket: PathBuf,   // ENGRAM_HARNESS_PROVIDER_SOCKET
    pub http_addr: String,          // ENGRAM_HARNESS_HTTP_ADDR
    pub http_port: u16,             // ENGRAM_HARNESS_HTTP_PORT
    pub token: Option<String>,      // ENGRAM_HARNESS_TOKEN
    pub docker_host: Option<String>,
    pub image: String,
    pub container_prefix: String,
    pub runtime_uid: Option<u32>,
    pub runtime_gid: Option<u32>,
}

/// Load from env. **Canonicalises `data_dir` and refuses a path it cannot resolve.**
pub fn load() -> Result<HarnessConfig, ConfigError>;
```

A relative `ENGRAM_HARNESS_DATA_DIR` that cannot be canonicalised must **error**, not silently
resolve from whatever CWD the process started in. That is the "all my data vanished" bug.

## ADD — boot

```text
1. load config, canonicalise data_dir, log the resolved absolute path
2. bind portal listener            (if it fails, exit before anything else)
3. bind provider socket            (refuse a live one, heal a stale one)
4. open registry, migrate
5. read runtime uid from image (cached), or ENGRAM_HARNESS_RUNTIME_UID
6. reconcile: list_owned labels vs registry rows
7. spawn: portal serve, provider serve, liveness refresh loop, restart supervisor
8. await shutdown signal
```

Reconcile at step 6 is **not** a no-op. A container with a label and no row, or a row and no
container, is reported at boot — `edu-harness` shipped a no-op here and left the gap.

## ADD — shutdown

```rust
/// Stop every owned container, confirm exit, unlink sockets, close the registry.
pub async fn shutdown(state: Arc<PortalState>) -> Result<(), ShutdownError>;
```

Keep `SocketGuard`-style drops so a `SIGKILL` leaves a stale path that the next bind heals.

## ADD — `.env.example`

Every var from [`../../contracts/env-split.md`](../../contracts/env-split.md):

```sh
# ── Harness identity & storage ──
ENGRAM_HARNESS_DATA_DIR=./engram-harness
ENGRAM_HARNESS_STATE_DB=./engram-harness/harness.db
ENGRAM_HARNESS_PROVIDER_SOCKET=./engram-harness/provider.sock
# ── Portal ──
ENGRAM_HARNESS_HTTP_ADDR=127.0.0.1
ENGRAM_HARNESS_HTTP_PORT=8787
ENGRAM_HARNESS_TOKEN=
# ── Docker ──
ENGRAM_HARNESS_DOCKER_HOST=unix:///var/run/docker.sock
ENGRAM_HARNESS_IMAGE=engram:0.1.0
ENGRAM_HARNESS_CONTAINER_PREFIX=eng-
ENGRAM_HARNESS_RUNTIME_UID=
ENGRAM_HARNESS_RUNTIME_GID=
# ── Provider keys — harness only, never a container ──
OPENAI_API_KEY=
MNEMOS_DECISION_API_KEY=
LLM_PROVIDER=openai
LLM_MODEL=gpt-4o-mini
EMBEDDING_PROVIDER=openai
EMBEDDING_MODEL=text-embedding-3-small
EMBEDDING_DIM=1536
MNEMOS_DECISION_MODEL=
```

## DO NOT

- Do not open the registry before the portal binds. A second harness would corrupt it.
- Do not start with zero listeners.
- Do not hardcode `./engram-harness` when the env says otherwise.
- Do not leave a container running on `SIGTERM`.

## Tests

1. `// invariant: I-9` after `shutdown`, no owned container is running and no socket file remains.
2. A second boot on a live provider socket fails **before** the registry opens (assert no DB open).
3. A relative `data_dir` that cannot be canonicalise returns a config error naming the value.
4. `reconcile` reports an orphaned container and an orphaned row separately.
5. Every key in `env-split.md` appears in `.env.example` (parse both, diff).

## Acceptance

- [ ] clean shutdown, no orphans
- [ ] bind-before-open preserved
- [ ] `.env.example` complete
- [ ] resolved data dir logged at boot

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
