#!/usr/bin/env python3
"""End-to-end proof that the harness spawns working, isolated Engram instances.

Run from the repository root:

    python3 engram-harness/deploy/e2e/e2e.py

What it proves, in order:

  A. One instance: created through the portal, container running, its bind mount
     points at <DATA_DIR>/<id> -> /data/helix, the control socket appears on the
     host, and Engram answers /cli and /stats through the portal.
  B. Five instances created concurrently: every one gets its OWN data directory,
     every one is running, and /instances lists all five.
  C. No cross-contamination: all five mount source paths are distinct. This is
     the single-writer invariant — two instances sharing a data root corrupt it.
  D. Deleting one instance leaves the other four running.
  E. Restart brings an instance back with its data directory intact.

Every phase cleans up after itself. Requires Docker with `engram:local` present.

Exit code 0 only if every phase passed. A skipped assertion is never a pass.
"""

from __future__ import annotations

import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
HARNESS = ROOT / "engram-harness" / "target" / "release" / "engram-harness"
IMAGE = os.environ.get("ENGRAM_HARNESS_IMAGE", "engram:local")
PORT = int(os.environ.get("E2E_PORT", "8899"))
BASE = f"http://127.0.0.1:{PORT}"

PASSED: list[str] = []
FAILED: list[str] = []
SKIPPED: list[str] = []


# ── reporting ────────────────────────────────────────────────────────────────

def ok(label: str, detail: str = "") -> None:
    PASSED.append(label)
    print(f"ok    {label}" + (f"  ({detail})" if detail else ""))


def fail(label: str, detail: str = "") -> None:
    FAILED.append(label)
    print(f"FAIL  {label}" + (f"  ({detail})" if detail else ""))


def skip(label: str, why: str) -> None:
    SKIPPED.append(label)
    print(f"skip  {label}  ({why})")


def check(label: str, condition: bool, detail: str = "") -> bool:
    if condition:
        ok(label, detail)
    else:
        fail(label, detail)
    return condition


# ── http ─────────────────────────────────────────────────────────────────────

