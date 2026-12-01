# AGENTS.md — engram-harness

How to build and verify **this workspace**. It is a sibling of the Engram repo's `AGENTS.md`,
which does **not** apply here: different crate layout, different CI file, different release
target.

## Build: CI only

**Do not run any cargo command locally.** Not `check`, not `build`, not `test`, not `clippy`.
CI is the only place this workspace is verified. Local invocations waste minutes and repeatedly
delay actual implementation.

The only exception is the compilers' own error output when you are reading a file — read the
code, do not compile it.

**Why this matters more here than in Engram:** the harness depends on `bollard` and `turso`,
both of which pull large dependency trees. A cold local build is tens of minutes; a wasted CI
round is ~5.

## What CI runs

`.github/workflows/harness-ci.yml` at the **repository root**, not in this directory.

**On push / PR:** one gate — `cargo check --workspace --all-targets`, running with
`working-directory: engram-harness`.

**On dispatch:** exactly one command, chosen by `task`. Nothing else runs.

```sh
gh workflow run harness-ci.yml -f task=check                          # whole harness workspace
gh workflow run harness-ci.yml -f task=check -f crate=engram-harness-domain
gh workflow run harness-ci.yml -f task=test  -f crate=engram-harness-domain
gh workflow run harness-ci.yml -f task=test-all                      # every test here
gh workflow run harness-ci.yml -f task=clippy
gh workflow run harness-ci.yml -f task=release                       # builds engram-harness-app
```

`task=test` requires `crate`. That is deliberate: the workspace suite is too slow for a
one-crate change. `task=test-all` is the only command that actually **executes** code rather
than compiling it, so use it after touching anything behavioural.

### Reading a CI result

```sh
gh run list --workflow=harness-ci.yml --limit 3
gh run watch <id> --exit-status          # blocks, reports on completion
gh run view <id> --log | grep -E "^error|test result"
```

Do not start another run while one is in flight on the same ref — the concurrency group
(`harness-ci-<ref>`) cancels the older one.

### Why the harness has its own workflow

`engram-harness/` has its own `[workspace]` in `Cargo.toml`. Cargo stops at the nearest
workspace manifest, so the root `ci.yml`'s `cargo check --workspace` **does not reach this
code**. Without `harness-ci.yml` the harness would be untested while every root check stayed
green.

Verified, not assumed: a root `cargo check --workspace` run from the repo root lists only
`mnemos-*` crates.

## Prerequisites for a real run

The harness spawns containers, so `task=test-all` needs a Docker daemon. Checks that need one
carry `#[ignore]` and are **not** part of `test-all` by default. The WP-H07 harness uses a fake
`docker` script on `PATH` for the default run, so CI needs no daemon and no root.

## Code layout: 500 lines max per file

No file may exceed **500 lines**. If it does, split it by concern in the same change. A single
`lib.rs` holding everything defeats module boundaries and makes review impossible.

```text
src/lib.rs          re-exports + `mod` declarations only (target < 80 lines)
src/<concern>.rs    one concern per file
src/<concern>/…     sub-modules when a concern needs its own split
```

Precedent from the workspace this plan was copied from: the largest file in
`edu-harness/eduh-store-turso` is 399 lines, and they split a 395-line `convert.rs` into five
files the moment it crossed the line.

## Subagents

Subagents do not read this file reliably. Repeat the rule in every delegation prompt:

> Do not build. Do not run cargo. Report the files you changed and which crates they belong to.

| Agent | Model | Can |
|---|---|---|
| `worker` | `opencode/hy4-flash-free` | edit + read; **no shell** |
| `scout` | `opencode/hy4-flash-free` | read only; **no shell** |

`shell: deny` is enforcement, not a request — they cannot run cargo even if they try.

**Subagents write, main verifies.** The sequence: fan out → wait for all reports → one CI check
→ route each failure to the single agent that owns the file → repeat until green.

## Adding a crate

1. Add it to `members` in `engram-harness/Cargo.toml`.
2. Add it to `[workspace.dependencies]`.
3. Use `version.workspace`, `edition.workspace`, `license.workspace`.
4. Add `[lints] workspace = true`.
5. Add a `WP-H<nn>.md` **before** the code, not after.

## Linker

The repo-root `.cargo/config.toml` pins `linker = "clang"` with `-fuse-ld=wild`, and cargo
finds it from `engram-harness/` because it searches ancestors. CI installs both. If you ever do
need a real local build, both must be on PATH:

- `clang` — the driver (apt package `clang`)
- `wild` **and** `ld.wild` — install the prebuilt release tarball into `~/.cargo/bin`; no sudo
  needed. Do **not** use `cargo install wild-linker` (compiles from source, needs a working
  linker to do it).

`rust-lld` ships with every toolchain and looks like a substitute, but it links glibc without
gcc's implicit flags and the binaries segfault. Not an option.

## Before claiming done

- [ ] CI `task=check` green for the crates the change touched
- [ ] CI `task=test-all` green if the change was behavioural
- [ ] `deploy/.env.example` updated for any new env var
- [ ] no file over 500 lines that the change pushed across the limit
- [ ] `.gitignore` still excludes `target/`, `deploy/bin/`, `deploy/.env`, `harness.db*`,
      `*.sock`, `instances/`

## Docs

The plan is `engram-harness/docs/`. Start at `docs/README.md`, then `docs/BUILD-ORDER.md` and
`docs/impl/README.md`. Your own `WP-H*.md` is the only WP doc you need.
