# AGENTS.md

How to build and verify this repo.

## Build: CI only

Do not run `cargo build`, `cargo test`, or `cargo clippy` locally. CI is the source of
truth; local builds just waste time.

`cargo check` is fine while editing for fast feedback.

If `cargo check` fails with `linker clang not found`, this machine lacks the `clang` +
`wild` that `.cargo/config.toml` pins. Override per-invocation; do not edit the config:

```sh
RUSTFLAGS="" CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=gcc cargo check -p <crate>
```

To fix it properly instead of working around it (needs sudo):

```sh
sudo apt install clang          # the driver the config names
cargo install wild-linker       # the linker; must be on PATH as wild + ld.wild
```

`rust-lld` ships with every toolchain and looks like an alternative, but it links against
glibc without gcc's implicit flags and the resulting binaries segfault. Do not use it.

## What CI runs

`.github/workflows/ci.yml`:

| Gate | Trigger | Command |
|---|---|---|
| check | every push / PR | `cargo check --workspace --all-targets` |
| test | dispatch, one crate | `cargo test -p <crate> --lib` |
| test | dispatch, `test_all` | `cargo test --workspace --lib` |
| clippy | dispatch, `run_clippy` | `cargo clippy --workspace --all-targets -- -D warnings` |
| release | dispatch, `build_release` | `cargo build -p mnemos-app --release` |

```sh
gh workflow run ci.yml -f test_crate=mnemos-ingestion
gh workflow run ci.yml -f build_release=true
```

Tests only run per-crate on demand. The workspace suite is too slow to gate pushes — do not
re-enable it.

`--lib` only. Integration targets (`tests/*.rs`) need a real DB and are not wired in yet.

## Subagents

Subagents inherit this file, but do not assume they read it. Main must repeat the rule in
every delegation prompt:

> Do not build. Do not run `cargo check`, `cargo build`, `cargo test`, or `cargo clippy`.
> Report the files you changed and which crates they belong to.

Roster lives in `.opencode/agents/`:

| Agent | Model | Can |
|---|---|---|
| `worker` | `opencode/hy4-flash-free` | edit + read; **no shell** |
| `scout` | `opencode/hy4-flash-free` | read only; **no shell** |

`shell: deny` is the enforcement — they cannot run cargo even if they try. Delegation:

```text
Use the worker subagent to implement 03-order-and-feed.md step B.
Use the scout subagent to find every caller of get_concept_by_name.
```

Parallel subagents share one `target/` directory and one machine. Concurrent cargo
invocations block on the target lock, burn CPU twice, and produce error output that cannot
be attributed to a single change. So: **subagents write, main builds.**

### Sequence

1. **Fan out.** Give each subagent its task plus the no-build rule above.
2. **Wait for all reports.** Assume nothing compiles — no subagent verified anything.
3. **Check serially, one crate at a time.** Never two checks at once.
   ```sh
   cargo check -p <crate>
   ```
   Start with the crates a subagent touched, in dependency order.
4. **Push and read CI.** `check` is the verdict; local checks only shorten the loop.
5. **Route the failure.** Map each error to a file, then to the subagent that owns it. Send
   a follow-up to **that one subagent only**, with the exact error text and `file:line`.
6. **Repeat 3–5** until green. One owner per fix round — do not broadcast a failure to
   everyone, or three agents will edit the same file.

### When a subagent's change breaks another crate

Do not ask the original subagent to fix a crate it never opened. Assign the fix to whoever
owns the broken crate, and tell it which change caused it.

## Adding a crate

1. Add it to `members` in the root `Cargo.toml`.
2. Add it to `[workspace.dependencies]`.
3. Use `version.workspace = true`, `edition.workspace = true`, `license.workspace = true`.
4. Add `[lints] workspace = true`.
5. Add the crate to the test dispatch if it has tests.

## Verifying SDK/API shapes

Do not guess. Check the local reference clones first:

- `__vendors/helix-db/` — HelixDB SDK source (traversal, index, batch APIs).
- `__vendors/typesafe-docs/` — TypeSafe OpenAPI spec + docs.
- `__vendors/typesafe-skills/` — TypeSafe integration guidance.

These are git-ignored.

## Before claiming done

Main agent:

- [ ] `cargo check --workspace --all-targets` passes
- [ ] the targeted CI test passes (`-f test_crate=<crate>`)
- [ ] `.env.example` updated for any new env var

Subagent: report files changed + owning crates. Do not tick these boxes — main verifies.

## Docs

Behaviour and design live in `docs/`. The build plan is `docs/plan/impl/` — read
`impl/README.md` for the wave map and `impl/STATUS.md` for what is actually done. Your own
`WP-*.md` is the only WP doc you need.
