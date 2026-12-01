# Build Order — waves, slots, PR boundaries

The WP map is [`impl/README.md`](impl/README.md). The live state is
[`impl/STATUS.md`](impl/STATUS.md). This file is the **shape of the work**.

---

## Wave 0 — contracts (done)

`contracts/*.md` are frozen. Every later doc cites them; they are not rewritten.

```
external-id.md → data-root.md → env-split.md → portal-api.md
```

## Wave 1 — foundations (serial, blocks everything)

```text
WP-H01 domain ──► WP-H02 store ──► WP-H03 docker
```

One agent, in order. `H01` declares every type and the naming function; nothing may persist or
spawn before it lands. `H02` is the registry. `H03` is the only crate that talks to Docker, and
it consumes both.

**Checkpoint:** the crate compiles, `slug_for`/`validate_external_id` tests pass, the registry
round-trips one row, and a *fake* Docker client records the argv a create would produce. No
real container yet.

## Wave 2 — capability (parallel, 3 slots)

```text
slot 1  WP-H04 proxy          independent — no registry, no docker
slot 2  WP-H03 docker         (continuation if it did not finish in Wave 1)
slot 3  WP-H05 portal         ← needs H03 merged
```

`H04` touches nothing the others own: it is Engram's outbound path and can be built against
the existing `mnemos-decision-gateway` transport code. `H05` must not invent a state machine
`H03` does not have — review `H03`'s state enum before starting.

## Wave 3 — integration (serial)

```text
WP-H06 app ──► WP-H07 verify
```

`H06` is wiring only: config, boot order, signal handling. It mirrors `mnemos-app`'s shape and
should be small. `H07` is the harness that proves the whole thing, and it is the WP most likely
to be faked — see the stop conditions.

---

## Suggested PR boundaries

Each row is one reviewable PR. Bigger than this and review collapses.

| PR | Contents | Rough size |
|---|---|---|
| 1 | WP-H01 types, ids, naming, labels | ~450 |
| 2 | WP-H02 turso registry, migrations | ~650 |
| 3 | WP-H03 bollard client, lifecycle, readiness probe | ~800 |
| 4 | WP-H04 egress proxy, key injection, allow-list | ~550 |
| 5 | WP-H05 portal routes, aggregation cache | ~700 |
| 6 | WP-H06 config, boot, shutdown | ~350 |
| 7 | WP-H07 verification harness | ~600 |

**Do not merge WP-H03 with anything.** It owns the single-writer invariant; a regression hidden
inside a 1200-line PR is the most likely way this plan goes wrong.

---

## What to verify after each PR

```sh
cargo check --workspace --all-targets
```

| After | Prove |
|---|---|
| H01 | an invalid id is rejected, never rewritten; create/restart/CLI derive the same name |
| H02 | one row per id; duplicate insert fails; migration is idempotent across two opens |
| H03 | no second container is created on a live data root; readiness gate times out loudly |
| H04 | a container dialling the socket gets a 200 with a key; the container's own key is empty |
| H05 | `/instances` never reports green for an unreachable socket |
| H06 | graceful shutdown removes sockets and leaves no container running |
| H07 | every check can fail — see below |

---

## Stop conditions

Flag these rather than pushing through.

1. **A check that cannot fail.** `edu-harness` shipped two harness checks gated behind an early
   return; they printed "all 32 checks passed" while proving nothing. Every assertion in `H07`
   must be shown red at least once by breaking the thing it tests.
2. **Two implementations of the naming contract.** If a second `format!` for a container name
   appears anywhere, stop and delete one.
3. **The harness retries a provider call.** Engram owns retry and circuit breaking. Two retry
   layers multiply traffic on an outage.
4. **A key reaches a container.** Any non-empty `OPENAI_API_KEY` inside an instance is a
   release blocker, not a warning.
5. **`unwrap()` on a request path.** Promote to a typed error before merge.
6. **A file crosses 500 lines.** Split in the same change. Deferring it means the next agent
   adds to the biggest file, because that is where it already is.
7. **Readiness inferred from a field nobody emits.** `indexes` is not in the socket `/status`.
   If a check depends on a payload key, capture the payload first.

---

## Agent slots

Same roster as Engram's `.opencode/agents/`:

| Agent | Can | Cannot |
|---|---|---|
| `worker` | edit + read | **no shell** |
| `scout` | read only | **no shell** |

`shell: deny` is enforcement. Subagents **do not build**; they report files changed and the
crates they belong to. Main runs one CI check and routes the failure to a single owner.

**Sequence:** fan out → wait for all reports → one CI check → route each error to one owner →
repeat until green.
