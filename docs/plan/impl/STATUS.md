# STATUS — live ledger

Updated by the orchestrator after every WP handoff. **This is the only file that changes
during the build.** The WP docs are static once written; their handoff notes record what
actually landed.

Legend: `todo` · `in flight` · `review` · `done` · `blocked`

---

## Wave A — foundations (serial)

| WP | Slices | Status | Owner | Notes |
|---|---|---|---|---|
| WP-01 Core types | T-1 | **done** | worker / hy4-flash-free | CI `46314668887` green. All types landed; 4 downstream literals fixed by propagation. |
| WP-02 Config | T-2 | **done** | worker / hy4-flash-free | CI `46318578111` green (workspace check). 4 config structs, 14 tests, `.env.example` + README section. |
| WP-03 Indexes | T-3 | **done** | worker / hy4-flash-free | CI `46319163858` green. 10 indexes; versioned stamp; dim checked before version. |

**Wave A exit:** `cargo check` green, legacy fixture parses, `ping`-level behaviour
unchanged, `ensure_indexes` creates all nine.

---

## Wave B — adapters (parallel)

| WP | Slices | Status | Owner | Notes |
|---|---|---|---|---|
| WP-04 Order & feed | O-1, O-2 | **done** | worker / hy4-flash-free | CI `46320170459` green. Order on node; fan-out preserved; `feed`; annotation read-free. 2 rounds (hit 40-step cap). |
| WP-05 Graph mutation | G-1, G-2 | **done** | worker / hy4 | CI `46322742364` green. `/cli` handlers for the new commands are WP-12. |
| WP-06a Artifacts store | A-1, A-2 | **done** | worker / hy4 | CI green. 3 compile fixes by main. Not wired into `build_cli` yet. |
| WP-06b Artifacts find | A-3 | **done** | worker / hy4 | CI `46327144764` green. Vector leg needs a caller-supplied embedding; text-only otherwise. Download route returns 404 until a real source is wired (WP-12). |
| WP-07 Decision gateway | D-1, D-2 | **done** | worker / hy4 | CI green. Gaps: no TOML registry, no `[route]` chain, single provider. |

---

## Wave C — capability (parallel)

| WP | Slices | Status | Owner | Notes |
|---|---|---|---|---|
| WP-09 Documents | O-3 | **done** | worker / hy4 (2 rounds) | CI `46324459647` green. Agent chunks; Engram stores. Daemon `/cli` handlers are WP-12. |
| WP-10 Domains | D-4, D-5 | **done** | worker / hy4 (2 rounds) | CI green. Pre-score filtering. Consolidation sweep landed as a follow-up. |
| WP-11a Decisions: ingest | D-6, D-7 | **done** | worker / hy4 + main | `test-all` green (`46339178656`). One batched call; dedupe non-destructive (C8). Degrades to the legacy path when no gateway is configured. |
| WP-11b Decisions: consolid. & recall | D-8 | **done** | worker / hy4 + main | `test-all` green (`46359491363`). Contradiction sign gate removed (decision first, prose only >0.7); mitosis `concept_split` over HDBSCAN clusters, names only for accepted children; `memory_keep` only in the ambiguous band; recall rerank replaced by N `relevant_i` + `answerable` in one call. Reranker crate kept for evals. |

---

## Wave D — interfaces (parallel)

| WP | Slices | Status | Owner | Notes |
|---|---|---|---|---|
| WP-08 Provider transport | D-3 | **done** | worker / hy4 | CI green. Trait in core, impls in the gateway. **Not wired into boot yet** — WP-13 does that. |
| WP-12 Surfaces | S-1, S-2 | **done** | worker / hy4 + main | `test-all` green (`46361595043`): 318 passed. `attach`/`find` now have `Cli` methods and a production `ArtifactRegistry` — it was constructed *only* in a test before, so register/find were implemented and unreachable. HTTP `/attach` + `/find`, MCP `engram_attach` + `engram_find`. `find` never embeds; an unconfigured registry errors rather than returning `[]`. **Gaps:** no shell commands; `content_base64` needs a base64 crate. |
| WP-13 Unix socket | S-3 | **done** | worker / hy4 | CI `46328194946` green. Daemon listens on the socket; **`try_daemon` still uses TCP** — client routing is WP-12/14. |

---

## Wave E — hardening (serial)

| WP | Slices | Status | Owner | Notes |
|---|---|---|---|---|
| WP-14 Telemetry & status | S-4 | **done** | worker / hy4 + main | `test-all` green (`46359491363`). Additive `status` payload (decisions/indexes/artifacts/transport + top-level `degraded`), `incr`/`gauge`/`snapshot`, `GatewayStatus`. `/health` untouched: DB-free, provider-free. **Gap:** the two legacy embedding/LLM reachability probes still block up to 8s each — cached state should replace them. |
| WP-15 Testing & gates | S-5 | **done** | worker / hy4 | **`test-all` green** (`46335989996`): 19 suites, ~250 tests. Found 3 real bugs on first execution. C9/C10/C11 not written (features absent); C7 `#[ignore]` (no query-count seam). |

