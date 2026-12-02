# STATUS — live ledger

Updated by the orchestrator after every WP handoff. **This is the only file that changes during
the build.** The WP docs are static once written; their handoff notes record what actually
landed.

Legend: `todo` · `in flight` · `review` · `done` · `blocked`

---

## Wave 0 — contracts

| Item | Status | Notes |
|---|---|---|
| `external-id.md` | **done** | 32 lowercase hex, no dashes; 422 `invalid_instance_id`; slug == external_id. |
| `data-root.md` | **done** | One mount; five CWD-relative paths named; ownership failure documented; `purge` semantics. |
| `env-split.md` | **done** | HARNESS / INJECTED / dead. `HELIX_TELEMETRY_LEVEL=off` required — defaults on. |
| `portal-api.md` | **done** | Two pass-through modes; readiness = `POST /cli stats`; three-state lifecycle. |

## Wave 1 — foundations (serial)

| WP | Invariants | Status | Owner | Notes |
|---|---|---|---|---|
| WP-H01 Domain | I-1, I-2 | **done** | worker / hy4-flash-free + main | CI `46774872786` check green, `46775013615` test green (5 passed). Review fixes: resolver 3→2, `InstanceSpec::env` now `Vec<String>` to match the renderer, dropped a `#[must_use]` on a `Result` fn, removed the CI workspace guard. Test 1 realigned: a dashed UUID is `TooLong{36}`, not `Charset`. |
| WP-H02 Store | I-3 | **done** | worker / hy4-flash-free + main | CI `46776798464` check green, `46777138322` test green (10 passed). Tests run against real turso files, 2.42s. Blocker found: turso_core 0.8.4 does not compile on current stable (E0308 in its own fts code); workspace + CI pinned to 1.99.1, the version the reference builds green on. |
| WP-H03 Docker | I-4, I-5 | **done** | worker / hy4-flash-free + main | CI `46779868226` check green, `46780052573` test green (10 passed, 4 ignored = real-daemon). Review caught a real hang: `TokioIo` never advanced the `ReadBufCursor`, so a short body would stall. Also `Permissions` was unimported. Verified bollard 0.21 field names against `bollard-stubs-1.53.1`. |

**Wave 1 exit:** crate compiles; id rejection and naming tests pass; registry round-trips one
row; a fake Docker client records the argv a create would produce.

## Wave 2 — capability (parallel)

| WP | Invariants | Status | Owner | Notes |
|---|---|---|---|---|
| WP-H04 Proxy | I-6 | **done** | worker / deepseek-v4.1-flash + main | CI `46786347377` check green, `46787220707` test green (36 passed). Agent hit its step cap pre-verification, so main read all 1,800 lines: prefix-vs-endpoint `resolve` correct, no credential laundering, no retry. 4 bind tests needed `#[tokio::test]` — `UnixListener::bind` needs the reactor. |
| WP-H05 Portal | I-7, I-8 | **done** | worker / deepseek-v4.1-flash + main | CI `46786347377` check green, `46786650267` test green (13 passed). Six compile errors fixed by main: two `E0382` partial moves, unstable `str_as_str`, missing trait import, `Arc<FakeDocker>`→`Arc<dyn Supervisor>`. **Security fix:** `auth.rs` trimmed the presented bearer, making `Bearer <tok> ` a second valid spelling of the secret. |

## Wave 3 — integration (serial)

| WP | Invariants | Status | Owner | Notes |
|---|---|---|---|---|
| WP-H06 App | I-9 | **done** | worker / deepseek-v4.1-flash + main | CI `46791647300` check green, `46792296919` test green (16 passed, 1 ignored). Binary `engram-harness`. Main fixed: unused `Supervisor` import (would fail `clippy -D warnings`), and a reconcile test whose own fixture contradicted its assertion — `reconcile` was right, the test was wrong. |
| WP-H07 Verify | I-10 | todo | — | unblocked — last WP |

---

## Known defects to verify, not assume

These were found reading Engram while planning. The harness must not depend on any of them
being fixed; each is a **follow-up** in Engram, not a prerequisite here.

| ID | Defect | Where | Harness response |
|---|---|---|---|
| ENG-001 | `HELIX_TELEMETRY_LEVEL` defaults **on** and posts to a remote endpoint | `helix-db/crates/metrics/src/cli/config.rs:32` | Inject `off` + `DO_NOT_TRACK=1`; assert in H07 |
| ENG-002 | Five paths ignore `MNEMOS_DATA_ROOT`, resolve to CWD | `retrieval/pipeline.rs:120,132`, `thresholds.rs:50`, `telemetry/lib.rs:177` | Inject all five explicitly |
| ENG-003 | `MNEMOS_DECISION_CACHE_PATH` empty means **cache off**, not default | `decision-gateway/gateway.rs:110` | Always inject |
| ENG-004 | `ensure_data_root` warns and continues on failure | `mnemos-app/boot.rs:203-218` | Pre-create + verify writable, fail at create |
| ENG-005 | Invalid `MNEMOS_INSTANCE_ID` silently becomes `"engram"` | `mnemos-core/config.rs:542-550` | Validate before create; 422 |
| ENG-006 | `indexes` absent from socket `/status` | `mnemos-app/dispatch/status.rs` | Readiness via `POST /cli stats` |
| ENG-007 | `apply_reranker` has zero call sites | `retrieval/pipeline.rs:266` | Keep injecting the path until deleted |
| ENG-008 | `MNEMOS_ARTIFACTS_*` max-bytes / inline-text / external-path read but unused | `mnemos-core/config.rs:380-395` | Do not inject |

## How to update this file

After a WP handoff:

1. Set that WP's `Status` to `review` (or `done` once acceptance passes).
2. Fill `Owner` with the agent/model that did it.
3. Put the **result** in `Notes`, not a summary: "9 indexes created; dim mismatch refuses".
4. If the WP raised a CR or found a bug, add it to the defect table.
5. If a downstream WP is unblocked, flip it from `blocked` to `todo`.

Do not rewrite WP docs during the build. Handoff notes go in the WP's own `## Handoff note`,
appended — never replacing the plan.
