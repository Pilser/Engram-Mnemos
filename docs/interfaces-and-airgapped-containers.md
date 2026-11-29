# Interfaces & Air-gapped Containers — Unix Socket, Docker, No Outbound

Status: **proposal, not implemented**.

Companion to `docs/documents-artifacts-and-feed.md` (order, artifacts, graph mutation) and
`docs/multi-domain-and-decision-architecture.md` (domains, decision gateway).

This doc answers three things:

1. Add a **Unix domain socket** interface so the daemon is reachable inside a container
   without publishing a TCP port.
2. Make the daemon work in a container with **no outbound network at all**, while LLM and
   decision calls still happen.
3. Keep it from becoming a second, divergent API surface.

---

## 1. Verified current state

| Fact | Evidence |
|---|---|
| `serve_stream` is already generic over the transport: `S: AsyncRead + AsyncWrite + Unpin` | `crates/mnemos-mcp-http/src/lib.rs:1028-1032` |
| The HTTP/1 connection is built with hyper on that IO; no TCP-specific code in the handler | `:1062-1066` |
| Only `serve_on` assumes TCP: it takes `tokio::net::TcpListener` and calls `accept()` | `:936-973` |
| Peer address is only used for a log label (`peer.to_string()`) | `:967`, `:1066` |
| All routes are already transport-agnostic (`/mcp`, `/mcp/tools`, `/mcp/cli`, `/cli`, `/health`, `/tools`, `/telemetry*`) | `:60-96` |
| Bind is `MNEMOS_MCP_HOST:MNEMOS_MCP_PORT` (default `127.0.0.1:4545`) | `:153-170` |
| Both LLM and embedding providers are `reqwest` HTTP clients | `mnemos-llm-openai/Cargo.toml:10`, `mnemos-embedding-openai/Cargo.toml:10` |
| Local embeddings download from the Hugging Face Hub on first use (`TextEmbedding::try_new`) | `mnemos-embedding-local/src/lib.rs:19-26,102-111` |
| `dotenvy` loads `.env` next to the binary and in CWD | `mnemos-app/src/main.rs:35-42` |

The important one is the first row: **the request router does not know or care that the
transport is TCP.** A Unix socket is a new accept loop, not a refactor.

---

## 2. Unix socket interface

### 2.1 Minimal change

`serve_stream` already accepts anything `AsyncRead + AsyncWrite`. Add one function beside
`serve_on`:

```rust
pub async fn serve_on_unix(
    listener: tokio::net::UnixListener,
    protocol: ProtocolTools,
    cli: Arc<Cli>,
) -> mnemos_core::Result<()> {
    let services = build_services(protocol, cli);
    let token = mcp_token_from_env();
    loop {
        let (stream, _addr) = listener.accept().await.map_err(/* ... */)?;
        let services = services.clone();
        let token = token.clone();
        tokio::spawn(async move {
            // Identical handler path; the peer label is the socket path.
            serve_stream(TokioIo::new(stream), &services, token, "unix").await;
        });
    }
}
```

Everything above `serve_stream` is shared: same router, same services, same bearer token,
same `/cli` RPC, same `/artifact/<id>` byte streaming. **No duplicated endpoint logic.**
That is the whole point — one implementation, two transports.

### 2.2 Activation and paths

```text
MNEMOS_UNIX_SOCKET=/run/engram/engram.sock     # unset = disabled (default)
MNEMOS_UNIX_SOCKET_MODE=0660                   # chmod after bind
MNEMOS_UNIX_SOCKET_GROUP=engram                # optional chgrp
MNEMOS_TCP_ENABLED=1                           # 0 = Unix only, no TCP listener at all
```

Startup rules, in order:

1. Create the parent directory if missing (`/run/engram`).
2. If the socket path **exists**: probe it with a `connect()`.
   - Connects → a live daemon owns it → **refuse to start** (same protection as the port
     bind today, `main.rs:886-889`).
   - `ECONNREFUSED` → stale socket from a killed process → `unlink` and continue.
3. `UnixListener::bind`, then `chmod`/`chgrp` per config.
4. On graceful shutdown, `unlink` the path. (If the process is SIGKILLed, step 2 heals it.)

`engram status` should report the socket path, its mode, and whether it is live.

### 2.3 Client side

The CLI must be able to talk to the socket instead of TCP:

```text
MNEMOS_SOCKET=/run/engram/engram.sock   # if set, the thin client uses it; overrides host/port
```

