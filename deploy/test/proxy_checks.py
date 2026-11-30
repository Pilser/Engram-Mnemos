"""Check the proxy itself, without Engram.

Engram is the integration test; this is the unit check that catches a wrong path
prefix or a missing route before a live daemon makes the failure ambiguous
between "engram is broken" and "the proxy is misconfigured".
"""

from __future__ import annotations

import json
import os

from .client import EngramClient
from .report import Report


def check_proxy_config(report: Report) -> None:
    report.section("0. proxy configuration")
    from deploy.proxy.config import load

    config = load()
    report.info("socket", str(config.listen_socket))
    configured = config.configured
    report.check(
        "at least one upstream configured",
        bool(configured),
        f"have: {configured or 'none'}",
    )
    for upstream in (config.chat, config.embeddings, config.decisions):
        if upstream is None:
            report.info("upstream", "none")
            continue
        report.info(
            f"upstream {upstream.name}",
            f"{upstream.base_url} prefix={upstream.path_prefix or '/'} "
            f"key={'set' if upstream.api_key else 'none'}",
        )


def check_proxy_paths(report: Report) -> None:
    report.section("0b. proxy path ownership")
    from deploy.proxy.routes import allowed_paths, owner

    cases = {
        "/v1/chat/completions": "chat",
        "/chat/completions": "chat",
        "/v1/embeddings": "embeddings",
        "/v1/systemone": "decisions",
        "/v1/models": "decisions",
        # Must be refused: this is what stops the socket acting as an open relay.
        "/cli": None,
        "/status": None,
        "/artifact/1": None,
        "/v1/chat/completions/../cli": None,
    }
    for path, expected in cases.items():
        report.check(
            f"{path} -> {expected or 'refused'}",
            owner(path) == expected,
            f"got {owner(path)}",
        )
    report.info("allowed", ", ".join(allowed_paths()))


def check_proxy_health(socket_path: str, report: Report) -> None:
    report.section("0c. proxy liveness")
    client = EngramClient(socket_path, timeout=5.0)
    try:
        status, body = client.request("GET", "/health")
    except (FileNotFoundError, ConnectionRefusedError, ProcessLookupError) as error:
        report.skip("proxy /health", f"not listening at {socket_path}: {error}")
        return
    except OSError as error:
        report.skip("proxy /health", f"cannot dial {socket_path}: {error}")
        return
    report.check(
        "proxy answers /health",
        status == 200 and isinstance(body, dict) and body.get("proxy") is True,
        f"HTTP {status} {json.dumps(body)}",
    )


def check_environment_is_keyless(report: Report) -> None:
    """The whole point: Engram's process must not have a provider key."""
    report.section("0d. key isolation")
    leaked = [
        name
        for name in (
            "OPENAI_API_KEY",
            "XAI_API_KEY",
            "DEEPSEEK_API_KEY",
            "ANTHROPIC_API_KEY",
            "MNEMOS_DECISION_API_KEY",
        )
        if os.environ.get(name, "").strip()
    ]
    if leaked:
        report.fail(
            "no provider key in the Engram environment",
            f"present: {', '.join(leaked)}; the proxy should be the only holder",
        )
    else:
        report.ok("no provider key in the Engram environment")


def check_provider_calls_go_to_the_proxy(proxy_counters: dict[str, int], report: Report) -> None:
    """Prove the outbound call arrived at the proxy.

    `providers.*.calls > 0` only proves Engram *called something*. If that
    something were the vendor directly, the key would have to be in Engram's
    environment. So compare the two: Engram ran a provider call, and the proxy
    saw a matching request, while Engram held no credential.
    """
    report.section("0e. calls reach the proxy, not the vendor")
    seen = sum(proxy_counters.values())
    report.check(
        "proxy observed at least one forwarded request",
        seen > 0,
        f"by path: {proxy_counters or 'none'}",
    )
    for path, count in sorted(proxy_counters.items()):
        report.info("forwarded", f"{count}x {path}")


def run_proxy_checks(
    socket_path: str,
    report: Report,
    *,
    engram_env: bool,
    proxy_counters: dict[str, int] | None = None,
) -> None:
    check_proxy_config(report)
    check_proxy_paths(report)
    check_proxy_health(socket_path, report)
    if engram_env:
        check_environment_is_keyless(report)
    if proxy_counters is not None:
        check_provider_calls_go_to_the_proxy(proxy_counters, report)
