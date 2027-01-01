# Engram Harness — HTTP API

Everything an external service needs to drive Engram instances through the harness.

**The harness does not enforce read-only access.** It exposes Engram's complete surface —
including artifact upload and download — and leaves authorization to you. If your service needs
some callers to be read-only, enforce that in your own service. The harness will happily forward
whatever you send.

- Base URL: `http://<ENGRAM_HARNESS_HTTP_ADDR>:<ENGRAM_HARNESS_HTTP_PORT>` (default `127.0.0.1:8787`)
- All bodies are JSON. All responses are JSON unless stated.
- Errors carry a `type` string, never a bare status.

---

## 1. Authentication

If `ENGRAM_HARNESS_TOKEN` is set on the harness, every request must carry it:

```http
Authorization: Bearer <ENGRAM_HARNESS_TOKEN>
```

If it is **empty**, the portal trusts any caller — bind it to loopback only.

> This is the **portal** token. It is not the provider key and not Engram's own
> `MNEMOS_MCP_TOKEN`. The portal forwards `Authorization` to the instance untouched, so a
> two-layer setup is possible: portal token for the outer door, Engram's token inside.

**Engram's own token applies to every route, with no exceptions** — including `/health`,
`/tools`, `/status`, `/artifact/<id>` and `/telemetry/*`. Measured with a token set:

| Route | No auth | With token |
|---|---|---|
| `/health` | `401` | `200` |
| `/tools` | `401` | `200` |
| `/artifact/<id>` | `401` | `200`/`404` |
| `/recall` | `401` | `400` (no query) |

The scheme is case-sensitive `Bearer `, the token is trimmed before comparison, and the
unauthenticated body is the literal text `unauthorized` — **not** a JSON envelope.

---

## 2. The id contract

Every route below is scoped by `<id>`. It must match Engram's own instance-id rule:

```
[a-z0-9-]{1,32}   ·   no leading or trailing dash
```

| Sent | Result |
|---|---|
| `550e8400e29b41d4a716446655440000` | ✅ 32 hex, no dashes |
| `acme-prod-01` | ✅ slug form |
| `550e8400-e29b-41d4-a716-446655440000` | ❌ `422` — 36 chars, the dashes alone break it |
| `ACME-01` | ❌ `422` — uppercase |

**Send a UUID with the dashes removed.** This is a hard requirement, not a preference: Engram
silently rewrites an invalid `MNEMOS_INSTANCE_ID` to the constant `engram`, which collapses cost
and usage attribution across every instance. The harness refuses instead.

---

## 3. Instance lifecycle

### `POST /instances` — create

```json
{ "external_id": "550e8400e29b41d4a716446655440000" }
```

`201`:

```json
{ "id": "550e8400e29b41d4a716446655440000",
  "state": "running",
  "created_at": "2026-12-02T10:00:00Z",
  "docker": { "name": "eng-550e8400e29b41d4a716446655440000", "state": "running" },
  "sockets": { "control": "/run/engram/....sock", "provider": "/run/wrap/provider.sock" },
  "data_root": "/var/lib/engram-harness/550e8400e29b41d4a716446655440000" }
```

**Host layout** — the control socket directory is a sibling of the per-instance data root, so
socket files never enter the mount the container owns. The provider socket is **one file for the
whole harness**:

```text
<DATA_DIR>/
├── harness.db              the registry
├── provider.sock           the ONE egress listener (all instances)
├── sockets/
│   └── <id>.sock           this instance's control socket (mode 0666)
└── <id>/                   -> bind-mounted at /data/helix
```

**Inside every container:**

| Container path | Backed by | Purpose |
|---|---|---|
| `/data/helix` | `<DATA_DIR>/<id>/` | this instance's store |
| `/run/engram/<id>.sock` | `<DATA_DIR>/sockets/<id>.sock` | control — per instance |
| `/run/wrap/provider.sock` | `<DATA_DIR>/provider.sock` | providers — **shared** |

