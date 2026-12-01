"""Bind the provider socket and serve it.

A unix listener has no port to expose and permissions are the credential, which
is why the wrapper vision prefers it over TCP. The socket is chmod'ed so only
the owning user/group can dial it: at that point filesystem permissions *are*
the proxy's access control.
"""

from __future__ import annotations

import os
import socketserver
import stat
import sys
from pathlib import Path

from .config import ProxyConfig
from .forward import Forwarder
from .handler import Handler


class Server(socketserver.ThreadingUnixStreamServer):
    """Threading so a slow provider call cannot block the recall behind it."""

    daemon_threads = True
    allow_reuse_address = True
    # `socketserver` defaults to a listen backlog of 5. A burst of parallel
    # ingests then failed with `Resource temporarily unavailable`, which looked
    # like an Engram write failure but was this proxy dropping accepts.
    request_queue_size = 128

    def __init__(self, socket_path: Path, config: ProxyConfig, forwarder: Forwarder) -> None:
        self.config = config
        self.forwarder = forwarder
        # `socketserver` unlinks an existing path on bind, which would silently
        # steal a socket from a running proxy. Refuse, and say why.
        if socket_path.exists():
            raise SystemExit(
                f"proxy: {socket_path} already exists; is another proxy running? "
                "Remove it if it is stale."
            )
        socket_path.parent.mkdir(parents=True, exist_ok=True)
        super().__init__(str(socket_path), Handler)


def serve(config: ProxyConfig) -> int:
    socket_path = config.listen_socket
    forwarder = Forwarder(config)
    try:
        server = Server(socket_path, config, forwarder)
    except OSError as error:
        print(f"proxy: cannot bind {socket_path}: {error}", file=sys.stderr)
        return 1

    # 0o600: owner only. A group-writable socket would let anyone in the group
    # spend the deployment's provider budget.
    try:
        os.chmod(socket_path, stat.S_IRUSR | stat.S_IWUSR)
    except OSError as error:
        print(f"proxy: warning: cannot chmod {socket_path}: {error}", file=sys.stderr)

    if not config.configured:
        print(
            "proxy: warning: no provider upstream configured; every request will 503. "
            "Set OPENAI_BASE_URL / EMBEDDING_BASE_URL / MNEMOS_DECISION_BASE_URL.",
            file=sys.stderr,
        )
    print(
        f"proxy: listening on {socket_path} "
        f"({', '.join(config.configured) or 'no upstreams'})",
        file=sys.stderr,
    )
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        print("\nproxy: stopped", file=sys.stderr)
    finally:
        server.server_close()
        # Leave no stale socket behind: the next boot would refuse to bind.
        try:
            socket_path.unlink(missing_ok=True)
        except OSError:
            pass
    return 0
