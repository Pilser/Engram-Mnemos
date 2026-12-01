# AGENTS.md

How to build and verify this repo.

## Two workspaces, one repo

This repository holds **two independent cargo workspaces** and **one git history**. Read this
before anything else, because most rules below apply to both and a few are per-workspace.

| Workspace | Root | Crates | CI file |
|---|---|---|---|
| **Engram** | `/` (`Cargo.toml`) | `crates/mnemos-*` | `.github/workflows/ci.yml` |
| **Engram Harness** | `engram-harness/` (`engram-harness/Cargo.toml`) | `crates/engram-harness-*` | `.github/workflows/harness-ci.yml` |

```text
Engram-Mnemos/                    ← one git repo, one history
├── Cargo.toml                    ← workspace 1 (Engram)
├── crates/mnemos-*/              ←    its crates
├── engram-harness/
│   ├── Cargo.toml                ← workspace 2 (Harness)
│   ├── AGENTS.md                 ←    its own, more specific build rules
│   ├── crates/engram-harness-*/
│   ├── deploy/
│   └── docs/
└── .github/workflows/            ← ci.yml + harness-ci.yml
```

**Cargo stops at the nearest workspace manifest.** A root `cargo check --workspace` builds
Engram only; it does **not** descend into `engram-harness/`. That is why there are two CI
workflows, and why a green root check says nothing about the harness.

> **Current state:** the harness workspace exists and `WP-H01` (domain) has landed.
> `harness-ci.yml` compiles it on every push that touches `engram-harness/**`.

### What applies to both

Everything below — CI-only builds, subagent rules, the 500-line limit, the linker pin, the
before-done checklist. The rules are shared; only the commands and file paths differ.

### What is per-workspace

| | Engram | Harness |
|---|---|---|
| Change a crate | root `Cargo.toml` | `engram-harness/Cargo.toml` |
| Dispatch CI | `gh workflow run ci.yml` | `gh workflow run harness-ci.yml` |
| Release target | `-p mnemos-app` → `target/release/engram` | `-p engram-harness-app` → `engram-harness/target/release/engram-harness` |
| Local rules file | this file | `engram-harness/AGENTS.md` (read it when working there) |

`engram-harness/` is tracked in this repo by explicit `.gitignore` whitelist entries.
`target/`, `deploy/bin/`, `deploy/.env`, `harness.db*`, `*.sock`, and `instances/` are excluded.

A change that touches both workspaces needs **both** diagrams/tables updated — the two are
independent binaries and neither may assume the other's version.

## Build: CI only

**Do not run any cargo command locally.** Not `check`, not `build`, not `test`, not `clippy`.
CI is the only place the tree is verified. Local invocations waste minutes and have
repeatedly delayed actual implementation.

The only exception is the compilers' own error output when you are reading a file — read the
code, do not compile it.

## What CI runs

Two workflows, one per workspace. Neither runs the other's tests.

| Workflow | Workspace | Gate on push / PR |
|---|---|---|
| `.github/workflows/ci.yml` | Engram | `cargo check --workspace --all-targets` |
| `.github/workflows/harness-ci.yml` | Harness | same command, `working-directory: engram-harness` |

`harness-ci.yml` is path-filtered to `engram-harness/**`, `rust-toolchain.toml`, and itself, so
an Engram-only push does not rebuild it.

**On push / PR:** one gate — `cargo check --workspace --all-targets`.

**On dispatch:** exactly one command, chosen by `task`. Nothing else runs.

```sh
# Engram
gh workflow run ci.yml -f task=check                      # whole workspace
gh workflow run ci.yml -f task=check   -f crate=mnemos-core
gh workflow run ci.yml -f task=test    -f crate=mnemos-core
gh workflow run ci.yml -f task=test-all           # every test in the workspace
gh workflow run ci.yml -f task=clippy
gh workflow run ci.yml -f task=release

# Harness — identical task names, different crate names
gh workflow run harness-ci.yml -f task=check
gh workflow run harness-ci.yml -f task=check -f crate=engram-harness-domain
gh workflow run harness-ci.yml -f task=test  -f crate=engram-harness-domain
gh workflow run harness-ci.yml -f task=test-all
gh workflow run harness-ci.yml -f task=clippy
gh workflow run harness-ci.yml -f task=release
```

