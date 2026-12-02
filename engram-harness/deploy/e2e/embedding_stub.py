#!/usr/bin/env python3
"""A minimal OpenAI-compatible embedding stub, for provider-path testing.

Returns a deterministic vector per input so a recalled text matches itself and
not another string. That is enough to prove the proxy leg end to end: container
-> proxy -> here -> back.

    python3 embedding_stub.py [--port 8898] [--dim 1536]
"""

from __future__ import annotations

import argparse
import hashlib
import json
import struct
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


DIM = 1536


def vector_for(text: str, dim: int) -> list[float]:
    """Deterministic unit-ish vector; identical text -> identical vector."""
    seed = hashlib.sha256(text.encode()).digest()
    raw: list[float] = []
    counter = 0
    while len(raw) < dim:
        block = hashlib.sha256(seed + struct.pack("<I", counter)).digest()
        for i in range(0, len(block), 4):
            (value,) = struct.unpack("<I", block[i : i + 4])
            raw.append((value / 0xFFFFFFFF) * 2.0 - 1.0)
            if len(raw) == dim:
                break
        counter += 1
    norm = sum(v * v for v in raw) ** 0.5 or 1.0
    return [v / norm for v in raw]


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    dim = DIM

    def log_message(self, fmt: str, *args) -> None:
        # Never log a body; this server sees prompt text.
        print(f"stub: {fmt % args}", flush=True)

    def do_POST(self) -> None:  # noqa: N802
        length = int(self.headers.get("content-length") or 0)
        body = self.rfile.read(length) if length else b"{}"
        try:
            payload = json.loads(body)
        except Exception:
            self._reply(400, {"error": {"message": "invalid json"}})
            return

        if "/chat/completions" in self.path:
            # Every Engram scorer asks for a single number and does
            # `response.trim().parse::<f64>()`. Returning JSON here is the
            # mistake that produced "emotional valence scoring failed after 2
            # attempts": the reply is parsed as a bare float, not decoded.
            # `0.0` is neutral, which is valid for valence, importance and
            # confidence alike.
            self._reply(
                200,
                {
                    "id": "chatcmpl-stub",
                    "object": "chat.completion",
                    "model": payload.get("model") or "stub-chat",
                    "choices": [
                        {
                            "index": 0,
                            "message": {"role": "assistant", "content": "0.0"},
                            "finish_reason": "stop",
                        }
                    ],
                    "usage": {"prompt_tokens": 16, "completion_tokens": 1, "total_tokens": 17},
                },
            )
            return

        inputs = payload.get("input")
        if isinstance(inputs, str):
            inputs = [inputs]
        if not isinstance(inputs, list) or not inputs:
            self._reply(400, {"error": {"message": "input must be a string or array"}})
            return

        data = [
            {"object": "embedding", "index": index, "embedding": vector_for(text, self.dim)}
            for index, text in enumerate(inputs)
        ]
        self._reply(
            200,
            {
                "object": "list",
                "data": data,
                "model": payload.get("model") or "stub-embed",
                "usage": {"prompt_tokens": 8, "total_tokens": 8},
            },
        )

    def do_GET(self) -> None:  # noqa: N802
        if self.path.rstrip("/") in ("/health", "/v1/health"):
            self._reply(200, {"ok": True, "stub": True, "dim": self.dim})
            return
        self._reply(404, {"error": {"message": f"GET {self.path} not served"}})

    def _reply(self, status: int, payload: dict) -> None:
        encoded = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8898)
    parser.add_argument("--dim", type=int, default=DIM)
    args = parser.parse_args()
    Handler.dim = args.dim
    server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    print(f"stub: embedding server on http://127.0.0.1:{args.port} dim={args.dim}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
