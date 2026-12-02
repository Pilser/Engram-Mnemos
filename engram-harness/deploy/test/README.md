# engram-harness/deploy/test — the verification runner

This directory holds **no scripts and no shim**. The runner is the
`engram-harness-testkit` binary in the harness workspace. It drives the real
Docker daemon through `engram_harness_docker::Docker::connect` (which honours
`DOCKER_HOST` and `/var/run/docker.sock`); it never shells out to `docker` and
there is no fake `docker` on `PATH`.

## Run it

From the repository root, with the release binary the build produces:

```sh
engram-harness/target/release/engram-harness-testkit
```

With a live harness whose portal you want check 8 to drive:

```sh
engram-harness/target/release/engram-harness-testkit \
  --portal http://127.0.0.1:8787
```

Other flags:

```sh
engram-harness/target/release/engram-harness-testkit --help
engram-harness/target/release/engram-harness-testkit --json
engram-harness/target/release/engram-harness-testkit --break i-5
```

`--json` prints one report object instead of lines. `--break <name>` plants a
wrong expectation in **one** check so you can watch that check go red with the
real observation printed next to it; every name in `i-1` … `i-10` is accepted.
A check that passes under `--break` is not testing anything.

Exit codes: `0` every required check ran and passed; `1` a check failed or a
required check did not run; `2` usage error. A `SKIP` is never counted as a pass
— the summary prints `ran`, `skipped`, `failed`, and the exit code separately.

## Tier split

**Tier 1 — runs on this host today.** Real Docker or pure in-process code; a
`SKIP` on one of these is a failure:

| Check | What it proves | Subject |
|---|---|---|
| `i-1` / I-1 | dashed UUID → `422 invalid_instance_id`, supervisor never called | in-process portal + recording supervisor |
| `i-2` / I-2 | one id derives one container name on every path | pure domain code |
| `i-3` / I-3 | duplicate create → `409 instance_exists`, live row unchanged | real daemon + real registry |
| `i-4` / I-4 | second create on a live data root is refused | real daemon |
| `i-5` / I-5 | boot death → `Died{exit_code: Some(7)}`, not `Timeout` | real `ubuntu:24.04` container running `sh -c exit 7` |
| `i-6` / I-6 | no `*_API_KEY` has a value in a real container; the proxy injects its key outbound | real container + real proxy over a unix socket |
| `i-7` / I-7 | a refusing socket is `up:false` with a reason, never `up:true` | in-process portal liveness (the socket is genuinely absent) |
| `i-9` / I-9 | graceful shutdown leaves no container running and no socket | real `boot` + `Runtime::stop` with two live containers |
| `i-10` / I-10 | a planted failing check makes the runner exit non-zero | the runner's own report machinery |

`i-7` deliberately does **not** need an Engram image: the invariant it proves is
the *absence* of a listener. Standing up a live Engram there would make the check
unable to prove the very refusal it exists to catch.

**Tier 2 — needs a live harness and a real Engram image.** A `SKIP` is reported,
counted separately, and does not fail the run:

| Check | What it proves | Requirements |
|---|---|---|
| `i-8` / I-8 | `/status` is rebuilt to exactly the five published keys; `/cli` is relayed verbatim | `--portal <url>` pointing at a harness with a running instance, and the Engram image present locally |

`i-8` reuses an existing instance from `GET /instances`, or creates one through
the portal if the registry is empty. When the harness is local and
`ENGRAM_HARNESS_DATA_DIR` is set, the `/cli` bytes through the portal are also
compared byte-for-byte against the container's own control socket. Without that
comparison the check still asserts the rebuilt/verbatim key-shape split and says
so in its evidence line — it never claims the stronger measurement it did not
make.

## Images

Two images matter, both local (this host has no registry access):

* `ubuntu:24.04` — payload-free containers for checks 3, 4, 5, 6 and 9. Override
  with `ENGRAM_HARNESS_TEST_IMAGE`.
* `engram:local` — the Tier-2 image, built offline by
  `engram-harness/deploy/engram-image/build-offline.sh`. Override with
  `ENGRAM_HARNESS_IMAGE`. The runner probes it with `docker image inspect`; if it
  is absent, check 8 reports `SKIP` with that reason. In the image the Engram
  process listens on `/cli` and `/health`; passing `MNEMOS_TCP_ENABLED=1` to a
  smoke-test container exposes the same surface on `:4545`. Neither check 8 nor
  the harness requires the TCP listener — the harness uses the mounted Unix
  socket.

## Cleanup

Every container the run creates is recorded on a ledger and force-removed at the
end, on both the success and the failure path. A container that cannot be removed
fails the run (`cleanup left N container(s)`), because a leak breaks the next run.