`task=test` requires `crate`. That is deliberate: the workspace suite is too slow to run
for a one-crate change. `task=test-all` runs everything — it is the only command that
actually **executes** code rather than compiling it, so use it after touching anything
behavioural.

## Reading a CI result

```sh
gh run list --workflow=ci.yml --limit 3
gh run watch <id> --exit-status          # blocks, reports on completion
gh run view <id> --log | grep -E "^error|test result"
```

Swap `ci.yml` for `harness-ci.yml` for the harness workspace. The two share a `concurrency`
group per ref (`harness-ci-<ref>` for the harness), so do not start another run of the *same*
workflow while one is in flight — it cancels the older one. The two workflows do not cancel
each other.

## Subagents

Subagents do not read this file reliably. Repeat the rule in every delegation prompt:

> Do not build. Do not run cargo. Report the files you changed and which crates they belong to.

Roster in `.opencode/agents/`:

| Agent | Model | Can |
|---|---|---|
| `worker` | `opencode/hy4-flash-free` | edit + read; **no shell** |
| `scout` | `opencode/hy4-flash-free` | read only; **no shell** |

`shell: deny` is enforcement, not a request — they cannot run cargo even if they try.

**Subagents write, main verifies.** Never let two subagents build at once: they share one
`target/` and one machine, so concurrent cargo blocks on the lock and the errors cannot be
attributed to a single change.

### Sequence

1. **Fan out.** Task + the no-build rule.
2. **Wait for all reports.** Assume nothing compiles.
3. **Push and dispatch one CI check.** Not a local check. CI is the verdict.
4. **Route the failure.** Map each error to a file, then to the one subagent that owns it.
   Send the exact error text and `file:line`. Do not broadcast — three agents editing one
   file is worse than the original bug.
5. **Repeat 3–4** until green. One owner per fix round.

If a subagent's change breaks a crate it never opened, assign the fix to whoever owns the
broken crate and say which change caused it.

## Code layout: 500 lines max per file

No file may exceed **500 lines**. If it does, split it by concern. A single `lib.rs` holding
everything is not acceptable — it defeats module boundaries and makes review impossible.

Structure a crate like this once it grows:

```text
src/lib.rs          re-exports + `mod` declarations only (target < 80 lines)
src/<concern>.rs    one concern per file: types, queries, validation, the main type
src/<concern>/…     sub-modules when a concern needs its own split
```

For a crate with DB queries, keep `#[query]` fns in their own module — they are mechanical and
swamp everything else if inline.

When a file crosses 500 lines while you are editing it, split it in the same change. Do not
defer it: the next agent will add to the biggest file, because that is where it already is.

## Adding a crate

A crate belongs to exactly one workspace. Add it to that workspace's manifest only.

1. Add it to `members` in the root `Cargo.toml` (**Engram**) or
   `engram-harness/Cargo.toml` (**Harness**) — never both.
2. Add it to that workspace's `[workspace.dependencies]`.
3. Use `version.workspace`, `edition.workspace`, `license.workspace`.
4. Add `[lints] workspace = true`.

A harness crate must **not** depend on a `mnemos-*` crate: the two workspaces build
independently, and Engram must never be a build prerequisite for the harness. The coupling is
the socket and the env contract, not the crate graph.

## Linker

`.cargo/config.toml` at the **repo root** pins `linker = "clang"` with `-fuse-ld=wild`. It
applies to both workspaces: cargo searches ancestor directories, so a build inside
`engram-harness/` finds the same config. CI installs both. If you ever do need a real local
build, both must be on PATH:

- `clang` — the driver (apt package `clang`)
- `wild` **and** `ld.wild` — install the prebuilt release tarball into `~/.cargo/bin`; no
  sudo needed. Do **not** use `cargo install wild-linker` (compiles from source, needs a
  working linker to do it).

`rust-lld` ships with every toolchain and looks like a substitute, but it links glibc
without gcc's implicit flags and the binaries segfault. Not an option.

## Verifying SDK/API shapes

Do not guess. Read the local reference clones:

- `__vendors/helix-db/` — HelixDB SDK source (traversal, index, batch, mutation).
- `__vendors/typesafe-docs/` — TypeSafe OpenAPI spec and docs.
- `__vendors/typesafe-skills/` — TypeSafe integration guidance.

