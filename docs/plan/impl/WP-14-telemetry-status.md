# WP-14 — Telemetry & Status

**Wave:** E · **Owns:** `mnemos-telemetry`, `mnemos-app` (status) · **Depends on:** WP-10..WP-13

**Produces:** Additive `status` blocks; degradation always visible

---

## The rule this work order enforces

From the architecture docs: **never fail an operation because a provider is down, and never
pretend quality is unchanged.** That is only honest if the degradation is visible in one
place an operator actually looks: `engram status`.

## A. Existing telemetry is fine; it needs coverage

`mnemos_telemetry::global().record(crate, op, ok, detail)` already exists and is used
throughout. Do not build a new mechanism. Add a `record` call to each new path:

| Path | Op | Detail |
|---|---|---|
| ingest | `ingest` | `engram_id`, `degraded=<kinds>` |
| ingest dedupe | `ingest.dedupe` | `verdict`, `max_prob`, `candidate_id` |
| order | `ingest.seq_drift` | node vs edge `pos` mismatch |
| documents | `document.append` | `document_id`, `chunk_ord`, `next_ord` |
| documents | `document.refuse` | `document_id`, `count`, `limit` |
| artifacts | `artifact.register` | `artifact_id`, `sha256`, `deduped`, `size` |
| artifacts | `artifact.store` | `sha256`, `bytes`, `ms` |
| artifacts | `artifact.gc` | `orphans`, `dangling`, `freed_bytes` |
| artifacts | `artifact.download` | `artifact_id`, `bytes`, `status` |
| find | `find` | `hits`, `signals`, `ms`, `degraded=false` |
| graph | `link` / `unlink` / `forget` | ids, label, `deleted`, `bytes_deleted` |
| domains | `domain.route` | `domain`, `confidence`, `degraded` |
| decisions | `decision.call` | `kind`, `provider`, `model`, `tokens`, `ms`, `cache` |
| decisions | `decision.cache_hit` | `kind`, `key_prefix` |
| decisions | `decision.degraded` | `kind`, `reason` |
| unix | `unix.serve` | `path`, `bind_ok` |

Keep `detail` a short single line — it is displayed in a ring buffer and a JSONL sink.

## B. `status` payload

Today `status` returns storage/learning/embedding/llm
(`main.rs:1138-1180`, `mcp-http:800-840`). Extend without breaking existing keys:

```json
{
  "storage": { "ok": true, "stats": { … } },
  "learning": { … },
  "embedding": { "ok": true, "transport": "unix", "note": "…" },
  "llm":       { "ok": true, "transport": "unix", "note": "…" },
  "decisions": {
    "enabled": true,
    "provider": "primary",
    "model": "jev-1.14.0",
    "transport": "unix:/run/wrap/llm.sock",
    "instance_id": "engram-a1b2",
    "cache_hits": 1284,
    "cache_misses": 96,
    "degraded": false,
    "degraded_kinds": [],
    "last_error": null,
    "cost_today": 0.0123
  },
  "indexes": { "version": 2, "dim": 384, "ok": true, "missing": [] },
  "artifacts": {
    "enabled": true,
    "dir": "/data/helix/artifacts",
    "count": 41,
    "bytes": 104857600,
    "dangling": 0,
    "orphans": 0
  },
  "transport": {
    "tcp":  { "enabled": true, "bound": "127.0.0.1:4545" },
    "unix": { "enabled": true, "path": "/run/engram/engram.sock",
              "mode": "0660", "live": true }
  }
}
```

Rules:

- **Additive only.** Removing a key breaks agents that parse `status`. Keep `storage`,
  `learning`, `embedding`, `llm` exactly as-is.
- `degraded` is the single boolean an agent should branch on.
- `last_error` is the *most recent* failure, not a log — one line, enough to name the cause.
- `cost_today` comes from the decision cache's usage records (08); `0.0` if unknown.

## C. Health vs status

- `/health` must stay DB-free and provider-free (`mcp-http:326-334`). Do **not** add a
  provider probe; a liveness check that fails when a vendor is slow causes restart storms.
- `status` is the place for probes, and it should not block on them: report the **cached**
  last-known state, refreshed by a background task, not by an inline network call per
  request. A `status` call that takes 8 s because it pings a provider is a bug.

## D. Counter helpers

Add small, cheap counters so `status` does not scan the artifact tree every call:

```rust
// mnemos-telemetry
pub fn incr(name: &str, by: u64);
pub fn gauge(name: &str, value: f64);
pub fn snapshot() -> serde_json::Value;   // counters + gauges as JSON
```

`artifact.count` / `artifact.bytes` become gauges updated on register/forget/gc, with a
periodic reconcile (cheap: `scan()` once an hour) rather than a per-status directory walk.

## DO NOT

- **Do not** remove or rename existing `status` keys.
- **Do not** make `/health` touch the DB or a provider.
- **Do not** do synchronous network probes inside `status`.
- **Do not** log inputs by default. The decision doc §B7 requires a salted hash, not the
  text, unless `telemetry.capture_inputs` is explicitly on.
- **Do not** log provider keys, artifact paths outside the allow-list, or full file
  contents.

## Tests

1. `status` JSON contains every documented key and preserves the legacy four.
2. `/health` performs zero storage/provider calls (assert with a counting mock).
3. `status` under a dead provider returns promptly (< 100 ms in a test with a mock that
   hangs) because it reads cached state.
4. Counters: register 3 artifacts → `artifacts.count == 3`; forget one → 2; `gc` updates
   `orphans`/`dangling`.
5. Decision cost accumulates from usage records, and `cost_today` resets on a UTC date
   boundary (inject the clock).
6. No test asserts on exact telemetry `detail` strings beyond prefixes — they are for humans
   and will be edited.

## Acceptance

- [ ] degradation always visible via `status.degraded`
- [ ] no silent failure path in the new subsystems
- [ ] `status` is fast and non-blocking
- [ ] no secrets or raw inputs in telemetry

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
