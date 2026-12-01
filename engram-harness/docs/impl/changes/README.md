# Change Requests & Bugs

Use this folder when a work package needs something outside its ownership. Do not edit another
WP's crate and do not silently diverge.

## `CR-<nnn>.md` — contract change

```markdown
# CR-<nnn> — <short title>

- Requested by: WP-H<nn>
- Affects: <crates / docs / WPs>
- Contract: <type / fn signature / route / env var>
- Current: <what exists>
- Proposed: <exact diff or signature>
- Why: <the need, with the failing case>
- Migration: <what other WPs must change>
- Risk: <what could break>
- Decision: proposed | approved | rejected   (orchestrator fills)
```

Rules:

- Additive changes (a new optional field, a new crate-internal helper) are fast-tracked.
- Any change to the **meaning** of an existing field, route, or env var needs a note in the
  contract doc it came from, plus a migration step.
- Wave 0 contracts are frozen. Post-freeze CRs are expected but must be justified by a concrete
  failure, not a preference.

## `BUG-<nnn>.md` — cross-WP defect

```markdown
# BUG-<nnn> — <short title>

- Reported by: WP-H<nn>
- Owner: WP-H<mm>
- Test: <failing test name, or the compiler error verbatim>
- Expected / actual:
- Minimal repro:
- Impact:
```

The owning WP fixes it; the reporter does not patch across ownership.

## Rules of evidence

Bugs here are usually one of two kinds, and the second wastes the most time:

1. **A real defect** — reproducible from the code.
2. **A measurement artefact** — the observation was taken before the event happened. An absence
   in a log or a DB snapshot is **not** evidence unless the observation point is known to be
   after the event.

State which kind you are reporting. If you cannot reproduce it from code, say so in the header
before writing the mechanism section.

> Worked example from planning this harness: `HELIX_TELEMETRY_LEVEL` was reported absent
> because a grep covered only Engram's own `crates/`. It is read by a **vendored dependency**.
> The grep was correct; the conclusion was wrong. Scope is part of the claim.
