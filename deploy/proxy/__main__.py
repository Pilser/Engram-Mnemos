"""Provider egress proxy for Engram.

Run with `python3 -m deploy.proxy`. Reads provider keys from the environment and
listens on a unix socket that Engram dials instead of the internet, so no key
ever enters the Engram process.

This is the wrapper's egress job without its container supervisor, enough to
prove the air-gapped contract end to end.
"""

from __future__ import annotations

import argparse
import sys

from .config import engram_env, load
from .server import serve


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--socket",
        default=None,
        help="override PROXY_SOCKET (the path Engram will dial)",
    )
    parser.add_argument(
        "--show-env",
        action="store_true",
        help="print the env vars that point Engram at this proxy, then exit",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="validate configuration and print it, without binding",
    )
    args = parser.parse_args(argv)

    config = load()
    if args.socket:
        config = type(config)(
            listen_socket=config.listen_socket.__class__(args.socket),
            chat=config.chat,
            embeddings=config.embeddings,
            decisions=config.decisions,
            timeout_s=config.timeout_s,
            verbose=config.verbose,
        )

    if args.show_env:
        for name, value in engram_env(config).items():
            print(f"{name}={value}")
        return 0

    if args.check:
        print(f"socket       {config.listen_socket}")
        print(f"timeout      {config.timeout_s}s")
        for upstream in (config.chat, config.embeddings, config.decisions):
            if upstream is None:
                print(f"{name_pad('skipped')}: not configured")
                continue
            key = "set" if upstream.api_key else "none"
            print(
                f"{upstream.name:<12} {upstream.base_url} "
                f"prefix={upstream.path_prefix or '/'} key={key} model={upstream.model or '-'}"
            )
        return 0

    return serve(config)


def name_pad(name: str = "upstream") -> str:
    return name


if __name__ == "__main__":
    sys.exit(main())