---

## Post-WP fixes (found testing, not in any WP)

| Fix | State | Notes |
|---|---|---|
| Helix index creation is async | done | `ensure_indexes` returned on `accepted`, so every test raced its own index build and failures rotated between C1/C3/C5/C6 by CPU scheduling. Now polls `get_index_operation` until `succeeded`. Four successive lock designs were deleted as a consequence — `InMemory` mints a fresh identity per open, so per-test stores were always isolated. `test-all` `46359491363`. |
| WP-12 `attach`/`find` unreachable | done | `ArtifactRegistry` was constructed only in a test, so register/find existed and no surface could reach them. Now wired through `Cli`, `/cli`, HTTP mirror and MCP. `46361595043`: 318 passed. |
| Shell had no `feed`/`domain`/`attach`/`find` | done | All four existed in `Cli`, `/cli` and MCP but not in the terminal binary. `46371781481`: 339 passed. |
| CLI client ignored `MNEMOS_SOCKET` | done | `try_daemon` hardcoded `http://host:port`, so a socket-only daemon made every command print "daemon is not running". Reuses the gateway's unix transport; no second socket client. |

Still open from this pass:

| Gap | Why |
|---|---|
| `MNEMOS_DECISION_CONFIG` registry | the field is read and **never used**; only the env-only single-provider path works |
| `GET /v1/models` | not needed at runtime — it only discovers model aliases for config |
| `attach --bytes/--link-url/--link-path` | HTTP/MCP only, no shell flag |
| `consolidate --aggressive` | the client hardcodes `true` |
| Inbound `X-Engram-Instance` | not checked; the spec makes the socket path the identity authority, so this is by design |

---

## Refactors (not WPs, but they gate later work)

| Item | State |
|---|---|
| `mnemos-core` split | done — 223/156/57/28/18, all re-exported |
| `mnemos-artifacts` split | done — 6 files, max 444 |
| `mnemos-decision-gateway` split | done — 8 files, max 382 |
| `mnemos-cli` split | done — 18 files, max 414 |
| `mnemos-app` split | done — 16 files, max 476 |
| `mnemos-ingestion` split | done — 18 files, max 351 |
| `mnemos-retrieval` split | done — 17 files, max 489 |
| `mnemos-mcp-http` split | **pending** — WP-12/13 territory, 1138 lines |
| other >500 crates | **pending** — mitosis 822, telemetry 773, core/config 727, mcp-server 636, mcp-protocol 586, mcp-tools 542, contradiction 538 |

Rule: no file over 500 lines (`AGENTS.md`). `mnemos-retrieval/src/recall.rs` was split into
`recall.rs` (240) + `recall_stimulated.rs` (257) for WP-11b headroom.

**Every WP identified by the plan now has code, and `test-all` is green: 308 passed, 0
failed, 25 ignored** (`46359491363`). The remaining work is the debt tables above, not
feature gaps.

## Known defects to fix (found while writing the plan)

These were discovered reading the code, are not part of any WP's happy path, and each needs
a `BUG-nnn` before it is fixed.

| ID | Defect | Where | Owning WP |
|---|---|---|---|
| BUG-001 | `compress_engram` only sets `compression_level=1`; `episode_raw` is never rewritten. Renamed at the call site to "flagged for compaction review" so it stops claiming compression that never happens; real compression needs a summariser these crates do not own. | `mnemos-consolidation/src/lib.rs` | WP-11 (deferred) |
| BUG-002 | `contradictions_linked` was hardcoded `0` on the non-aggressive path. The literal is gone; the field is now absent rather than falsely zero. A real count belongs to `mnemos-contradiction`. | `mnemos-consolidation/src/lib.rs` | WP-11 (deferred) |
| BUG-003 | `recall`'s `type` and `since` params are accepted, documented, and ignored. | `mnemos-mcp-protocol/src/lib.rs:335-336` | WP-11 or WP-12 |
| BUG-004 | Fan-out siblings are dropped: every caller takes `.first()` of the neighbour list. | `mnemos-retrieval/src/lib.rs:1494,1509,1525` | WP-04 (this is the fix) |
| ~~BUG-005~~ | ~~Ingest writes unconditionally; no duplicate detection.~~ **Fixed by WP-11a** (`memory.dedupe`, C8 passes). | `mnemos-ingestion` | done |

BUG-004 and BUG-005 are fixed *by* their owning WP rather than as separate patches — they
are the reason those WPs exist. The file is still opened so the link is explicit.

---

## How to update this file

After a WP handoff:

1. Set that WP's `Status` to `review` (or `done` once acceptance passes).
2. Fill `Owner` with the agent/model that did it.
3. Put the one-line outcome in `Notes` — not a summary, the *result*: "all 9 indexes
   created; dim mismatch refuses to start".
4. If the WP raised a CR or found a bug, add it to the table above.
5. If a downstream WP is now unblocked, flip it from `blocked` to `todo`.

Do not rewrite the WP docs during the build. Handoff notes go in the WP's own
`## Handoff note` section, appended — never replacing the original plan.