Since the daemon speaks HTTP/1 over the socket, the client is a normal HTTP client with a
custom connector. Two options, in order of preference:

| Option | Cost | Verdict |
|---|---|---|
| `hyper` client over `TokioIo<UnixStream>` (workspace already has `hyper`) | ~40 lines, no new dep | **preferred** |
| `reqwest` + `hyper-util` unix connector | new dependency | avoid |
| Hand-rolled HTTP/1 request writer | fragile, no chunked bodies | no |

The client needs only `POST /cli` and `GET /artifact/<id>`, both of which the existing
`try_daemon` path already shapes as JSON-over-HTTP.

### 2.4 Why a socket and not "just publish the port"

- No port is reachable from outside the container, so there is nothing to accidentally
  expose.
- Filesystem permissions (`0660` + a group) become the auth boundary, which is what
  Docker and systemd users actually manage.
- No TCP stack involvement → no `SO_REUSEADDR` races, no ephemeral port exhaustion.
- The bearer token still works and is still optional, so both can be combined.

### 2.5 What this does **not** change

- `serve_stream` and every route stay single-source.
- The `/mcp*` rmcp services are untouched — MCP clients that need a URL still use TCP.
- Nothing about the storage layer, artifacts, or the decision gateway changes.

---

## 3. No outbound network: Engram calls out through a wrapper

You are right, and an earlier draft of this section was wrong. There is **no pending
queue, no inversion, no host polling**. The flow stays exactly what it is today:

```
engram  --HTTP-->  something  --HTTPS-->  provider
```

The only change is **what `something` is** and **how engram reaches it**: instead of
`reqwest` dialling `https://api.typesafe.ai` over TCP, it dials a **Unix socket** where a
**wrapper** is listening. The wrapper does the real outbound call. Engram never needs
egress; the container needs no route. Same synchronous request/response, same code shape,
same timeout semantics.

```text
┌──────── container: no egress ────────┐   ┌──── host: egress ────────────────┐
│ engram serve                          │   │  wrapper (sidecar)               │
│   decisions ─┐                        │   │    listens /run/wrap/llm.sock    │
│   embeddings ┤ HTTP/1 over AF_UNIX    │   │    ⤷ HTTPS api.typesafe.ai       │
│              └────────────────────────┼───┤    ⤷ HTTPS api.openai.com        │
│   X-Engram-Instance: engram-a1b2      │   │    identifies caller by that hdr │
└───────────────────────────────────────┘   └──────────────────────────────────┘
```

Why this still stays "configurable, not special-cased": the provider registry from the
decision doc already takes a `base_url`. A Unix target is just another value of it.

### 3.1 The transport seam

Today both provider crates hardcode a `reqwest::Client`:

- `mnemos-llm-openai/src/lib.rs:10,24,84-86,109,192`
- `mnemos-embedding-openai/src/lib.rs:12,26,74-76`

Introduce one small trait and two impls, so the call site never changes:

```rust
#[async_trait]
pub trait ProviderTransport: Send + Sync {
    /// POST `path` with a JSON body, return the JSON response.
    async fn post_json(&self, path: &str, body: &serde_json::Value) -> Result<serde_json::Value>;
}

pub struct TcpTransport  { client: reqwest::Client, base: String, headers: HeaderMap }
pub struct UnixTransport { /* hyper client over UnixStream */ socket: PathBuf, base_headers: HeaderMap }
```

`base_url` decides which one is built:

