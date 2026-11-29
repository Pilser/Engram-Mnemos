# WP-08 — Provider Transport

**Wave:** D · **Owns:** `crates/mnemos-llm-openai`, `crates/mnemos-embedding-openai` · **Depends on:** WP-07

**Produces:** `ProviderTransport { Tcp, Unix }`; `X-Engram-Instance`

---

## The flow (unchanged shape, new transport)

```text
engram  --HTTP/1-->  wrapper (AF_UNIX)  --HTTPS-->  provider
```

Engram is **still the client**. It dials a socket instead of TCP. Synchronous, same
timeouts, same retry policy, same code paths. Nothing inverts, nothing queues.

---

## Current state (verified)

| Crate | Hardcoded client | Lines |
|---|---|---|
| `mnemos-llm-openai` | `reqwest::Client::new()`, `self.client.post(...)` | `:10,24,84-86,109,192` |
| `mnemos-embedding-openai` | `reqwest::Client::new()`, `self.client.post(...)` | `:12,26,74-76` |

Both build a URL from `base_url` and call `.json(&body)`. That is the seam.

## ADD — `ProviderTransport`

Place it in `mnemos-core` (no heavy deps) so both crates can share it without a new
intermediate crate.

```rust
/// How a provider request physically travels.
#[async_trait]
pub trait ProviderTransport: Send + Sync {
    /// POST `path` (e.g. "/v1/embeddings") with a JSON body.
    /// `base_headers` carry auth set at construction.
    async fn post_json(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> mnemos_core::Result<serde_json::Value>;

    /// Descriptive id for telemetry: "tcp" | "unix:/run/wrap/llm.sock".
    fn describe(&self) -> String;
}
```

### `TcpTransport`

Wraps today's `reqwest::Client` **verbatim**. This is a move, not a rewrite — the existing
retry/backoff code (`llm-openai:109-192`) stays where it is and takes a `&dyn
ProviderTransport` instead of `&reqwest::Client`.

### `UnixTransport`

```rust
pub struct UnixTransport {
    socket: PathBuf,
    host_header: String,       // "api.typesafe.ai" — the wrapper routes on it
    headers: HeaderMap,
}

impl ProviderTransport for UnixTransport {
    async fn post_json(&self, path: &str, body: &serde_json::Value)
        -> Result<serde_json::Value>
    {
        let stream = tokio::net::UnixStream::connect(&self.socket).await?;
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(conn);                       // drives the connection

        let uri = format!("http://{}{}", self.host_header, path);
        let req = hyper::Request::builder()
            .method("POST")
            .uri(uri)
            .header(hyper::header::HOST, &self.host_header)
            .header(hyper::header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(serde_json::to_vec(body)?)))?;
        let resp = sender.send_request(req).await?;
        let bytes = http_body_util::BodyExt::collect(resp.into_body()).await?.to_bytes();
        serde_json::from_slice(&bytes)?
    }
}
```

Details that will bite if skipped:

- **`Host` header is required.** The wrapper needs it to route (`api.typesafe.ai` vs
  `api.openai.com`), and HTTP/1.1 requires it anyway.
- **`Content-Length` only.** Send a `Full` body, never chunked — the existing `.json(&body)`
  calls produce a known length, so this is a straight port.
- **No connection pooling to start.** One connection per request is acceptable for
  decision/ingest traffic; add a pooled variant later if measurements justify it. State
  this explicitly so nobody "optimises" it prematurely.
- **Status code handling must not be lost.** `post_json` must surface non-2xx as an error
  carrying the status and body, because the existing retry logic distinguishes 429/5xx from
  401/403 (`llm-openai:192`). Return a typed error, not a string.

```rust
pub enum TransportError {
    Unreachable(std::io::Error),                    // socket missing / refused
    Http { status: u16, body: String },             // provider answered an error
    Decode(serde_json::Error),
}
```

## ADD — base URL scheme selection

One function, used by all three providers:

```rust
/// Build the transport from a configured base URL.
///
/// Accepts:
///   https://host/…            → Tcp
///   http://host:port/…        → Tcp
///   http+unix:///run/x.sock   → Unix (host = first path segment or an explicit override)
///   unix:/run/x.sock          → Unix (alias, same meaning)
pub fn transport_from_base(
    base_url: &str,
    host_header: &str,
    headers: HeaderMap,
) -> Result<Box<dyn ProviderTransport>>;
```

Recommendation from the architecture doc: **accept both spellings**, document
`http+unix://` because it reads as HTTP.

## ADD — instance identity header

```rust
/// Stable id for the wrapper to attribute requests. Sent on every provider call.
pub const INSTANCE_HEADER: &str = "X-Engram-Instance";
```

Set from `TransportConfig::instance_id` (WP-02). Rules:

- Sent on **every** outbound provider request, in both transports. On TCP it is harmless;
  on a socket it is the corroboration signal.
- Must match `[a-z0-9-]{1,32}` (validated at config load, 02).
- **The socket path is the authority, not this header.** A wrapper that trusts the header
  alone can be spoofed; §3.2 of the architecture doc explains why.
- If the wrapper answers `403` with a body mentioning a mismatch, do **not** retry — surface
  it as a configuration error in `status`.

## MODIFY — the three providers

Each becomes:

```rust
pub struct OpenAiLlmProvider {
    transport: Box<dyn ProviderTransport>,
    model: String,
    instance_id: String,
    // base_url/path kept only for building request paths, not for connecting
}
```

`chat_url()` / `embeddings_url()` become **paths** (`/v1/chat/completions`,
`/v1/embeddings`), not absolute URLs. That is the whole refactor: URL → path, client →
transport.

`SystemOneProvider` (WP-07) takes the same `Box<dyn ProviderTransport>`.

## ADD — no-egress guarantee for the image

- **Keys never enter the container in socket mode.** The wrapper injects them. Engram sends
  no `Authorization` header when `transport` is Unix and no key is configured. If both a key
  and a socket are configured, send the key and let the wrapper overwrite it — but document
  that this is for TCP deployments.
- **Embedding works over the socket too**, so the baked-model path (U4 in the architecture
  doc) is optional, not required.

## DO NOT

- **Do not** fork the provider crates for socket mode. One implementation, two transports.
- **Do not** add a `reqwest` Unix-connector dependency. `hyper` is already present.
- **Do not** use chunked request bodies.
- **Do not** omit the `Host` header.
- **Do not** collapse HTTP error statuses into a generic error — the retry policy depends on
  the distinction.
- **Do not** trust `X-Engram-Instance` as the only identity. It is corroboration.

## Tests

1. `transport_from_base` picks Unix for `http+unix://` and `unix:`, TCP for `http(s)://`,
   and errors on an unknown scheme with a message naming the value.
2. **Byte-parity:** the same chat/embeddings/systemone payload sent over a local TCP test
   server and over a Unix socket test server produces identical request bytes (capture the
   raw request in the test server).
3. `Host` header is present and equals the configured host in socket mode.
4. A `429` over the socket is retried; a `403` is not (assert call counts).
5. Socket missing → `Unreachable`, and the caller degrades (`degraded: true` on recall).
6. `X-Engram-Instance` present on every request, value from config.
7. No `Authorization` header is sent in socket mode when no key is configured.

## Acceptance

- [ ] identical payloads over both transports
- [ ] no new direct dependency
- [ ] status-code distinctions preserved
- [ ] socket mode needs no provider key inside the container
- [ ] embeddings work over the socket (no baked model required)

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