### `ENGRAM_HARNESS_DATA_DIR` must point somewhere the harness user genuinely owns

Everything above lives under `ENGRAM_HARNESS_DATA_DIR`, and the containers write into it as the
**image's uid** (10001 for the bundled image), not as the harness user. That asymmetry is fine
while the harness can still reach the files — and it silently is not, over time.

Point it at a directory the harness user owns. Do **not** point it at `/tmp`, a directory owned
by root, or a path handed over from another project.

**What goes wrong when it does not own the directory:**

| Symptom | Cause |
|---|---|
| `cannot chown <DATA_DIR>/<id> to 10001:10001 (EPERM); falling back to mode 0777` at create | The harness cannot give the data root to the container uid. It opens the tree to `0777` and continues, so nothing fails **yet**. |
| `rm: cannot remove '<DATA_DIR>/<id>/wal/…sst': Permission denied` | Container-written files belong to uid 10001; the harness user cannot delete them. |
| `DELETE /instances/<id>` with `purge:true` → `500` | Same cause: `remove_dir_all` fails partway, **after** the container has already been stopped and removed. |
| The data root keeps growing with no way to reclaim it | Each instance leaves a tree only root can clean. |
| A re-create on the same id fails or inherits a half-deleted store | The old tree is still there, owned by the previous container. |

The failure is asymmetric on purpose: the harness never deletes data it cannot prove it may
delete. That protects you from a silent wipe, and it means the directory has to be yours for
`:purge` to work at all.

**Practical rule:** create the directory before first start, own it as the harness user, and keep
it on a volume you control. The harness logs the resolved absolute path at boot — check that line,
because a relative path is resolved once and then never again.

### The proxy path

Engram never holds a provider key and never dials a provider directly. Every container gets:

```text
OPENAI_BASE_URL=http+unix:///run/wrap/provider.sock?host=localhost
EMBEDDING_BASE_URL=http+unix:///run/wrap/provider.sock?host=localhost
MNEMOS_DECISION_BASE_URL=http+unix:///run/wrap/provider.sock?host=localhost
OPENAI_API_KEY=            (empty)
MNEMOS_DECISION_API_KEY=   (empty)
```

The harness owns the real credentials and injects them outbound. **One proxy listens once and
every container dials the same mounted socket**, so callers are told apart by the
`X-Engram-Instance` header Engram sends on every provider request.

The harness refuses to create an instance when `<DATA_DIR>/provider.sock` does not exist yet — a
container that boots and then cannot reach a provider looks healthy and fails at the first
ingest, which is harder to diagnose than a refusal at create time.

The `/status` response reports the **container-side** paths; the host control socket is
`<DATA_DIR>/sockets/<id>.sock`.

The harness: validates the id → inserts a registry row → creates and chowns the host data
directory → creates and starts the container → waits until Engram answers a real
`POST /cli {"command":"stats"}` → commits `running`.

### `GET /instances` — list

```json
[{ "id": "550e8400...", "state": "running", "up": true, "degraded": false, "status_age_ms": 1200 },
 { "id": "acme-prod-01", "state": "failed", "up": false, "degraded": null,
   "error": "socket /run/engram/acme-prod-01.sock refused" }]
```

`up:false` always carries an `error`. Liveness is cached and refreshed in the background — do not
read this as a live probe.

### `GET /instances/<id>` · `DELETE /instances/<id>` · `POST /instances/<id>/restart`

`DELETE` stops and removes the container, **keeping the data root**. To delete data as well:

```json
{ "purge": true, "confirm": "<id>" }
```

The legacy query form `?purge=true&confirm=<id>` is also accepted; when both are
present the body wins.

`purge` without a matching `confirm` is `422`. This is the only destructive operation.