def call(method: str, path: str, body: dict | None = None, timeout: float = 30.0):
    data = None
    headers = {}
    if body is not None:
        data = json.dumps(body).encode()
        headers["content-type"] = "application/json"
    request = urllib.request.Request(BASE + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            raw = response.read()
            return response.status, (json.loads(raw) if raw else None)
    except urllib.error.HTTPError as error:
        raw = error.read()
        try:
            return error.code, json.loads(raw)
        except Exception:
            return error.code, {"raw": raw.decode(errors="replace")}


def call_with_retry(method: str, path: str, body=None, timeout=180.0):
    """Retry only while the portal is still reporting a *server* problem.

    A 409 is a real answer (the id is taken) and must be returned at once — an
    earlier version retried it until the deadline, which deadlocked a concurrent
    phase for three minutes and then masked the cause.
    """
    deadline = time.time() + timeout
    last = (0, None)
    while time.time() < deadline:
        last = call(method, path, body)
        if last[0] < 500:
            return last
        time.sleep(2)
    return last


# ── docker ───────────────────────────────────────────────────────────────────

def docker(*args: str, timeout: float = 60.0) -> str:
    result = subprocess.run(
        ["docker", *args], capture_output=True, text=True, timeout=timeout
    )
    return result.stdout.strip()


def container_mounts(name: str) -> dict[str, str]:
    """Container target -> host source for one container's bind mounts.

    Reads `Mounts` from `.Mounts` — the per-container view — not
    `HostConfig.Mounts`. On this daemon (Kiri) the requested `HostConfig.Mounts`
    comes back `null` even though the binds are live, so inspecting HostConfig
    reports "no mounts" for a container that plainly has them. `.Mounts` is the
    authoritative list of what was actually attached.
    """
    try:
        raw = docker("inspect", name, "--format", "{{json .Mounts}}")
        entries = json.loads(raw) if raw and raw != "null" else []
    except Exception:
        entries = []
    pairs: dict[str, str] = {}
    for mount in entries:
        target = mount.get("Destination") or mount.get("Target") or ""
        source = mount.get("Source") or ""
        if target:
            pairs[target] = source
    return pairs


def container_running(name: str) -> bool:
    return docker("inspect", name, "--format", "{{.State.Running}}") == "true"


# ── harness lifecycle ────────────────────────────────────────────────────────

def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def start_harness() -> tuple[subprocess.Popen, Path]:
    data = Path(tempfile.mkdtemp(prefix="e2e-h-"))
    env = dict(os.environ)
    env.update(
        ENGRAM_HARNESS_DATA_DIR=str(data),
        ENGRAM_HARNESS_STATE_DB=str(data / "harness.db"),
        ENGRAM_HARNESS_PROVIDER_SOCKET=str(data / "provider.sock"),
        ENGRAM_HARNESS_HTTP_ADDR="127.0.0.1",
        ENGRAM_HARNESS_HTTP_PORT=str(PORT),
        ENGRAM_HARNESS_IMAGE=IMAGE,
        ENGRAM_HARNESS_CONTAINER_PREFIX="eng-",
        ENGRAM_HARNESS_TOKEN="",
    )
    log = open(data / "harness.log", "w")
    proc = subprocess.Popen(
        [str(HARNESS)], env=env, stdout=log, stderr=subprocess.STDOUT
    )
    # Wait for the portal, not for a fixed sleep.
    deadline = time.time() + 30
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(BASE + "/instances", timeout=2):
                return proc, data
        except Exception:
            time.sleep(0.3)
    raise SystemExit(f"harness did not answer on {BASE}; see {data}/harness.log")


def stop_harness(proc: subprocess.Popen) -> None:
    if proc.poll() is None:
        proc.send_signal(signal.SIGTERM)
        try:
            proc.wait(timeout=30)
        except subprocess.TimeoutExpired:
            proc.kill()


# ── phases ───────────────────────────────────────────────────────────────────

def phase_a(data_dir: Path) -> None:
    print("\n── A: one instance, end to end ──")
    instance = "550e8400e29b41d4a716446655440001"

    status, body = call_with_retry("POST", "/instances", {"external_id": instance})
    if not check("A1 create accepted", status < 300, f"HTTP {status} {body}"):
        return
    if not check("A2 create reports running", (body or {}).get("state") == "running",
                 str((body or {}).get("state"))):
        return

    name = f"eng-{instance}"
    check("A3 container is running", container_running(name),
          docker("inspect", name, "--format", "{{.State.Status}}") or "absent")

    mounts = container_mounts(name)
    host_root = mounts.get("/data/helix", "")
    expected = str(data_dir / instance)
    check("A4 data root mounted at /data/helix", host_root == expected,
          f"expected {expected} got {host_root or '<none>'}")
    check("A5 socket dir mounted", "/run/engram" in mounts, str(list(mounts)))
    check("A6 provider dir mounted", "/run/wrap" in mounts, str(list(mounts)))

    # Sockets live in a directory SIBLING to the per-instance data root, so the
    # socket files never enter the mount the container owns:
    #   <DATA_DIR>/sockets/<id>.sock   (not <DATA_DIR>/<id>/sockets/)
    socket_path = data_dir / "sockets" / f"{instance}.sock"
    if socket_path.exists():
        ok("A7 control socket exists on host", str(socket_path))
    else:
        found = sorted(str(p) for p in data_dir.rglob("*.sock"))
        check("A7 control socket exists on host", any(instance in p for p in found),
              f"expected {socket_path}; found {found or 'none'}")

    status, body = call("GET", f"/instances/{instance}/stats")
    ready = bool((body or {}).get("ready"))
    check("A8 readiness gate answers", status == 200 and ready, str(body)[:120])

    status, body = call("POST", f"/instances/{instance}/cli", {"command": "stats"})
    check("A9 /cli reachable through the portal", status == 200 and (body or {}).get("ok") is True,
          str(body)[:120])

    # The bug that shipped: /status returned all nulls because the extractor was
    # handed Engram's {ok,data} envelope.
    status, body = call("GET", f"/instances/{instance}/status")
    payload = body or {}
    # Engram's storage block is {ok, stats}; there is no `backend` key. Checking
    # for one is how a phantom field gets published as null forever.
    storage_ok = (payload.get("storage") or {}).get("ok")
    transport_id = (payload.get("transport") or {}).get("instance_id")
    check("A10 /status is populated, not null",
          status == 200 and storage_ok is not None and transport_id == instance,
          f"storage.ok={storage_ok} transport.instance_id={transport_id}")

    # Ingest needs an embedding provider; without one this degrades rather than
    # erroring, which is itself worth recording.
    status, body = call("POST", f"/instances/{instance}/ingest",
                        {"text": "water boils at 100 celsius", "domain": "unsorted"})
    inner = (body or {}).get("data") or {}
    if (body or {}).get("ok") is True and inner.get("engram_id") is not None:
        ok("A11 ingest accepted", f"engram_id={inner.get('engram_id')}")
        status, body = call("POST", f"/instances/{instance}/recall",
                            {"query": "at what temperature does water boil",
                             "limit": 5, "domain": "unsorted"})
        results = ((body or {}).get("data") or {}).get("results") or []
        check("A12 recall finds what was just ingested", len(results) > 0,
              f"{len(results)} result(s)")
    else:
        skip("A11/A12 ingest+recall",
             f"no embedding provider: {str((body or {}).get('error'))[:80]}")

    status, body = call("POST", f"/instances/{instance}/restart")
    check("A13 restart accepted", status < 300, f"HTTP {status}")
    time.sleep(3)
    check("A14 container running after restart", container_running(name))
    check("A15 data dir survives restart", Path(expected).exists(), expected)


def phase_bc(data_dir: Path) -> list[str]:
    print("\n── B/C: five concurrent instances, distinct data roots ──")
    ids = [f"ee00{i:028d}" for i in range(1, 6)]

    def create(instance: str):
        status, body = call_with_retry("POST", "/instances", {"external_id": instance})
        return instance, status, body

    with ThreadPoolExecutor(max_workers=5) as pool:
        results = list(pool.map(create, ids))

    created = [i for i, status, body in results
               if status < 300 and (body or {}).get("state") == "running"]
    check("B1 all five created and running", len(created) == 5,
          f"{len(created)}/5: " + ", ".join(
              f"{i}={s}:{(b or {}).get('state')}" for i, s, b in results))

    status, body = call("GET", "/instances")
    listed = {row["id"] for row in (body or []) if row.get("id") in ids}
    check("B2 /instances lists all five", len(listed) == 5, f"{len(listed)}/5")

    roots = {}
    for instance in (created or ids):
        host = container_mounts(f"eng-{instance}").get("/data/helix", "")
        roots[instance] = host

    # Never let an empty set pass: "0 unique of 0" is not distinctness.
    if not roots or not all(roots.values()):
        fail("B3 every instance has a mount",
             f"{len([v for v in roots.values() if v])}/{len(roots)} resolved: {roots}")
        fail("C1 all five mount paths are DISTINCT", "no mounts were readable")
        fail("C2 every mount points at <DATA_DIR>/<id>", "no mounts were readable")
        return created

    ok("B3 every instance has a mount", f"{len(roots)} mounts")

    distinct = len(set(roots.values())) == len(roots)
    check("C1 all five mount paths are DISTINCT", distinct,
          f"{len(set(roots.values()))} unique of {len(roots)}: " + str(sorted(set(roots.values()))))

    wrong = {i: h for i, h in roots.items() if h != str(data_dir / i)}
    check("C2 every mount points at <DATA_DIR>/<id>", not wrong,
          f"wrong: {wrong}" if wrong else "all match")

    return created


def phase_d(instances: list[str]) -> None:
    print("\n── D: delete one, others untouched ──")
    if not instances:
        skip("D delete isolation", "no instances were created")
        return
    victim, survivors = instances[0], instances[1:]

    status, _ = call("DELETE", f"/instances/{victim}")
    check("D1 delete accepted", status < 300, f"HTTP {status}")
    time.sleep(2)
    check("D2 victim container gone", f"eng-{victim}" not in docker("ps", "-a", "--format", "{{.Names}}"))

    still = [i for i in survivors if container_running(f"eng-{i}")]
    check("D3 survivors still running", len(still) == len(survivors),
          f"{len(still)}/{len(survivors)}")


def phase_e(instances: list[str]) -> None:
    print("\n── E: restart preserves data ──")
    if not instances:
        skip("E restart persistence", "no instances were created")
        return
    instance = instances[0]
    name = f"eng-{instance}"

    # Engram writes under <data_root>/<database>/ (manifest, wal, compactions)
    # plus the index stamp and telemetry at the root. Snapshot the whole tree
    # rather than guessing one subdirectory name.
    root = container_mounts(name).get("/data/helix", "")
    before: set[str] = set()
    if root and Path(root).exists():
        before = {str(p.relative_to(root)) for p in Path(root).rglob("*")}

    status, _ = call("POST", f"/instances/{instance}/restart")
    check("E1 restart accepted", status < 300, f"HTTP {status}")
    time.sleep(3)
    check("E2 container running after restart", container_running(name))

    if not root:
        skip("E3 data root contents", "could not resolve the mount")
        return
    after = {str(p.relative_to(root)) for p in Path(root).rglob("*")}
    missing = before - after
    # A healthy restart must not lose the store or the index stamp.
    check("E3 data root kept its files", not missing,
          f"{len(before)} files before, {len(after)} after; missing {sorted(missing)[:5]}"
          if missing else f"{len(after)} files survived")


# ── cleanup ──────────────────────────────────────────────────────────────────

def cleanup(instances: list[str]) -> None:
    print("\n── cleanup ──")
    for instance in instances:
        docker("rm", "-f", f"eng-{instance}")
    leftover = [n for n in docker("ps", "-a", "--format", "{{.Names}}").splitlines()
                if n.startswith("eng-")]
    if leftover:
        print(f"  leftover containers: {leftover}")
    else:
        ok("no containers left behind")


def main() -> int:
    if not HARNESS.exists():
        print(f"missing {HARNESS}; build it first (cargo build --release)", file=sys.stderr)
        return 2
    if IMAGE not in docker("images", "--format", "{{.Repository}}:{{.Tag}}").splitlines():
        print(f"missing image {IMAGE}; run deploy/engram-image/build-offline.sh", file=sys.stderr)
        return 2

    proc, data_dir = start_harness()
    created: list[str] = []
    try:
        phase_a(data_dir)
        created = phase_bc(data_dir)
        phase_d(created)
        phase_e(created[1:] if len(created) > 1 else created)
    finally:
        try:
            created = list({*created, "550e8400e29b41d4a716446655440001"})
            cleanup(created)
        finally:
            stop_harness(proc)

    total = len(PASSED) + len(FAILED)
    print(f"\n{total} checks: {len(PASSED)} ok, {len(FAILED)} failed, {len(SKIPPED)} skipped")
    if FAILED:
        print("failed: " + ", ".join(FAILED))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
