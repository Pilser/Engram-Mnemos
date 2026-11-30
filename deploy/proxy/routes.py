"""Which paths the provider socket accepts.

A provider socket is not a general proxy. Accepting an arbitrary path would let
anything reachable from a container use this as an open relay with the
deployment's provider key -- the exact thing the split socket exists to prevent.
So the list is explicit and short, and anything else is 404 with a reason.
"""

from __future__ import annotations

# Path suffix -> upstream name. Matched against the tail of the request path
# because Engram sends the base path too (`/v1/chat/completions`).
ROUTES: tuple[tuple[str, str], ...] = (
    ("/chat/completions", "chat"),
    ("/embeddings", "embeddings"),
    ("/v1/systemone", "decisions"),
    ("/v1/models", "decisions"),
)


def owner(path: str) -> str | None:
    """`"chat"` / `"embeddings"` / `"decisions"` for an allowed path, else None."""
    clean = path.split("?", 1)[0].split("#", 1)[0].rstrip("/")
    for suffix, upstream in ROUTES:
        if clean.endswith(suffix):
            return upstream
    return None


def allowed_paths() -> list[str]:
    """For `GET /health` and the 404 message, so the refusal is actionable."""
    return [suffix for suffix, _ in ROUTES]
