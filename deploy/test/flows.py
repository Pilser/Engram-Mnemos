"""The memory flow: ingest → recall → reward → find.

These are the checks that catch a provider wiring mistake. If ingest succeeds but
recall returns nothing, the embedding leg is silently broken; if recall works but
reward fails, the learning path is broken. Each step names what it proves.
"""

from __future__ import annotations

import uuid

from .client import EngramClient
from .report import Report, pick_engram_id, unwrap


def check_health(client: EngramClient, report: Report) -> None:
    report.section("1. liveness")
    status, body = client.request("GET", "/health")
    report.response("GET /health", status, body)
    report.info("note", "must not touch the DB or a provider; a slow probe here causes restart storms")


def check_status(client: EngramClient, report: Report) -> None:
    report.section("2. status payload")
    status, body = client.request("GET", "/status")
    if not report.response("GET /status", status, body):
        return
    payload = unwrap(body) or {}
    for key in ("storage", "learning", "embedding", "llm", "decisions", "transport"):
        report.check(f"status has {key!r}", isinstance(payload, dict) and key in payload)
    decisions = (payload or {}).get("decisions") or {}
    report.info(
        "decisions",
        f"enabled={decisions.get('enabled')} degraded={decisions.get('degraded')} "
        f"transport={decisions.get('transport')} cache_hits={decisions.get('cache_hits')}",
    )
    if decisions.get("enabled") is False:
        report.info("hint", f"reason: {decisions.get('reason') or decisions.get('note')}")


def check_setup(client: EngramClient, report: Report) -> None:
    report.section("3. index setup")
    status, body = client.cli(command="setup")
    report.response("setup", status, body)
    report.info("note", "idempotent; must wait for activation, not just acceptance")


def check_ingest(client: EngramClient, report: Report, marker: str) -> int | None:
    report.section("4. ingest (write path)")
    text = f"water boils at 100 degrees celsius ({marker})"
    status, body = client.cli(command="ingest", text=text)
    if not report.response("ingest", status, body):
        return None
    engram_id = pick_engram_id(body)
    if engram_id is None:
        report.fail("ingest returned an engram id", f"got {body!r}")
        return None
    report.ok("ingest returned an engram id", f"id={engram_id}")
    return engram_id


def check_recall(client: EngramClient, report: Report) -> int | None:
    report.section("5. recall (embedding + CRR + wave loop)")
    # Scope matters: ingest with no explicit domain stores the memory in
    # `unsorted`, and a recall with no --domain admits only `shared`. Asking
    # without the scope is why a memory written seconds earlier looks absent.
    status, body = client.cli(
        command="recall",
        query="at what temperature does water boil",
        limit=5,
        domain="unsorted",
    )
    if not report.response("recall", status, body):
        return None
    data = unwrap(body) or {}
    results = data.get("results") if isinstance(data, dict) else None
    if not isinstance(results, list):
        report.fail("recall returned a results list", f"got {data!r}")
        return None
    # Text was ingested moments ago, so an empty list means the embedding leg
    # is broken -- not that memory is empty. This is the assertion that catches
    # a wrong EMBEDDING_DIM or a provider key that silently 401s.
    report.check(
        "recall finds text ingested moments ago",
        len(results) > 0,
        f"{len(results)} result(s)",
    )
    if results:
        report.info("top result", f"{results[0]!r}")
    return data.get("recall_id")


def check_reward(client: EngramClient, report: Report, recall_id: int | None) -> None:
    report.section("6. reward (learned edge weights)")
    if recall_id is None:
        report.skip("reward", "no recall_id returned; attributions path only")
        status, body = client.cli(command="reward", score=1.0, attributions=[])
        report.response("reward (no recall_id)", status, body)
        return
    status, body = client.cli(command="reward", score=1.0, recall_id=recall_id)
    report.response("reward", status, body)


def check_find(client: EngramClient, report: Report, marker: str) -> None:
    report.section("7. find (artifacts, never embeds)")
    status, body = client.cli(command="find", query=marker, limit=5)
    report.response("find text-only", status, body)
    report.info(
        "note",
        "no embedding is supplied, so the vector leg must be skipped; an empty list here is valid",
    )


def check_feed(client: EngramClient, report: Report) -> None:
    report.section("8. feed (document surface)")
    status, body = client.cli(command="feed", document_id=1, **{"from": 0, "limit": 5})
    # An unknown document is an application error, not a transport failure: the
    # point is that the route answers instead of 404ing at the listener.
    report.info("feed", f"HTTP {status} {body!r}")
    if status >= 500:
        report.fail("feed answered", f"HTTP {status} suggests the route is missing")


def run_memory_flow(client: EngramClient, report: Report) -> None:
    """Everything that needs a working provider."""
    marker = f"probe-{uuid.uuid4().hex[:8]}"
    check_health(client, report)
    check_status(client, report)
    check_setup(client, report)
    if check_ingest(client, report, marker) is None:
        report.info("stop", "ingest failed; the remaining steps would be meaningless")
        return
    recall_id = check_recall(client, report)
    check_reward(client, report, recall_id)
    check_find(client, report, marker)
    check_feed(client, report)