| `OPENAI_BASE_URL` / provider `base_url` | Transport |
|---|---|
| `https://…` or `http://host:port` | `TcpTransport` (today's behaviour) |
| `http+unix:///run/wrap/llm.sock` or `unix:/run/wrap/llm.sock` | `UnixTransport` |

This keeps the existing HTTP providers **fully intact** — no fork, no rewrite. Adding the
socket is a new `base_url` scheme, and the model API is configured the same way it already
is.

> Implementation note: `reqwest` cannot dial a Unix socket. The `UnixTransport` uses
> `hyper` 1.11 + `TokioIo<UnixStream>`, both already in `Cargo.lock`
> (`hyper-util` 0.1.20 is present transitively). ~60 lines, no new direct dependency.
> It must also honour `Content-Length` framing only — no chunked request bodies — which is
> what the existing `.json(&body)` calls produce anyway.

### 3.2 Instance identity: the wrapper must know *which* engram

This is the part you asked about, and it needs to be explicit. A wrapper multiplexing
several containers has to answer "which instance is this request from", so it can apply
per-instance policy (budget, model, rate limit, redaction) and attribute usage.

Three identity mechanisms, and only one of them is trustworthy on its own:

| Mechanism | Strength | Use |
|---|---|---|
| **`X-Engram-Instance` request header** set from env | advisory | always sent |
| **Socket path per instance** (`/run/wrap/<id>.sock`) | strong — the path *is* the identity | recommended for multi-instance |
| **`SO_PEERCRED` / peer pid-uid-gid** on the socket | strong, unforgeable | Linux only, good for audit |

Recommendation: **all three, with the socket path as the authority.**

```text
container A: MNEMOS_INSTANCE_ID=engram-a1b2   MNEMOS_LLM_SOCKET=/run/wrap/engram-a1b2.sock
container B: MNEMOS_INSTANCE_ID=engram-c3d4   MNEMOS_LLM_SOCKET=/run/wrap/engram-c3d4.sock
wrapper:     one listener per socket, so the id is implied by the connection;
             the X-Engram-Instance header must agree, or the request is rejected.
```

Why not trust the header alone: it is caller-supplied, so two containers can claim the same
id and a compromised container can claim a privileged one. The **socket path** is chosen by
the volume mount (whoever mounted it decided the identity), and `SO_PEERCRED` backs it up
inside the kernel. Sending the header too makes logs greppable and lets the wrapper detect a
mismatch — which is a real signal, not decoration.

For a **single** container, an id is still worth setting: it appears in every wrapper log
line and every usage record, so cost attribution does not start at zero the day a second
instance appears.

```text
# wrapper config (illustrative)
[[instance]]
id              = "engram-a1b2"
socket          = "/run/wrap/engram-a1b2.sock"
allowed_models  = ["jev-latest"]
monthly_budget  = 5.00
allow_private   = true
redact          = ["api_key", "password"]
```

### 3.3 What the wrapper sees and does

The wrapper is a normal reverse proxy for these two surfaces:

| Engram wants | Wrapper route | Wrapper does |
|---|---|---|
| `POST /v1/systemone` | → `https://api.typesafe.ai/v1/systemone` | inject `Authorization: Bearer $TYPESAFE_API_KEY`, log `{instance, model, usage, cost}` |
| `GET  /v1/models` | → `https://api.typesafe.ai/v1/models` | pass through, cache briefly |
| `POST /v1/chat/completions` | → provider | inject key, apply model allow-list |
| `POST /v1/embeddings` | → provider | inject key, count tokens |

Three rules that make this safe rather than convenient:

1. **No key ever enters the container.** `TYPESAFE_API_KEY`, `OPENAI_API_KEY` live in the
   wrapper's environment only. Engram sends no auth header at all in this mode, or sends a
   throwaway value the wrapper overwrites. A container escape then leaks no credentials.
2. **Egress allow-list lives in the wrapper**, not in the container's firewall. That is one
   place to audit, and it is outside the blast radius.
3. **The wrapper can refuse.** Over budget, model not allowed, private data flagged → return
   `4xx` with a clear body. Engram already treats provider failure as degraded recall
   (decision doc §B4), so a refusal is handled, not fatal.

### 3.4 Failure semantics (unchanged shape, new reason)

| Condition | Engram behaviour |
|---|---|
| Wrapper socket missing / refused | provider unreachable → **degraded**, CRR-only recall, ingest still writes |
| Wrapper returns 429 / 5xx | existing retry + circuit breaker per provider (decision doc §B4) |
| Wrapper returns 401/403 (bad instance id) | **do not retry**; surface as config error in `status` — retrying a mis-identified instance just burns budget |
| Wrapper slow | existing timeout budget per recall class |

The one new requirement: `status` must report `provider.transport = "unix"`,
`provider.instance_id`, and the last wrapper error, so a missing mount is diagnosable
without reading container logs.

### 3.5 Embeddings work the same way

`EMBEDDING_BASE_URL=http+unix:///run/wrap/llm.sock` reuses the same `UnixTransport`, so
**embeddings need no offline model and no baked cache** when a wrapper is present. The
baked-model path (`HF_HUB_OFFLINE=1`) remains a fallback for deployments that want zero
external calls at all, not a requirement of this design.

## 4. Implementation plan

### Phase U1 — Unix socket for the daemon (inbound)

- `serve_on_unix` beside `serve_on`, reusing `serve_stream` unchanged.
- `MNEMOS_UNIX_SOCKET`, `_MODE`, `_GROUP`, `MNEMOS_TCP_ENABLED`.
- Stale-socket probe + unlink; live-socket refusal; unlink on shutdown.
- CLI client: hyper-over-UnixStream for `POST /cli` and `GET /artifact/<id>`.

**Accept:** every existing endpoint answers identically over TCP and over the socket (one
test harness runs the same request set against both); starting a second daemon on a live
socket fails *before* opening storage; killing the first daemon and restarting succeeds
(stale socket healed); `MNEMOS_TCP_ENABLED=0` leaves no listening TCP port.

### Phase U2 — Provider transport seam (outbound via wrapper)

- `ProviderTransport { Tcp, Unix }` behind `mnemos-llm-openai` and
  `mnemos-embedding-openai`; `reqwest` stays for `Tcp`, hyper-over-`UnixStream` for `Unix`.
- `base_url` scheme decides the transport (`http+unix://` / `unix:`).
- `MNEMOS_INSTANCE_ID` → `X-Engram-Instance` on every provider request.
- `status` reports transport, instance id, and last wrapper error.

**Accept:** the same `/v1/systemone` and `/v1/embeddings` payload succeeds over TCP and over
a Unix socket byte-identically; a wrong `X-Engram-Instance` on a mismatched socket is
rejected without retry; deleting the socket yields degraded recall, not a hang.

### Phase U3 — Wrapper-side reference implementation (out of tree)

A small reference wrapper is worth shipping as an example, not as a dependency: it proves
the contract and gives operators something to copy.

- One listener per instance socket; `SO_PEERCRED` check; header/socket agreement.
- Route table for `/v1/systemone`, `/v1/models`, `/v1/chat/completions`, `/v1/embeddings`.
- Key injection, model allow-list, per-instance budget, JSON usage log.

**Accept:** two containers with different `MNEMOS_INSTANCE_ID` hit two sockets and the
wrapper attributes usage separately; a container claiming another instance's id over the
wrong socket is refused; no provider key is readable inside either container.

### Phase U4 — Offline embeddings as an optional fallback

Only needed when there is *no* wrapper and *no* egress. Not required by U2.

- Offline/baked-cache mode for `LocalEmbeddingProvider` (`HF_HUB_OFFLINE=1`).
- CI test with a denied-egress harness asserting no network syscall on init.

**Accept:** the image runs `ingest` → `recall` with `--network none` and a baked model,
using `EMBEDDING_PROVIDER=local` instead of the wrapper.

---

## 5. Decisions this doc is making (and the alternatives rejected)

1. **One router, two transports.** Rejected: a separate Unix-socket server implementation.
   It would immediately diverge on auth, `/artifact` streaming, and telemetry.
2. **The daemon stays the client; it just dials a socket.** Rejected: inverting the flow
   with a pending-decision queue — it makes ingest asynchronous and blocks embedding, when
   a synchronous proxy achieves the same isolation with no semantic change.
3. **The wrapper owns the credentials.** Rejected: keys in the container with an egress
   allow-list, which leaks secrets to anything that can read the container's env.
4. **Socket path is the instance authority; the header is corroboration.** Rejected:
   trusting `X-Engram-Instance` alone, which any container can forge.
5. **Keep the existing HTTP providers intact.** Rejected: forking them for socket mode,
   which would double the maintenance surface for zero behavioural gain.

---

## 6. Open questions

1. **`base_url` scheme spelling.** `http+unix:///run/wrap/llm.sock` vs `unix:/run/wrap/llm.sock`.
   (Recommendation: accept both, emit `http+unix://` in docs because it reads as HTTP.)
2. **One socket per instance, or one socket + header?** (Recommendation: per-instance
   socket — it is the only unforgeable id, and the mount already decides it.)
3. **Does the wrapper terminate retries, or does Engram?** (Recommendation: Engram keeps its
   retry/circuit breaker; the wrapper should be dumb and fast so retry policy stays in one
   place per provider.)
4. **Instance id format.** Free-form vs a constrained slug, and whether it should default to
   the container hostname. (Recommendation: constrained `[a-z0-9-]{1,32}`, default hostname.)
5. **Socket path discovery for MCP clients.** Do MCP clients accept a Unix socket, or do they
   all need a TCP URL? If all need TCP, keep `MNEMOS_TCP_ENABLED=1` on loopback only.
