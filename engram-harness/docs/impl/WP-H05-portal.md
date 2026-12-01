# WP-H05 — HTTP portal

**Wave:** 2 · **Owns:** `crates/engram-harness-portal/**` · **Depends on:** WP-H03, WP-H02

**Produces:** the six routes, two pass-through modes, honest aggregation, named refusals

---

## Mission

One endpoint where external services create an instance and then drive *that* instance by id.
The portal routes; it does not reimplement Engram's surface.

## Non-negotiables

1. **Status-shaped routes are rebuilt; opaque routes are forwarded verbatim.** Mirroring
   `/status` means a harness release changes shape whenever Engram does.
2. **Never fabricate a healthy status.** If the socket refuses, say so and say why.
3. **Refusals are named**, never a generic `500`. See
   [`../../contracts/portal-api.md`](../../contracts/portal-api.md).
4. **One lifecycle.** Read `InstanceState` from `engram-harness-domain`; do not define a second.
5. **Cache status**, do not stampede. A UI polling ten instances must not become ten calls per
   second per user.

## Dependencies

`engram-harness-domain`, `engram-harness-store`, `engram-harness-docker`, `hyper` **or** `axum`
(choose one at implementation; justify in the handoff), `tokio`, `serde_json`, `thiserror`.

## Routes

```text
POST   /instances                 create
GET    /instances                 list + liveness
GET    /instances/<id>            registry row + liveness
DELETE /instances/<id>            stop + remove (purge optional, confirmed)
POST   /instances/<id>/restart    supervised restart
GET    /instances/<id>/status     rebuilt
GET    /instances/<id>/stats      readiness gate
ANY    /instances/<id>/<...>      verbatim pass-through
```

## ADD — create

```rust
pub struct CreateRequest { pub external_id: String }

pub async fn create(state: &PortalState, req: CreateRequest) -> Result<CreateResponse, Refusal>;
```

Order — this **is** the crash invariant:

```text
1. validate_external_id        → 422 invalid_instance_id, no container created
2. begin txn, INSERT creating  → 409 instance_exists (UNIQUE on external_id)
3. prepare_data_root + verify  → 500 data_root_unwritable { path, uid }
4. docker create + start
5. wait_ready                  → Died{exit_code} | Timeout{last_error}
6. commit row running          (failure at 4–6 → state=failed, row stays with last_error)
```

Step 2 before 3: a duplicate must cost nothing and must never touch a live data root.

## ADD — two pass-through modes

```rust
/// Rebuild from the fields the harness actually needs. Never mirror the payload.
pub async fn status_of(socket: &Path) -> Result<StatusView, Refusal>;

/// Forward bytes untouched. There the body *is* the contract.
pub async fn forward(socket: &Path, req: Request<Body>) -> Result<Response<Body>, Refusal>;
```

`StatusView` carries only what `/instances` publishes: `degraded`, `degraded_kinds`,
`transport.instance_id`, `storage.backend`, `last_error`. Everything else is reachable through
the verbatim route.

The portal does **not** reuse Engram's router: `handle_request` is `pub(crate)` and takes three
`StreamableHttpService` handles. Dial the socket with the same primitive Engram's client uses.

## ADD — readiness

```rust
/// `POST /cli {"command":"stats"}`. A 2xx with `ok:true` is ready; anything else is not.
pub async fn ready(socket: &Path) -> bool;
```

`indexes` is **not** in the socket `/status` — it exists only in the terminal path. Do not parse
a field nobody emits.

## ADD — aggregation cache

```rust
pub struct LivenessCache { /* refreshed in a background loop */ }

/// Last known liveness. Refreshed on an interval, never per request.
pub async fn snapshot(&self) -> Vec<Liveness>;
```

## ADD — auth

```rust
/// Bearer, separate from the provider proxy. Pass `Authorization` through, never strip/replace.
pub fn is_authorized(req: &Request<Body>, token: Option<&str>) -> bool;
```

## DO NOT

- Do not merge five instances' MCP tools into one list. An agent says which instance.
- Do not add a `sh -c` route. `/cli` is already a JSON command surface.
- Do not expose a host path outside `ENGRAM_HARNESS_DATA_DIR`.
- Do not return a bearer token or provider key in any response.

## Tests

**With a fake container socket:**

1. `// invariant: I-7` a refusing socket yields `up:false` + the reason, never `up:true`.
2. `// invariant: I-8` `/status` returns the rebuilt view; `/cli` and `/artifact/<id>` return the
   upstream bytes unchanged (byte-compare).
3. `// invariant: I-1` a dashed UUID create is `422`, and Docker is never called (assert on a fake).
4. Duplicate create is `409` and the running container is untouched.
5. `DELETE` without `purge` keeps `data_dir`; with `purge` and a wrong `confirm` is `422`.
6. Unknown id is `404 instance_not_found`, not a `500`.

## Acceptance

- [ ] no green status for an unreachable socket
- [ ] opaque routes byte-identical to upstream
- [ ] every refusal carries a `type`
- [ ] one state machine, imported not defined

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
