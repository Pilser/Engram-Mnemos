# Contract — the portal API

**Status:** frozen · **Audience:** external services, harness implementors

One HTTP endpoint. External services create Engram instances through it, then drive a specific
instance by id through the same endpoint.

```
POST   /instances                 create one instance
GET    /instances                 list, with honest liveness
GET    /instances/<id>            one instance's registry row + liveness
DELETE /instances/<id>            stop + remove (data kept unless purge)
POST   /instances/<id>/restart    supervised restart
GET    /instances/<id>/status     that instance's /status, re-serialised
GET    /instances/<id>/stats      readiness gate — see below
ANY    /instances/<id>/<...>      opaque pass-through to the container socket
```

---

## Pass-through: two modes, chosen deliberately

| Routes | Mode | Why |
|---|---|---|
| `/status`, `/stats`, `/health` | **extract and rebuild** | Aggregation needs a handful of fields. Mirroring the whole payload means a harness release changes shape whenever Engram does — an agent's parser breaks on a dependency upgrade. |
| `/cli`, `/mcp`, `/artifact/<id>`, everything else | **verbatim** | There the body *is* the contract. Forward bytes untouched. |

The wrapper does **not** reuse Engram's router. `handle_request` is `pub(crate)` and takes
three `StreamableHttpService` handles — that is the daemon's in-process wiring, not an
interface. The portal dials the container socket with the same primitive Engram's own client
uses (`mnemos_mcp_http::post_json_over_unix`).

## Readiness — not `/status`

`GET /instances/<id>/status` returns Engram's payload, but **`indexes` is not in it.** The key
exists only in the terminal `engram status` path; the socket `/status` goes through the mirror
and emits eleven other keys. Measured on a live daemon:

```
GET /status   → artifacts, decisions, degraded, degraded_kinds, embedding,
                last_error, learning, llm, providers, storage, transport
```

So the readiness gate is a real operation, not a parsed field:

```text
POST /cli {"command":"stats"}  →  {"data":{"total_engrams":N,...},"ok":true}
```

That only answers after storage is open, and fails loudly if indexes were never built. One
call, one boolean, no key-shape dependency.

`GET /health` is **liveness only** — it is DB-free by design and will answer for a container
that could not open its store.

## Create

```http
POST /instances
Content-Type: application/json

{ "external_id": "550e8400e29b41d4a716446655440000" }
```

Order of operations — this **is** the crash invariant:

```text
1. validate_external_id        → 422 with a named reason, no container created
2. begin registry txn          → INSERT ... state='Creating'; UNIQUE on external_id → 409
3. resolve + mkdir + chown host dir → verify writable  → 500 here, not after boot
4. docker create + start
5. wait for readiness gate     → POST /cli stats over the socket
6. commit row                  → state='Running', docker_name, socket paths
   (failure at 4/5 → state='Failed' with the last error; the row stays)
```

Step 2 before step 3: a duplicate id must cost nothing, and must not touch a live data root.

Response:

```json
{ "id": "550e8400e29b41d4a716446655440000",
  "state": "Running",
  "created_at": "...",
  "docker": { "name": "eng-550e8400...", "state": "running" },
  "sockets": { "control": "/run/engram/....sock", "provider": "/run/wrap/....sock" },
  "data_root": "./engram-harness/550e8400..." }
```

Never returns a provider key, a bearer token, or a host path outside the configured data dir.

## Refusals are named, never a generic 500

| Condition | Status | `type` |
|---|---|---|
| Bad id shape | `422` | `invalid_instance_id` (see [`external-id.md`](external-id.md)) |
| Id already exists | `409` | `instance_exists` + `reconcile` hint |
| Stale row, container gone, data present | `409` | `instance_stale` |
| Data dir not writable by runtime uid | `500` | `data_root_unwritable` + path + uid |
| Docker unreachable | `503` | `docker_unavailable` |
| Image missing | `503` | `image_missing` + tag |
| Unknown instance | `404` | `instance_not_found` |
| Container down, route is opaque | `502` | `container_unreachable` + the socket error |

A control plane that shows green because it could not reach anything is worse than none.

## List — aggregation is honest

```json
[{ "id": "550e8400...", "state": "Running", "up": true,  "degraded": false, "status_age_ms": 1200 },
 { "id": "acme-prod-01", "state": "Failed", "up": false, "degraded": null,
   "error": "socket /run/engram/acme-prod-01.sock refused" }]
```

Two rules:

- **Never fabricate a healthy status.** If the socket refuses, say so and say why.
- **Cache, do not stampede.** Status is refreshed in a background loop; a UI polling ten
  instances every second must not become ten requests per second per user.

## Lifecycle — three states, supervised restart

```
             create                    ready
   (none) ──────────► Creating ──────────────► Running
                         │                       │
                         │ fail                  │ crash / restart requested
                         ▼                       ▼
                      Failed ◄────────────── Stopping
                         │                       │  confirmed exited
                         │ retry                 ▼
                         └───────────────── Starting ──► Running
```

The intermediate `Stopping` state exists because of HelixDB's single-writer rule: starting a
second process on a live data root invalidates the first one, and a mid-write invalidation
loses data. Restart is therefore `stop → **confirm exit code** → start`, never a naive retry
loop.

`edu-harness`'s blind spot: a container that dies on boot goes `Failed` after a 30s timeout
with **no exit code surfaced**. The harness reads the exit code and puts it in the registry and
the refusal body.

Auto-restart policy:

| Condition | Action |
|---|---|
| Exited non-zero | Restart, bounded backoff, count in the row |
| Exited zero | Treat as operator stop; do not restart |
| `N` restarts in `T` | Mark `Failed`, stop retrying, expose why |
| Harness shutdown | Stop all with `SIGTERM`, confirmed, before the registry closes |

## Auth

The control plane is more sensitive than the provider proxy, because `/cli` can write and
`/artifact` can read files.

- **A separate credential from the provider proxy.** An operator token is not a provider key.
- **Per-instance scoping** when the deployment distinguishes callers.
- **Engram keeps its own `MNEMOS_MCP_TOKEN`.** The portal passes `Authorization` through
  untouched — two layers, each able to refuse.

## What this is not

- **Not a dashboard.** A UI can be built *on* this; the portal serves the API.
- **Not a shell.** `/cli` is already a JSON command surface. No `sh -c` route.
- **Not a fan-out writer.** No "ingest into all instances" route.
- **Not an MCP aggregator.** An agent that wants a specific memory says which instance.
