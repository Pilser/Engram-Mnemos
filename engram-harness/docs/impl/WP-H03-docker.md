# WP-H03 — Docker supervisor (bollard)

**Wave:** 1→2 · **Owns:** `crates/engram-harness-docker/**` · **Depends on:** WP-H01, WP-H02

**Produces:** create/start/stop/remove, typed inspect, readiness gate, three-state restart

---

## Mission

The only crate that talks to Docker. It owns the single-writer invariant: **no two containers
ever run on one data root**, and a container is `Running` only after Engram actually answered.

## Non-negotiables

1. **Stop, confirm exit, then start.** Never restart into a live data root. HelixDB invalidates
   the older handle and a mid-write invalidation loses data.
2. **Readiness is an operation, not a field.** `POST /cli {"command":"stats"}` over the socket.
   `indexes` is **not** in the socket `/status`.
3. **Surface the exit code.** A container that dies on boot must report *why*, not `Failed` after
   a timeout with no reason.
4. **Pre-create the data root and verify writability** before `create_container`. Fail at create,
   not at first attach.
5. **No provider key on a command line.** Env only. argv appears in `ps`.

## Dependencies

`engram-harness-domain`, `engram-harness-store`, `bollard = "0.21"`, `tokio`, `serde_json`,
`thiserror`, `hyper`, `http-body-util` (socket client).

## bollard 0.21 facts — verified against the local SDK, not docs

- The create body is **`ContainerCreateBody`**, not `Config`.
- Options builders live in `bollard::query_parameters`
  (`CreateContainerOptionsBuilder`, `StopContainerOptionsBuilder`, …).
- Body and `HostConfig` are **struct literals with `..Default::default()`**, not builders.
- `env` is `Vec<String>` of `"KEY=VALUE"`.
- Default API version is 1.53, timeout 120s. Do not negotiate; do not pin.

## ADD — client

```rust
pub struct Docker { client: bollard::Docker, cfg: DockerConfig }

impl Docker {
    /// Build a client. Performs no daemon I/O; the first call discovers a missing daemon.
    pub fn connect(cfg: &DockerConfig) -> Result<Self, DockerError>;

    /// `config.user` from `inspect_image`, cached. `ENGRAM_HARNESS_RUNTIME_UID` wins.
    pub async fn runtime_uid(&self, image: &str) -> Result<(u32, u32), DockerError>;
}
```

## ADD — lifecycle

```rust
pub async fn create(&self, spec: &InstanceSpec, env: &[String]) -> Result<Created, DockerError>;
pub async fn start(&self, name: &str) -> Result<(), DockerError>;
pub async fn stop(&self, name: &str) -> Result<(), DockerError>;
pub async fn remove(&self, name: &str) -> Result<(), DockerError>;
pub async fn inspect(&self, name: &str) -> Result<Inspected, DockerError>;
pub async fn list_owned(&self) -> Result<Vec<Inspected>, DockerError>;  // label filter only
```

`Inspected` is a **small typed struct**, never the raw bollard document:

```rust
pub struct Inspected {
    pub name: String,
    pub running: bool,
    pub exit_code: Option<i64>,
    pub status: String,      // "running" | "exited" | "created" | "dead"
    pub started_at: Option<String>,
}
```

Docker's inspect JSON is large and version-dependent. Reaching into it opportunistically means a
Docker upgrade silently changes behaviour. One `From<&serde_json::Value>` with explicit
defaulting, tested against a fixture.

## ADD — the data root

```rust
/// Create, chown, and verify. Returns the resolved path or a named refusal.
///
/// # Errors
/// `DockerError::DataRootUnwritable { path, uid }` — the harness owns this dir, not the container.
pub fn prepare_data_root(dir: &Path, uid: u32, gid: u32) -> Result<PathBuf, DockerError>;
```

Order: resolve absolute → `mkdir -p` → `chown -R` → **verify writable → return**. `chown` `EPERM`
falls back to mode `0777` with a warning, as `edu-harness` needed after
`telemetry spool error: Permission denied`.

## ADD — readiness

```rust
/// Poll until Engram answers a real operation, or fail with a named timeout.
pub async fn wait_ready(&self, socket: &Path, budget: Duration) -> Result<Ready, DockerError>;
```

Uses `POST /cli {"command":"stats"}` over the control socket via the same hyper-over-`UnixStream`
primitive Engram's own client uses. Two distinct failures, never merged:

| Outcome | Meaning |
|---|---|
| `Ready` | storage open and answering |
| `Timeout { last_error }` | socket absent, or answered `/health` but not `/cli` |
| `Died { exit_code }` | process exited before readiness — the case `edu-harness` cannot report |

## ADD — restart

```rust
/// `stop → confirm exit → start`. Never a naive retry.
pub async fn restart(&self, name: &str) -> Result<(), DockerError>;
```

Confirmation = poll `inspect` until `running == false`, bounded. If it will not stop, return
`DockerError::WillNotStop` — do **not** start a second process on a live root.

## DO NOT

- Do not stream logs (bollard 0.21 code for it does not exist in the prior art and is not needed).
- Do not publish ports. The container is reached over the mounted socket.
- Do not create two containers for one id, under any error path.
- Do not put a token in `argv`.
- Do not parse a container name — discovery filters `harness.engram.id`.

## Tests

**Unit, fake client (no daemon):**

1. `// invariant: I-2` create renders the argv/env a real create would use; the container name
   matches `container_name(id)` exactly.
2. `Inspected::from(fixture)` handles a running, an exited-with-code, and a malformed document.

**Ignored, real daemon (`#[ignore]`):**

3. `// invariant: I-4` starting a second container on a live data root is impossible through this
   API — the create path refuses before calling Docker.
4. `// invariant: I-5` a container that exits immediately yields `Died { exit_code }`, not
   `Timeout`.
5. `restart` on a stopped container starts it; on a running one stops, confirms, then starts.
6. `prepare_data_root` on a dir owned by another uid returns `DataRootUnwritable` naming the path.

## Acceptance

- [ ] no restart into a live data root
- [ ] startup death reports an exit code
- [ ] readiness never inferred from a payload key
- [ ] env never contains a non-empty provider key

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
