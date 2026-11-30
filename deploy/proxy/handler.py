"""HTTP request handlers over a unix-socket server.

Only three responsibilities: resolve the path to an upstream, forward it, and
write a body hyper/Engram can parse. Redaction happens here because this is the
only place that sees both the request and the answer.
"""

from __future__ import annotations

import json
import sys
from http.server import BaseHTTPRequestHandler

from .config import ProxyConfig
from .forward import Forwarder
from .routes import allowed_paths, owner


class Handler(BaseHTTPRequestHandler):
    """One request. `server.config` and `server.forwarder` are set by the server."""

    protocol_version = "HTTP/1.1"
    server_version = "engram-provider-proxy/0"

    # `http.server` logs to stderr by default; routing it through our own
    # switch keeps the proxy quiet unless asked.
    def log_message(self, fmt: str, *args) -> None:  # noqa: ANN002
        config: ProxyConfig = self.server.config  # type: ignore[attr-defined]
        if config.verbose:
            sys.stderr.write(f"proxy: {fmt % args}\n")

    def do_POST(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler contract
        length = int(self.headers.get("Content-Length") or 0)
        payload = self.rfile.read(length) if length else b"{}"
        upstream_name = owner(self.path)
        if upstream_name is None:
            self._reply(
                404,
                json.dumps(
                    {
                        "error": {
                            "type": "proxy_unknown_path",
                            "message": f"{self.path} is not a provider path",
                            "allowed": allowed_paths(),
                        }
                    }
                ).encode(),
            )
            return

        config: ProxyConfig = self.server.config  # type: ignore[attr-defined]
        upstream = getattr(config, upstream_name)
        if upstream is None:
            # Configured path, missing upstream: a deployment mistake. Say which.
            self._reply(
                503,
                json.dumps(
                    {
                        "error": {
                            "type": "proxy_upstream_missing",
                            "message": f"no {upstream_name} provider configured",
                        }
                    }
                ).encode(),
            )
            return

        url = upstream.resolve(self.path)
        if url is None:
            self._reply(
                502,
                json.dumps(
                    {
                        "error": {
                            "type": "proxy_path_mismatch",
                            "message": f"{self.path} does not belong to {upstream.name} "
                            f"(base path {upstream.path_prefix or '/'})",
                        }
                    }
                ).encode(),
            )
            return

        forwarder: Forwarder = self.server.forwarder  # type: ignore[attr-defined]
        result = forwarder.post(upstream, url, payload)
        if config.verbose:
            sys.stderr.write(
                f"proxy: {upstream.name} POST {self.path} -> {url} {result.status}\n"
            )
        self._reply(result.status, result.body, result.content_type)

    def do_GET(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler contract
        # Provider sockets only need POST; GET exists so a probe can tell a live
        # proxy from a dead one without spending a provider call.
        if self.path.rstrip("/") in ("/health", "/v1/health"):
            self._reply(200, json.dumps({"ok": True, "proxy": True}).encode())
            return
        self._reply(
            404,
            json.dumps(
                {
                    "error": {
                        "type": "proxy_unknown_path",
                        "message": f"GET {self.path} is not served; this socket expects POST",
                    }
                }
            ).encode(),
        )

    def _reply(self, status: int, body: bytes, content_type: str = "application/json") -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        # Always an exact length: Engram's transport reads a full body and
        # never expects chunked framing from a socket peer.
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
