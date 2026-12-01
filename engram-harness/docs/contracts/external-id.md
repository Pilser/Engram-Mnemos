# Contract — the external id

**Status:** frozen · **Audience:** external services, harness implementors

> **HARD REQUIREMENT FOR INTEGRATORS.** Send a UUID **without dashes**: 32 lowercase hex
> characters. Anything else is refused with `422`. There is no negotiation and no rewrite.

---

## The rule

```text
550e8400e29b41d4a716446655440000     ✅ 32 chars, lowercase hex
550e8400-e29b-41d4-a716-446655440000 ❌ 36 chars — the dashes alone break it
550E8400E29B41D4A716446655440000     ❌ uppercase
acme-prod-01                         ✅ also valid (slug form)
```

Exactly what Engram accepts, from `crates/mnemos-core/src/config.rs:571-577`:

```rust
pub fn is_valid_instance_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.starts_with('-')
        && !id.ends_with('-')
}
```

`[a-z0-9-]{1,32}`, no leading or trailing dash. A dashless UUID satisfies every clause and
keeps all 128 bits — nothing is hashed, truncated, or lost.

## Why the harness refuses instead of fixing it

Engram **silently substitutes a constant** when the id is invalid
(`crates/mnemos-core/src/config.rs:542-550`):

```rust
let instance_id = if is_valid_instance_id(&instance_id) {
    instance_id
} else {
    eprintln!("invalid instance id {instance_id:?}: expected [a-z0-9-]{{1,32}}; using \"engram\"");
    "engram".to_string()
};
```

The `eprintln!` goes to a container's stderr, which nobody reads. The consequences are
silent and compounding:

| Sent | Engram uses | Result |
|---|---|---|
| `550e8400-e29b-...` | `engram` | Every instance shares one identity |
| `ACME-01` | `engram` | `X-Engram-Instance` is useless |
| `acme-prod` | `acme-prod` | Correct |

With N containers all reporting `instance_id: "engram"`, cost and usage attribution merge
into a single bucket and per-instance policy cannot work. Nothing errors.

So the harness validates **before** creating a container and returns a named refusal:

```json
{ "error": { "type": "invalid_instance_id",
             "message": "expected 32 lowercase hex chars (UUID without dashes), got 36",
             "received_len": 36,
             "example": "550e8400e29b41d4a716446655440000" } }
```

HTTP `422 Unprocessable Entity`. The container is never created.

## The id chain

One function, in `engram-harness-domain`, used by every path — create, restart, and CLI.

```text
external_id   550e8400e29b41d4a716446655440000
      │  validate_external_id() — reject, never rewrite
      ▼
slug          550e8400e29b41d4a716446655440000          (slug == external_id, always)
      ├── docker container name   eng-550e8400e29b41d4a716446655440000
      ├── host folder             <ENGRAM_HARNESS_DATA_DIR>/550e8400e29b41d4a716446655440000/
      ├── control socket          /run/engram/550e8400e29b41d4a716446655440000.sock
      ├── provider socket         /run/wrap/550e8400e29b41d4a716446655440000.sock
      └── MNEMOS_INSTANCE_ID      550e8400e29b41d4a716446655440000
```

**`slug == external_id` under this contract.** There is no transformation step, which means
the id an external service holds is byte-identical to what Engram reports in `status` and
what appears in every harness log line.

> Only if the contract is ever relaxed (a service sends a dashed UUID) does a normalising
> branch exist. It is **not** enabled now: today the only accepted forms are the two in the
> first table.

### Why one function

`edu-harness` computes its container name in two places and they disagree —
`format!("edu-{cell}")` at `crates/eduh-runtime-kiri/src/cells.rs:72` versus
`format!("edu-cell-{}", member)` at `apps/eduhctl/src/cmd/cell.rs:43`. The result is that
`diagnose` 404s on every container that actually exists. Two implementations of one
contract drifted.

The harness derives the name **once**, in `engram-harness-domain`, and everything else calls
it. There is a test that asserts create, restart, and CLI produce the same name for the same
id.

## Uniqueness is ours to enforce

Docker will happily create a second container with a different name pointing at the same data
root. **Nothing upstream prevents it.** So:

- `external_id` is `UNIQUE` in the registry (turso).
- A create for an existing id returns `409 Conflict` and does **not** touch the running
  container.
- A stale row (container gone, data root present) is a `409` with a `reconcile` hint, not a
  silent re-create over live data.

One id, one container, one data root. Always.

## Container naming

Docker accepts `[a-zA-Z0-9][a-zA-Z0-9_.-]*`, which is strictly wider than Engram's set, so a
valid id is always a valid container name. The `eng-` prefix namespaces the harness so its
containers are greppable and cannot collide with anything else on the host.

Discovery never parses the name — it filters the `harness.engram.id` label, so a decoy named
`eng-*` without the label is ignored.

## Checklist for an integrator

- [ ] Id is a UUID with dashes removed, or a slug matching `[a-z0-9-]{1,32}`
- [ ] Lowercase only
- [ ] Length 1–32
- [ ] No leading or trailing dash
- [ ] Handles `422` with `type: "invalid_instance_id"` as a **client bug**, not a retry
- [ ] Handles `409` on duplicate instead of assuming success
