"""Provider configuration, read once from the environment.

Kept in its own module so nothing else has to know which env var overrides which.
The precedence below mirrors `mnemos-app/src/boot.rs::build_chat_provider` and
`build_embedding_provider` exactly -- if the proxy resolved keys differently from
Engram, the proxy would "work" while the real deployment failed.
"""

from __future__ import annotations

import os
from dataclasses import dataclass, field
from pathlib import Path


def _env(*names: str) -> str:
    """First non-empty value among `names`, else empty."""
    for name in names:
        value = os.environ.get(name, "").strip()
        if value:
            return value
    return ""


@dataclass(frozen=True)
class Upstream:
    """One provider endpoint plus the credential the proxy injects."""

    name: str
    base_url: str
    api_key: str
    model: str
    # Path prefix this upstream owns, e.g. "/v1" for OpenAI-compatible bases.
    # Engram posts to `{base_url}/chat/completions`, so the prefix is derived,
    # not hardcoded: a base of `https://api.x.ai/v1` must yield `/v1/...`.
    extra_headers: dict[str, str] = field(default_factory=dict)

    @property
    def path_prefix(self) -> str:
        """Path component of `base_url`, e.g. `/v1` or `/v1beta/openai`."""
        marker = "://"
        after = self.base_url.split(marker, 1)[-1]
        _, _, path = after.partition("/")
        path = f"/{path}" if path else ""
        return path.rstrip("/")

    def resolve(self, path: str) -> str | None:
        """Upstream URL for a request path, or None when this upstream does not own it.

        Engram sends the *full* path relative to the base URL (it builds
        `format!("{base}/chat/completions")` and the transport strips the base),
        so `/v1/chat/completions` must map to `{base_url}/chat/completions`.
        Both forms are accepted: with and without the prefix.
        """
        prefix = self.path_prefix
        suffix: str | None = None
        if prefix and path.startswith(prefix):
            suffix = path[len(prefix) :]
        elif not prefix:
            suffix = path
        if suffix is None:
            return None
        if not suffix.startswith("/"):
            suffix = "/" + suffix
        return f"{self.base_url.rstrip('/')}{suffix}"


@dataclass(frozen=True)
class ProxyConfig:
    """Everything the proxy needs. Immutable: read once, at start."""

    listen_socket: Path
    chat: Upstream | None
    embeddings: Upstream | None
    decisions: Upstream | None
    timeout_s: float
    verbose: bool

    @property
    def configured(self) -> list[str]:
        """Names of the upstreams that have a base URL. An empty key is allowed
        (local unauthenticated servers exist); a missing URL is not."""
        return [
            upstream.name
            for upstream in (self.chat, self.embeddings, self.decisions)
            if upstream is not None
        ]


def load(env: dict[str, str] | None = None) -> ProxyConfig:
    """Build a config from `env` (defaults to `os.environ`)."""
    source = os.environ if env is None else env

    def get(*names: str) -> str:
        for name in names:
            value = source.get(name, "").strip()
            if value:
                return value
        return ""

    # Chat LLM. `LLM_PROVIDER` selects which key/URL override applies, exactly
    # as boot.rs does. Anything OpenAI-compatible (openai, xai, deepseek,
    # groq, together, ollama) uses the same two paths.
    provider = (get("LLM_PROVIDER") or "openai").strip().lower()
    openai_base = get("OPENAI_BASE_URL") or "https://api.openai.com/v1"
    if provider in ("xai", "grok"):
        chat_key = get("XAI_API_KEY", "OPENAI_API_KEY")
        chat_base = openai_base
    elif provider.startswith("deepseek"):
        chat_key = get("DEEPSEEK_API_KEY", "OPENAI_API_KEY")
        chat_base = get("DEEPSEEK_BASE_URL") or openai_base
    elif provider == "anthropic":
        # anthropic.rs speaks the OpenAI-compatible envelope with bearer auth,
        # so the same proxy path works; only the key differs.
        chat_key = get("ANTHROPIC_API_KEY", "OPENAI_API_KEY")
        chat_base = openai_base
    else:
        chat_key = get("OPENAI_API_KEY")
        chat_base = openai_base

    chat = (
        Upstream(
            name="chat",
            base_url=chat_base,
            api_key=chat_key,
            model=get("LLM_MODEL") or "gpt-4o-mini",
        )
        if chat_base
        else None
    )

    # Embeddings. There is no separate EMBEDDING_API_KEY; the same key is used.
    embedding_provider = (get("EMBEDDING_PROVIDER") or "openai").strip().lower()
    embedding_base = get("EMBEDDING_BASE_URL") or chat_base
    embeddings = None
    if embedding_provider == "openai" and embedding_base:
        embeddings = Upstream(
            name="embeddings",
            base_url=embedding_base,
            api_key=get("OPENAI_API_KEY"),
            model=get("EMBEDDING_MODEL") or "text-embedding-3-small",
        )
    # EMBEDDING_PROVIDER=local runs in-process (fastembed): no upstream at all,
    # so nothing to proxy. Say so rather than pretending the path exists.

    # Decision model (TypeSafe System One).
    decision_base = get("MNEMOS_DECISION_BASE_URL")
    decisions = None
    if decision_base:
        decisions = Upstream(
            name="decisions",
            base_url=decision_base,
            api_key=get("MNEMOS_DECISION_API_KEY"),
            model=get("MNEMOS_DECISION_MODEL"),
        )

    return ProxyConfig(
        listen_socket=Path(get("PROXY_SOCKET") or "/tmp/engram-provider.sock"),
        chat=chat,
        embeddings=embeddings,
        decisions=decisions,
        timeout_s=float(get("PROXY_TIMEOUT_S") or "120"),
        verbose=(get("PROXY_VERBOSE") or "").lower() in ("1", "true", "yes", "on"),
    )


def engram_env(config: ProxyConfig) -> dict[str, str]:
    """Env vars that point Engram at this proxy instead of the internet.

    Engram's base URLs accept `http+unix://<path>?host=<host>`, so every provider
    can be redirected with no code change. This is what makes the proxy
    transparent and also what makes the test possible without Docker.

    No path prefix is appended. Engram's providers post the *suffix* only
    (`/chat/completions`, `/embeddings`) and the decision gateway posts
    `/v1/systemone`, each stripping the configured base first. The `?host=`
    query must also stay last: the transport splits the URL on the first `?`,
    so anything after it becomes part of the Host header.
    """
    socket = str(config.listen_socket)
    unix = f"http+unix://{socket}?host=localhost"
    return {
        "OPENAI_BASE_URL": unix,
        "EMBEDDING_BASE_URL": unix,
        "MNEMOS_DECISION_BASE_URL": unix,
        # Keys must NOT reach Engram. Blank them so a leaked config cannot
        # accidentally bypass the proxy.
        "OPENAI_API_KEY": "",
        "XAI_API_KEY": "",
        "DEEPSEEK_API_KEY": "",
        "ANTHROPIC_API_KEY": "",
        "MNEMOS_DECISION_API_KEY": "",
    }