> **A purge deletes files written by the container user, so it only works if the harness user owns
> the data directory.** Engram runs as the image uid (10001 by default) and owns everything under
> the data root. A harness running as a different uid cannot remove those files — `remove_dir_all`
> fails with `Permission denied` and the delete returns `500`, **after** the container has already
> been stopped and removed. See
> [`ENGRAM_HARNESS_DATA_DIR` must point somewhere the harness user owns](#engram_harness_data_dir-must-point-somewhere-the-harness-user-genuinely-owns).
>
> A plain `DELETE` with no `purge` is unaffected: it stops and removes the container and keeps
> the data root.

`restart` is supervised: stop → confirm the process exited → start. It never starts a second
process on a live data root.

### `GET /instances/<id>/status` · `/stats` · `/health`

`/stats` is the **readiness gate** — it answers only after storage is open:

```json
{ "ok": true, "ready": true, "data": { "total_engrams": 0, "concepts": 0, ... } }
```

`/status` is **rebuilt**, not mirrored: five fields are extracted so this shape is stable across
Engram releases. Everything else is reachable through the verbatim route.

```json
{ "degraded": false,
  "degraded_kinds": [],
  "storage": { "ok": true },
  "transport": { "instance_id": "550e8400e29b41d4a716446655440000" },
  "last_error": null }
```

`storage.ok` is whether the daemon could read its own store — **there is no `storage.backend`
field**, despite what an earlier draft of this document said. A `null` here means "Engram did not
report", never "healthy": an absent value is not evidence of anything.

---

## 4. Driving an instance

**This is the important part.** Everything after `/instances/<id>/` is forwarded to that
instance's Unix socket with the prefix stripped:

```http
POST /instances/<id>/recall     →  the container receives  POST /recall
POST /instances/<id>/cli        →  the container receives  POST /cli
GET  /instances/<id>/artifact/7 →  the container receives  GET  /artifact/7
```

Headers, method, query and body are passed through. `Authorization` is forwarded untouched, never
stripped or replaced.

`/status`, `/stats` and `/health` are the exception: they are **rebuilt** from a known subset, not
mirrored, so the harness's own payload shape is stable across Engram releases. Everything else is
verbatim.

> **The authoritative command list is the instance's own `GET /tools`** — but it is **not
> public**. If `MNEMOS_MCP_TOKEN` is set on the instance, `/tools` returns `401 unauthorized`
> like every other route. Fetch it *with* the bearer. It returns a machine-readable catalog with
> methods and fields per command, generated from the same constant the router uses — there is a
> test that fails if a route is added without advertising it. Read it at runtime rather than
> hard-coding a table that will drift.

---

## 5. The command surface

Two equivalent entry points. Both reach the same handlers; use whichever fits.

| Style | Call | Response |
|---|---|---|
| **Mirror** (recommended) | `POST /instances/<id>/recall` | `{"ok":true,"data":{...}}` |
| **CLI** | `POST /instances/<id>/cli` `{"command":"recall", ...}` | same envelope |

The mirror is friendlier for routing and logging because the verb is in the path.

> **Every verb accepts both `GET` and `POST`, and on `GET` the verb is still in the path.**
> `GET /ingest?text=x` performs a **real write** — verified reaching the embedding provider. The
> HTTP method carries no meaning; the verb does. Do not treat `GET` as safe.

### Memory

| Verb | Fields | Returns |
|---|---|---|
| `/ingest` | `text*`, `prev_id?`, `seq_pos?`, `domain?`, `document?`, `at?`, `attach?` | `{engram_id, domain}` (document chunk adds `chunk_ord`) |
| `/recall` | `query*`, `limit?=5` (cap 100), `offset?=0` (cap 1000), `domain?`, `cross_domain?`, `follow_seq?`, `depth?`, `dir?` | `{results[], recall_id, truncated, limit, offset}` |
| `/reward` | `score*` (−1.0..1.0), `recall_id?`, `attributions?` | `{applied:true}` |
| `/update` | `id*`, `title?`, `description?`, `domain?` | `{updated, reembedded}` |
| `/link` | `from*`, `to*`, `label*`, `caption?`, `ord?` | `{linked, already, edge_id}` |
| `/unlink` | `from*`, `to*`, `label*`, `edge_id?` | `{unlinked}` |
| `/links` | `id*`, `offset?=0` (cap 1000), `limit?=100` (cap 500) | `{edges[], total, truncated, limit, offset}` |
| `/forget` | `kind*` (engram\|document\|artifact), `id*`, `hard?`, `delete_bytes?`, `force?` | `{deleted, bytes_deleted, refused}` |

> **`/recall` is not a pure read.** It increments `activation_count` on every returned hit, which
> feeds the recency signal, and it creates a `recall_id` ledger entry. A caller that recalls but
> never rewards leaves that attribution unclosed. This is by design — memory learns from use.

> **Scope matters.** An engram ingested with no `domain` lands in `unsorted` (plain) or
> inherits its predecessor's domain (sequential); a document chunk always inherits its
> document's domain. A recall with no `domain` admits the default buckets — `shared` and
> `unsorted` — so a domain-less write is visible to a domain-less recall. Naming a
> `domain` restricts to that domain (+ `shared`); `cross_domain:true` admits everything
> (except quarantined unless named/bridged). The ingest reply echoes the stored
> `domain` read back from the node.

#### Page caps and truncation (exact ceilings)

All paged surfaces clamp `limit`/`offset` server-side and report cuts honestly —
a reply carries `truncated:true` whenever the effective page is smaller than what
was requested or more rows exist beyond it; nothing is silently cut.

| Surface | `limit` default → cap | `offset` cap | Extra fields |
|---|---|---|---|
| `/recall` | 5 → **100** | **1000** | `truncated`, `limit`, `offset` (effective) |
| `/find` | 5 → **100** | **1000** | `truncated`, `limit`, `offset` |
| `/links` | 100 → **500** | **1000** | `total`, `truncated`, `limit`, `offset` |
| `/domain` `list` | 100 → **200** | **1000** | `total`, `truncated`, `limit`, `offset` |
| `/domain` `review` | 20 → **100** | **1000** | `truncated`, `limit`, `offset` |
| `/feed` | 20 → **200** | `from` = chunk-ord cursor | `truncated`, `limit`, `from`, `next_from` |

`/update` with a `domain` re-scopes the node (property + exactly-one `InDomain`
edge rewritten) and replies `{updated, reembedded}`; a domain change does **not**
re-embed (`reembedded` stays `false` — domain is not part of the embedded text).

### Documents

| Verb | Fields | Returns |
|---|---|---|
| `/document` (`op=create`) | `title*`, `description?`, `domain?`, `source_artifact?` | `{document_id}` |
| `/document` (`op=info`) | `id*` | `{document_id, title, domain, chunk_count, next_ord, ord_gaps[], tail_id}` |
| `/document` (`op=forget`) | `id*`, `hard?` | `{deleted, bytes_deleted, refused}` |
| `/feed` | `document_id*`, `from?=0`, `limit?=20` (cap 200) | `{chunks[], truncated, limit, from, next_from}` |

**To append chunks to a document**, there is no separate route — use `/ingest` with `document`:

```sh
curl -s -XPOST localhost:8787/instances/<id>/ingest -H 'content-type: application/json' \
  -d '{"text":"chunk about basalt","document":1}'
# -> {"ok":true,"data":{"chunk_ord":0,"engram_id":2}}
```

`at` pins an explicit ord, but **only the next free one is accepted** — below `next_ord` is
refused (no renumbering), above is refused (no gaps), negative is refused. Omit `at` to append.

**Each `/feed` chunk carries four keys, and two names are not what you would guess:**

```json
{ "chunks": [ { "$id": 2, "chunk_ord": 0, "episode_raw": "chunk about basalt", "seq_pos": 0 } ] }
```

`$id` — not `engram_id`. `episode_raw` — not `text`. There is no artifacts field; to find a
chunk's artifacts call `/links <$id>` and read the `AttachedTo` edges.

A `forget` on a document **always drops its chunk engrams**; the soft path was removed because a
soft forget left the text fully recallable. `bytes_deleted` applies to artifacts only.

### Artifacts

| Verb | Fields | Returns |
|---|---|---|
| `/attach` | `description*`, plus **one of** `bytes` / `path` / `link_url` / `link_path`; `title?`, `domain?`, `kind?`, `tags?`, `attach_engram?`, `supersedes?`, `caption?` | `{artifact_id, deduped}` |
| `POST /artifact` | **raw bytes**, metadata in query params | `{artifact_id, deduped}` |
| `GET /artifact/<id>/meta` | — | JSON metadata (`/info` is an alias) |
| `/find` | `query?`, `sha256?`, `limit?=5` (cap 100), `offset?=0` (cap 1000), `domain?`, `kind?`, `tag?`, `cross_domain?`, `embedding?` | `{results[], truncated, limit, offset}` |
| `GET /artifact/<id>` | — | raw bytes, or `410` if gone |

### Uploading bytes — three paths, pick by size

**1. `POST /artifact` — the streaming path. Use this for anything real.**

Send the raw bytes with `content-type: application/octet-stream`; metadata goes in **query
parameters**, not a JSON body:

```sh
curl -s -XPOST "localhost:8787/instances/<id>/artifact?description=blob&title=blob.bin&domain=unsorted&kind=data&tag=one&tag=two" \
  -H 'content-type: application/octet-stream' \
  --data-binary @blob.bin
# -> {"ok":true,"data":{"artifact_id":0,"deduped":false}}
```

Query fields: `description*`, `title?`, `domain?`, `kind?`, `tag?` (repeatable),
`attach_engram?` (repeatable). This path is **exempt from the JSON body cap** because it never
parses JSON, and it is **streamed** — a 200 KiB upload costs no daemon RSS growth.

**2. `/attach` with `bytes` — JSON, for tiny payloads only.**

There is no base64 codec (`artifact_args.rs:50` accepts only `as_array`), and **out-of-range
values are silently dropped** — `u8::try_from(n).ok()` — so a malformed array produces a
**truncated file with `ok:true`**. Send integers 0–255 only, and verify by `sha256` afterwards.
Each byte becomes 1–4 ASCII chars plus a comma, so 100 KB is roughly 350 KB of JSON.

**3. `/attach` -- `path`, `link_url`, `link_path`.** `path` is a **daemon-side** file read into
the CAS and is **not** gated by any allow-list — it is a file-read primitive. `link_path` is
gated by `MNEMOS_ARTIFACTS_ALLOW_EXTERNAL`. `link_url` stores a URL and no bytes.

> **Sending raw bytes to `/attach` returns `400 bad json`.** `/attach` is JSON-only; raw bytes go
> to `POST /artifact`.

### Two limits, do not conflate

| Limit | Default | Applies to |
|---|---|---|
| `MNEMOS_MAX_BODY_BYTES` | 8 MiB | JSON request bodies. `POST /artifact` is **exempt**. |
| `MNEMOS_ARTIFACTS_MAX_BYTES` | 256 MiB | One artifact, on all three paths; enforced mid-stream, staging file removed. |

Exceeding either returns `413`:

```json
{ "ok": false, "error": "request body exceeds 8388608 bytes" }
{ "ok": false, "error": "artifact too large: 6000 bytes exceeds MNEMOS_ARTIFACTS_MAX_BYTES=5000 bytes" }
```

### Artifact metadata — `GET /artifact/<id>/meta`

```json
{ "artifact_id": 0, "sha256": "ee9f4b1a…", "size_bytes": 200000,
  "storage": "cas", "mime": "application/octet-stream",
  "kind": "data", "title": "blob", "attached_to": [1, 2] }
```

`attached_to` lists the **source engrams** the artifact is attached to. `/info` is an alias.

### Download — `GET /artifact/<id>`

```sh
curl -s localhost:8787/instances/<id>/artifact/1 -o greeting.txt
curl -s -D- localhost:8787/instances/<id>/artifact/1 -o /dev/null   # headers only
```

**Streamed**, not buffered — a 200 KiB download costs no daemon RSS growth.

For anything larger, prefer `path` — the **daemon** reads the file, so the bytes never travel as
JSON. `path` is not gated by `MNEMOS_ARTIFACTS_ALLOW_EXTERNAL`; `link_path` is. Treat `path` as
an administrative capability: it copies any file the daemon can read into the CAS.

**Download:**

```sh
curl -s localhost:8787/instances/<id>/artifact/1 -o greeting.txt
curl -s -D- localhost:8787/instances/<id>/artifact/1 -o /dev/null   # headers only
```

Response headers:

| Header | Value |
|---|---|
| `content-type` | stored MIME, else `application/octet-stream` |
| `content-length` | byte count |
| `etag` | derived from `sha256` — send `if-none-match` to get `304` |
| `content-disposition` | `inline` by default; `?download=1` forces attachment |
| `content-security-policy` | `sandbox` |
| `x-engram-artifact` | `id=… storage=… kind=… sha256=…` |

Status: `200` bytes · `304` not modified · `404` unknown id · `403` `storage=file` outside the
allow-list · `410` metadata exists but bytes are gone (the body names the sha256) ·
`405` wrong method.

`/find` never embeds server-side. `embedding` is caller-supplied — a numeric array or CSV — and
when absent the **vector leg is skipped, not faked**. One result object:

```json
{ "artifact_id": 1, "title": "probe", "description": "…", "domain": "unsorted",
  "kind": "text", "score": 0.83, "url": "/artifact/1", "matched": ["exact","text"] }
```

`url` is always `/artifact/<id>`, never bytes. `matched` names the signals that found it
(`exact`, `text`, `vector`).

**There is no metadata route.** `/artifact/<id>/info` and `/artifact/<id>/meta` both fall through
to the mirror parser and `400`. To read metadata without downloading, use the
`x-engram-artifact` header on a `HEAD`/`GET`, or `/find`, or `/links <engram_id>` for
`AttachedTo` edges. This is a **gap in Engram**, documented here rather than papered over.

**Deletion and dedupe:** attaching identical bytes twice returns the **same** `artifact_id` with
`deduped:true` — there is no second node and no refcount above 1. So `refused` in the `/forget`
response is effectively unreachable through this API.

### Domains and maintenance

| Verb | Notes |
|---|---|
| `/domain` | sub-ops `add`, `list`, `review`, `promote`, `policy`, `quarantine` (paged list/review — see caps table) |
| `/setup` | creates indexes; idempotent |
| `/consolidate` | prune/compress; `aggressive?` |
| `/status`, `/stats`, `/health` | operational reads |

**Domain sub-op sensitivity** (for caller-side gating):

| Sub-op | Effect | Safe for |
|---|---|---|
| `list`, `review` | reads only | read-only callers |
| `add`, `promote` | creates a domain / moves one engram (+edges) into it | writer (owner) callers |
| `quarantine`, `policy` | flips recall exclusion / routing thresholds for **everyone** | operator only — never expose to end users |

**`/setup` is automatic.** The daemon bootstraps its vector indexes at provision
(stamp-guarded, dim-mismatch refuses to start) before it serves anything, so a
caller never needs to call `/setup`; it remains available as an idempotent repair.
(`MNEMOS_SETUP_ON_START=0` disables this — the harness never sets it.)

**`/consolidate` defaults to `aggressive:false` on the HTTP/mirror surface** —
decay/prune only. `aggressive:true` additionally runs mitosis splits, identity
crystallization and contradiction scans, guarded by a cost check that skips
concepts whose `source_count` has not grown since the last cycle (steady-state
aggressive cycles spend ~zero LLM calls). The report is small counters
(`pruned`, `compressed`, `promoted`, `contradictions_linked`), safe to surface.
Note the divergence: the local CLI and the background ticker default to
aggressive — always pass `aggressive` explicitly over HTTP. Gate it writer-only.

---

## 6. Response envelope and errors

Every mirror and `/cli` response:

```json
{ "ok": true,  "data":  { ... } }
{ "ok": false, "error": "message" }
```

**Check `ok`, not only the status code.** This is the single most important rule in this
document. Measured behaviour:

| Case | HTTP status | Body |
|---|---|---|
| Success | `200` | `{ok:true, data}` |
| **Caller error — missing field, bad JSON, unknown op** | **`200`** | `{ok:false, error}` |
| Auth failure | `401` | plain text `unauthorized`, **no JSON envelope** |
| `/artifact/<id>` unknown · malformed id | `404` · `400` | plain text |
| Mirror route, not-found error | `404` | `{ok:false, error}` |
| Mirror route, config/internal error | `400` | `{ok:false, error}` |
| Mirror route, anything else | `500` | `{ok:false, error}` |

A client that branches only on status will treat *"missing required field"* as a success. Parse
`ok` on every call.

Portal-level refusals (before any container is dialled) always carry a `type`:

| Status | `type` | Cause |
|---|---|---|
| `422` | `invalid_instance_id` | Bad id shape |
| `409` | `instance_exists` | Id already registered |
| `404` | `instance_not_found` | Unknown id |
| `500` | `data_root_unwritable` | Host directory not writable by the container uid |
| `502` | `container_unreachable` | Instance socket refused |
| `503` | `docker_unavailable` · `image_missing` | Daemon or image problem |

```json
{ "error": { "type": "invalid_instance_id",
             "message": "expected 32 lowercase hex chars (UUID without dashes), got 36",
             "received_len": 36,
             "example": "550e8400e29b41d4a716446655440000" } }
```

A `409` is not a retry hint — resolve it, because the id is taken.

---

## 7. A complete worked example

```sh
H=http://127.0.0.1:8787
ID=550e8400e29b41d4a716446655440000

# create
curl -s -XPOST $H/instances -H 'content-type: application/json' \
  -d "{\"external_id\":\"$ID\"}"

# write
curl -s -XPOST $H/instances/$ID/ingest -H 'content-type: application/json' \
  -d '{"text":"water boils at 100 celsius","domain":"unsorted"}'

# read it back — the domain must match what you wrote
curl -s -XPOST $H/instances/$ID/recall -H 'content-type: application/json' \
  -d '{"query":"at what temperature does water boil","limit":5,"domain":"unsorted"}'

# close the loop so memory learns
curl -s -XPOST $H/instances/$ID/reward -H 'content-type: application/json' \
  -d '{"score":1.0,"recall_id":<recall_id from the recall above>}'

# upload a file, then fetch it
curl -s -XPOST $H/instances/$ID/attach -H 'content-type: application/json' \
  -d '{"description":"boiling point note","title":"note.txt","bytes":[104,105]}'
curl -s $H/instances/$ID/artifact/1 -o note.txt
```

---

## 8. What this API does not do

- **No cross-instance search.** Each id is an isolated store with its own data root. Searching
  across instances is a federation problem, not a routing one.
- **No fan-out writes.** One call, one instance.
- **No read-only enforcement.** Deliberate — see the top of this document.
- **No MCP aggregation.** MCP is available per instance at `/instances/<id>/mcp` if you want it,
  but a service-to-service caller wants the JSON mirror, not a JSON-RPC/SSE session handshake.
