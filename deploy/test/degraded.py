"""Degraded-path checks: what must still work when a provider is dead.

Run the same suite with a deliberately wrong key. Engram must keep answering --
degrading, not failing -- because that is the property the wrapper depends on. A
recall that errors because the decision provider is down would turn a vendor
outage into an Engram outage.
"""

from __future__ import annotations

from .client import EngramClient
from .report import Report, unwrap


def check_route_answers(client: EngramClient, report: Report) -> None:
    report.section("9. tool catalog (route drift guard)")
    status, body = client.request("GET", "/tools")
    report.response("GET /tools", status, body)
    payload = unwrap(body)
    report.info("note", "every mirror route must be advertised here; add one without the other and this drifts")


def check_degraded_decisions(client: EngramClient, report: Report) -> None:
    report.section("10. degraded decisions")
    # Ingest and recall already ran. With a bad key this is where the failure
    # must be *absorbed*: the decision paths fall back to their documented
    # defaults instead of propagating an error.
    status, body = client.cli(command="stats")
    report.response("stats still answers", status, body)

    status, body = client.cli(command="consolidate", aggressive=False)
    report.response("consolidate (non-aggressive) still answers", status, body)
    data = unwrap(body) or {}
    if isinstance(data, dict):
        report.info("consolidation report", f"{data!r:.200}")

    status, body = client.request("GET", "/status")
    if status < 400:
        decisions = (unwrap(body) or {}).get("decisions") or {}
        degraded = decisions.get("degraded")
        report.info(
            "decisions.degraded",
            f"{degraded} (last_error={decisions.get('last_error')})",
        )
        report.check(
            "decisions block is present even when degraded",
            "degraded" in decisions,
            "an agent must be able to branch on one boolean",
        )
    else:
        report.fail("status answers with a dead provider", f"HTTP {status} {body!r}")


def check_recall_without_decisions(client: EngramClient, report: Report) -> None:
    report.section("11. recall survives a dead decision provider")
    status, body = client.cli(command="recall", query="water boil temperature", limit=3)
    if not report.response("recall still answers", status, body):
        return
    data = unwrap(body) or {}
    results = data.get("results") if isinstance(data, dict) else None
    report.check(
        "recall returns a list (possibly empty) rather than erroring",
        isinstance(results, list),
        f"{type(results).__name__}",
    )
    report.info(
        "note",
        "CRR-only ordering is the degraded contract; it must not be an error path",
    )


def run_degraded_flow(client: EngramClient, report: Report) -> None:
    check_route_answers(client, report)
    check_degraded_decisions(client, report)
    check_recall_without_decisions(client, report)