Git-ignored.

### Compile traps that keep recurring

Each of these has cost at least one CI round. Check for them before handing off.

**`#[query]` rewrites every parameter to `Expr`.**

```rust
// The macro emits: let #ident = ::helix_db::Expr::param("ident");
```

So inside a query body:
- a label cannot be a parameter — one `#[query]` fn per label
- `EdgeRef::id(u64)` cannot take a parameter — use `EdgeRef::param("id")`
- a literal sharing a `vec!` with a parameter needs wrapping: `("n", Expr::val(0_i64))`

**`.expect_err()` requires `Debug` on the Ok type.** Fails for `Box<dyn Trait>`, and for any
struct holding a socket, a mutex guard or another non-`Debug` field. Use `match`:

```rust
let v = match f() { Ok(_) => panic!("expected error"), Err(e) => e };
```

**A crate-local `Result` alias shadows `std::result::Result`.**

```rust
pub type Result<T> = std::result::Result<T, MyError>;
```

Then `Result<Value, OtherError>` silently means `MyError` with two args. Fully qualify:
`std::result::Result<Value, OtherError>`.

**`.sum()` and `.collect()` often need a target type** when the source is a map/iterator
chain inside an assertion. Annotate the binding or use a typed helper closure.

**`impl Into<String>` parameters are not `&str`.** Convert once at the top:
`let key = key.into();`

**`"..."` inside a `\`-continued string literal parses as a range operator.** In `usage()`
strings use `STR` / `TEXT` / `SLUG` placeholders. `<text...>` is safe; `"..."` and `[x ...]`
are not.

### Runtime traps that keep recurring

**Helix index creation is asynchronous — `accepted` is not `created`.**

`create_index_if_not_exists` returns `{"kind":"accepted","operation_id":…}` and the index is
**not queryable** until a background lifecycle worker finishes building it. A caller that
treats `accepted` as ready races the build and fails with
`index_not_found: missing Node vector index` — intermittently, because the loser is decided
by CPU scheduling. That is what rotating invariant failures look like.

`ensure_indexes` already waits for activation (poll `get_index_operation` until
`succeeded`); do not re-introduce a "just return after send" path. `existing_operation`
means the same thing as `accepted` here: a build is in flight, not finished.

Only `already_active` means the index is usable now.

**A flaky test failing on a shared engine is not proof of a shared registry.** Before
adding a mutex, a `static`, or a per-binary shared handle, check whether the resource is
actually process-global. `HelixDbSource::InMemory` calls `ProcessLocalDatabaseToken::new`,
which mints a fresh UUID **and** a fresh object store per open — the SDK asserts two
same-name tokens do not alias. Per-test stores are isolated by construction. An earlier
round added four successive lock designs to "fix" this and none of them was the bug.

When a test failure rotates between tests, suspect an unmet *completion* contract before
suspecting concurrency. Read the upstream contract tests: they show the intended wait.


## Before claiming done

Main agent:

- [ ] CI `task=check` green on the commit — **the workflow for the workspaces you touched**
      (`ci.yml` for Engram, `harness-ci.yml` for the harness; both, if the change spans them)
- [ ] CI `task=test` green for each crate the change touched
- [ ] `.env.example` updated for any new env var — `deploy/.env.example` for Engram,
      `engram-harness/deploy/.env.example` for the harness
- [ ] a change that touches both workspaces has both CI runs green, not just one

Subagent: report files changed + owning crates. Do not tick these boxes.

## Docs

Behaviour and design live in `docs/`. The build plan is `docs/plan/impl/` — `impl/README.md`
for the wave map, `impl/STATUS.md` for what is actually done. Your own `WP-*.md` is the only
WP doc you need.

The harness plan is separate and lives inside its workspace, not under `docs/`:

```text
engram-harness/docs/README.md              what the harness is, and is not
engram-harness/docs/BUILD-ORDER.md         waves, agent slots, stop conditions
engram-harness/docs/contracts/*.md         external id, data root, env split, portal API
engram-harness/docs/impl/README.md         WP map (WP-H01 … WP-H07) and invariants I-1…I-10
engram-harness/docs/impl/STATUS.md         live ledger
```

`docs/plan/wrapper/` is the **vision** the harness plan supersedes. It is kept for history; do
not implement from it.
