"""Forwarding upstream, shared by every handler.

Deliberately dumb, per the wrapper's hard rules: no retry, no cache, no body
rewriting. Engram already owns retry and circuit breaking (`impl/08`); a second
retry layer multiplies traffic on an outage. The proxy forwards, injects auth,
and reports what happened.
"""

from __future__ import annotations

import json
import urllib.error
import urllib.request
from dataclasses import dataclass

from .config import ProxyConfig, Upstream


@dataclass
class Forwarded:
    """An upstream response, already reduced to what the caller needs."""

    status: int
    body: bytes
    content_type: str


class Forwarder:
    """POSTs JSON to a resolved upstream URL with the injected credential."""

    def __init__(self, config: ProxyConfig) -> None:
        self._config = config

    def post(self, upstream: Upstream, url: str, payload: bytes) -> Forwarded:
        headers = {
            "Content-Type": "application/json",
            "Accept": "application/json",
        }
        if upstream.api_key:
            headers["Authorization"] = f"Bearer {upstream.api_key}"
        headers.update(upstream.extra_headers)

        request = urllib.request.Request(url, data=payload, headers=headers, method="POST")
        try:
            with urllib.request.urlopen(request, timeout=self._config.timeout_s) as response:
                return Forwarded(
                    status=response.status,
                    body=response.read(),
                    content_type=response.headers.get("Content-Type", "application/json"),
                )
        except urllib.error.HTTPError as error:
            # An upstream 4xx/5xx is a valid answer to relay: Engram decides
            # whether to retry based on the status, and hiding it as a proxy
            # error would turn a 401 into an opaque 500.
            return Forwarded(
                status=error.code,
                body=error.read() or b"{}",
                content_type=error.headers.get("Content-Type", "application/json"),
            )
        except (urllib.error.URLError, TimeoutError, OSError) as error:
            # Unreachable is different from a bad request: Engram must see a
            # transport failure so its circuit breaker can open.
            return Forwarded(
                status=502,
                body=json.dumps(
                    {"error": {"type": "proxy_unreachable", "message": str(error)}}
                ).encode(),
                content_type="application/json",
            )
