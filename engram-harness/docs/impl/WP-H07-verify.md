# WP-H07 — Verification harness

**Wave:** 3 · **Owns:** `crates/engram-harness-testkit/**`, `engram-harness/deploy/test/**` · **Depends on:** WP-H06

**Produces:** an end-to-end harness whose checks can actually fail

---

## Mission

Prove the invariants against a running harness, not against a mock. This WP exists because two
harness checks in the prior art were gated behind an early return and printed *"all 32 checks
passed"* while proving nothing.

## Non-negotiables

1. **Every check must be shown red once.** For each assertion, break the thing it tests and
   confirm it fails. A check never seen failing is not a check.
2. **No early return that skips the body.** If a precondition is missing, fail — do not pass.
3. **Report the evidence**, not a count: print the observed value next to the expected one.
4. **Fake Docker is argv-recorded**, not a mock library. One script on `PATH` that records argv
   and returns fixture JSON. Same trick as `deploy/`.

## Dependencies

`engram-harness-*` (workspace), `tokio`, `serde_json`, `reqwest` or `hyper` (portal client),
`tempfile`.

## ADD — fake docker

```text
deploy/test/fake-docker      an executable on PATH
  ├── records argv to $FAKE_DOCKER_LOG
  ├── `create`  → prints a container id
  ├── `inspect` → prints fixture JSON from $FAKE_DOCKER_FIXTURES/<name>.json
  ├── `start|stop` → exit 0 (or a configured failure via $FAKE_DOCKER_FAIL)
  └── unknown verb → exit 64
```

`FAKE_DOCKER_FAIL=start` must make a create path return `Died`, so check 4 below can be shown
red.

## ADD — the checks

| # | Invariant | What it asserts | How to make it fail |
|---|---|---|---|
| 1 | I-1 | dashed UUID → `422 invalid_instance_id`, Docker never invoked | relax validation |
| 2 | I-2 | create/restart/CLI derive one name | add a second `format!` |
| 3 | I-3 | duplicate id → `409`, row unchanged | drop `UNIQUE` |
| 4 | I-4 | second create on live root refused | remove the guard |
| 5 | I-5 | startup death → `Died{exit_code}`, not `Timeout` | make readiness skip |
| 6 | I-6 | container env has empty `*_API_KEY`; proxy logs the injected one | inject the key |
| 7 | I-7 | refusing socket → `up:false` + reason | fabricate `up:true` |
| 8 | I-8 | `/cli` byte-identical; `/status` rebuilt only | mirror the payload |
| 9 | I-9 | shutdown → no container, no socket | skip shutdown |
| 10 | I-10 | **the runner itself** — a deliberately broken check must fail the run | — |

Check 10 is the meta-check: the runner must report a failure when one is planted. Without it,
this file can silently become decorative, which is exactly what happened before.

## ADD — runner

```rust
#[tokio::main]
async fn main() -> ExitCode {
    // Prints one line per check: `ok` / `FAIL` plus observed vs expected.
    // Exit code 1 if any check failed. No early return on setup error — setup
    // failure is itself a FAIL for every check that depends on it.
}
```

Invoked as `cargo run -p engram-harness-testkit -- --portal http://127.0.0.1:8787`.

## DO NOT

- Do not require a real Docker daemon for the default run. Real-daemon checks are `#[ignore]`.
- Do not assert only `is_ok()`. Assert the named refusal type.
- Do not print "all N checks passed" without N being the number that ran.
- Do not reuse Engram's `mnemos-testkit` — it sets Engram env vars in-process and this binary is
  a different workspace.

## Tests

This WP *is* the tests. Its acceptance is the runner output.

## Acceptance

- [ ] ten checks, each demonstrated failing at least once during development
- [ ] runner exits non-zero on any failure
- [ ] no check passes because setup failed
- [ ] output names observed and expected values

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
