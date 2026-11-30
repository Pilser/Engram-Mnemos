"""Minimal HTTP/1.1 client over a unix domain socket.

Stdlib only. The subtlety is framing: hyper may answer with `Content-Length` or
`Transfer-Encoding: chunked` depending on the route, and guessing wrong yields
JSON that *looks* valid but is truncated. Both are handled; neither is assumed.
"""

from __future__ import annotations

import json
import socket
from typing import Any


class EngramClient:
    """Drive one Engram daemon socket."""

    def __init__(self, path: str, timeout: float = 120.0, token: str | None = None) -> None:
        self.path = path
        self.timeout = timeout
        self.token = token

    def request(
        self,
        method: str,
        target: str,
        body: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
    ) -> tuple[int, Any]:
        return self._send(method, target, body, headers)

    def cli(self, **payload: Any) -> tuple[int, Any]:
        """`POST /cli` with a command body. Shorthand for every memory verb."""
        return self.request("POST", "/cli", payload)

    def _send(
        self,
        method: str,
        target: str,
        body: dict[str, Any] | None,
        headers: dict[str, str] | None,
    ) -> tuple[int, Any]:
        payload = b"" if body is None else json.dumps(body).encode()
        lines = [
            f"{method} {target} HTTP/1.1",
            # HTTP/1.1 requires a Host even over a unix socket; there is no
            # authority, so a fixed label is the honest value.
            "Host: localhost",
            "Accept: application/json",
            "Connection: close",
        ]
        if payload:
            lines.append("Content-Type: application/json")
            lines.append(f"Content-Length: {len(payload)}")
        if self.token:
            lines.append(f"Authorization: Bearer {self.token}")
        for name, value in (headers or {}).items():
            lines.append(f"{name}: {value}")
        head = ("\r\n".join(lines) + "\r\n\r\n").encode()

        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(self.timeout)
        try:
            sock.connect(self.path)
            sock.sendall(head + payload)
            raw = bytearray()
            while True:
                chunk = sock.recv(65536)
                if not chunk:
                    break
                raw += chunk
        finally:
            sock.close()

        return _parse(bytes(raw))


def _parse(raw: bytes) -> tuple[int, Any]:
    if not raw:
        raise RuntimeError("empty response: the socket accepted and then closed")
    head, _, rest = raw.partition(b"\r\n\r\n")
    lines = head.decode("latin-1").split("\r\n")
    status = int(lines[0].split(" ")[1])
    headers: dict[str, str] = {}
    for line in lines[1:]:
        name, _, value = line.partition(":")
        headers[name.strip().lower()] = value.strip()

    if headers.get("transfer-encoding", "").lower() == "chunked":
        body = _dechunk(rest)
    elif "content-length" in headers:
        body = rest[: int(headers["content-length"])]
    else:
        body = rest

    if not body:
        return status, None
    try:
        return status, json.loads(body)
    except json.JSONDecodeError:
        return status, body.decode("utf-8", "replace")


def _dechunk(data: bytes) -> bytes:
    """Reassemble a chunked body.

    A missed boundary does not fail loudly -- it yields truncated JSON -- so the
    size line is parsed strictly and must be hexadecimal.
    """
    out = bytearray()
    rest = data
    while rest:
        size_line, _, rest = rest.partition(b"\r\n")
        if not size_line:
            break
        size = int(size_line.split(b";")[0].strip(), 16)
        if size == 0:
            break
        out += rest[:size]
        rest = rest[size + 2 :]  # strip the CRLF that follows the chunk
    return bytes(out)
