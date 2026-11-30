# AGENTS.md

How to build and verify this repo.

## Build: CI only

**Do not run any cargo command locally.** Not `check`, not `build`, not `test`, not `clippy`.
CI is the only place the tree is verified. Local invocations waste minutes and have
repeatedly delayed actual implementation.

The only exception is the compilers' own error output when you are reading a file — read the
code, do not compile it.

## What CI runs

`.github/workflows/ci.yml`.

**On push / PR:** one gate — `cargo check --workspace --all-targets`.

**On dispatch:** exactly one command, chosen by `task`. Nothing else runs.

```sh
gh workflow run ci.yml -f task=check                      # whole workspace
gh workflow run ci.yml -f task=check   -f crate=mnemos-core
gh workflow run ci.yml -f task=test    -f crate=mnemos-core
gh workflow run ci.yml -f task=test-all           # every test in the workspace
gh workflow run ci.yml -f task=clippy
gh workflow run ci.yml -f task=release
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

Do not start another run while one is in flight on the same ref — the concurrency group
cancels the older one.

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

1. Add it to `members` in the root `Cargo.toml`.
2. Add it to `[workspace.dependencies]`.
3. Use `version.workspace`, `edition.workspace`, `license.workspace`.
4. Add `[lints] workspace = true`.

## Linker

`.cargo/config.toml` pins `linker = "clang"` with `-fuse-ld=wild`. CI installs both. If you
ever do need a real local build, both must be on PATH:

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

- [ ] CI `task=check` green on the commit
- [ ] CI `task=test` green for each crate the change touched
- [ ] `.env.example` updated for any new env var

Subagent: report files changed + owning crates. Do not tick these boxes.

## Docs

Behaviour and design live in `docs/`. The build plan is `docs/plan/impl/` — `impl/README.md`
for the wave map, `impl/STATUS.md` for what is actually done. Your own `WP-*.md` is the only
WP doc you need.
