"""Harness entry point: probe a running Engram daemon over its unix socket.

Run twice to get a useful comparison:

    python3 -m deploy.test --socket /tmp/engram.sock
    python3 -m deploy.test --socket /tmp/engram.sock --degraded   # wrong key

The first run proves the happy path. The second proves recall still answers when
a provider is dead, which is the property the wrapper will depend on.
"""

from __future__ import annotations

import argparse
import socket
import sys

from .client import EngramClient
from .degraded import run_degraded_flow
from .flows import run_memory_flow
from .proxy_checks import run_proxy_checks
from .report import Report


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--socket",
        default="/tmp/engram.sock",
        help="Engram control socket (MNEMOS_UNIX_SOCKET)",
    )
    parser.add_argument(
        "--proxy-socket",
        default=None,
        help="provider socket to sanity-check first (PROXY_SOCKET)",
    )
    parser.add_argument(
        "--token",
        default=None,
        help="MNEMOS_MCP_TOKEN, when the daemon requires bearer auth",
    )
    parser.add_argument("--timeout", type=float, default=120.0)
    parser.add_argument(
        "--degraded",
        action="store_true",
        help="also probe provider-outage paths; run this with a deliberately wrong key",
    )
    parser.add_argument(
        "--proxy-only",
        action="store_true",
        help="check the proxy and path routing without touching Engram",
    )
    parser.add_argument(
        "--require-keyless",
        action="store_true",
        help="fail if this process holds a provider key; run the harness with "
        "--proxy-socket and blank keys to assert isolation",
    )
    args = parser.parse_args(argv)

    report = Report()

    # `--require-keyless`: this harness process should hold no provider key.
    # It used to be gated on `--proxy-only`, which returns before the Engram
    # section ever runs -- so the check that proves the whole point never
    # executed in the run that mattered.
    if args.require_keyless:
        from .proxy_checks import check_environment_is_keyless

        check_environment_is_keyless(report)

    if args.proxy_socket or args.proxy_only:
        from deploy.proxy.config import load

        proxy_socket = args.proxy_socket or str(load().listen_socket)
        print(f"proxy  -> {proxy_socket}")
        run_proxy_checks(proxy_socket, report, engram_env=False)
        if args.proxy_only:
            return report.summary()

    client = EngramClient(args.socket, args.timeout, args.token)
    print(f"engram -> {args.socket}")
    try:
        run_memory_flow(client, report)
        if args.degraded:
            run_degraded_flow(client, report)
    except FileNotFoundError as error:
        print(f"\ncannot reach {args.socket}: {error}", file=sys.stderr)
        print(
            "is the daemon running?\n"
            "  MNEMOS_UNIX_SOCKET=/tmp/engram.sock ./bin/engram serve",
            file=sys.stderr,
        )
        return 2
    except ConnectionRefusedError as error:
        print(f"\n{args.socket} refused the connection: {error}", file=sys.stderr)
        print("a stale socket may be left over from a crashed daemon", file=sys.stderr)
        return 2
    except socket.timeout:
        print(
            f"\ntimed out after {args.timeout}s -- a provider is probably hanging, "
            "or the proxy is pointed at an unreachable host",
            file=sys.stderr,
        )
        return 3

    return report.summary()


if __name__ == "__main__":
    sys.exit(main())
