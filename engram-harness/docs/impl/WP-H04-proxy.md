# WP-H04 — Egress proxy

**Wave:** 2 · **Owns:** `crates/engram-harness-proxy/**` · **Depends on:** WP-H01 only

**Produces:** the provider socket, key injection, path allow-list, usage attribution

---

## Mission

The only process holding provider keys. A container dials this socket, the harness injects auth,
the provider answers. If the key ever exists inside a container, this WP has failed.

## Non-negotiables

1. **No key enters a container.** Injected outbound, never accepted inbound.
2. **Dumb and fast.** No retry, no cache, no reinterpretation. Engram owns retry and circuit
   breaking; two retry layers multiply traffic on an outage.
3. **Relay the status.** A `401` forwarded as `502` sends Engram's retry logic the wrong signal.
4. **Explicit path allow-list.** This socket is not an open relay with the deployment's key.
5. **Log identity and usage, never content.** Hashes and counts, not text.

## Dependencies

`engram-harness-domain`, `hyper`, `http-body-util`, `tokio`, `serde_json`, `thiserror`.

The transport seam already exists in Engram (`mnemos-decision-gateway::transport_from_base`),
accepting `http://`, `https://`, `http+unix://`, `unix:`. **Do not write a second socket client** —
reuse that shape. This crate is the *server* side of it.

## ADD — listener

```rust
pub struct ProxyConfig {
    pub socket: PathBuf,
    pub mode: u32,
    pub chat: Option<Upstream>,
    pub embeddings: Option<Upstream>,
    pub decisions: Option<Upstream>,
    pub timeout: Duration,
}

/// Bind the provider socket. Refuses a live one, heals a stale one.
pub fn bind(cfg: &ProxyConfig) -> Result<UnixListener, ProxyError>;
```

Protocol, in order — order matters:

```text
1. create_dir_all(parent)
2. if path exists: connect-probe
     Ok        → Err("socket in use")       ← never steal a running proxy
     ECONNREFUSED | ENOENT → remove_file    ← stale
     anything else → Err("cannot probe")    ← do not unlink on EACCES
3. UnixListener::bind
4. chmod(mode)  — 0600, owner only; a group-writable socket spends the budget
```

## ADD — routing

```rust
/// Path suffix -> owning upstream. Matched on the tail because Engram sends the base path too.
pub const ROUTES: &[(&str, &str)] = &[
    ("/chat/completions", "chat"),
    ("/embeddings",       "embeddings"),
    ("/v1/systemone",     "decisions"),
    ("/v1/models",        "decisions"),
];

/// `Some("chat")` for an allowed path, else `None`.
pub fn owner(path: &str) -> Option<&'static str>;
```

Anything else is `404` with the allow-list in the body. The list is explicit and short.

## ADD — upstream resolution

```rust
/// Prefix-shaped: `https://api.openai.com/v1` + `/chat/completions`.
/// Endpoint-shaped: every decision goes to one URL, path ignored.
pub fn resolve(&self, path: &str) -> Option<String>;
```

The bug to avoid, twice fixed in the prior art: a deployment naming its endpoint as the base
(`.../v1/decisions`) must not get `.../v1/decisions/v1/systemone` appended. That 404s and looks
exactly like a provider outage.

## ADD — identity

```rust
/// The socket path is the authority. The header must agree, or the request is refused.
pub fn identity(socket_peer: &PeerIdentity, header: Option<&str>) -> Result<InstanceId, ProxyError>;
```

`X-Engram-Instance` is caller-supplied, so it is **corroboration, not authority**. With one
socket per instance the path decides; the header decides whether to reject. A mismatch is a
`403` naming the disagreement — and Engram must not retry it.

## DO NOT

- Do not buffer a whole response to inspect it. Stream where the protocol allows.
- Do not retry. Do not cache. Do not rewrite a body.
- Do not accept an arbitrary path, even with a valid key.
- Do not log a request or response body.

## Tests

1. `owner` accepts all four suffixes, rejects `/v1/decisions` and `/admin`.
2. `resolve` on a prefix base yields one slash; on an endpoint base yields the endpoint unchanged.
3. `// invariant: I-6` a fake upstream records the injected `Authorization`; the inbound request
   carried none.
4. A `401` from upstream is relayed as `401`, not rewritten.
5. A live socket is refused; a stale one is healed; `EACCES` is **not** healed.
6. `chmod` is `0600` after bind.

## Acceptance

- [ ] no key in any container, proven by a relay test
- [ ] status codes preserved end to end
- [ ] allow-list rejects everything outside four suffixes
- [ ] `401` is not retried by the proxy

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
