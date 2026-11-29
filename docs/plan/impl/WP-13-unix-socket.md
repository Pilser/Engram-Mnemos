# WP-13 — Unix Socket (inbound)

**Wave:** D · **Owns:** `crates/mnemos-mcp-http`, `crates/mnemos-app` · **Depends on:** WP-12

**Produces:** `serve_on_unix`; stale-socket healing; optional no-TCP

---

## Why this is cheap

`serve_stream` is **already transport-generic**:

```rust
async fn serve_stream<S>(io: TokioIo<S>, services: &Services, token: Option<String>, peer: &str)
where S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin
```
`crates/mnemos-mcp-http/src/lib.rs:1029-1032`

TCP is assumed in exactly two places:

- `serve_on` takes a `TcpListener` and calls `accept()` (`:939-973`).
- The peer label is `peer.to_string()` from the TCP address (`:967`).

So this work order is **one new accept loop**, not a refactor.

---

## ADD — `serve_on_unix`

```rust
/// Serve all surfaces on a Unix domain socket.
///
/// Reuses `serve_stream` verbatim: same router, same services, same bearer
/// token, same `/cli` RPC and `/artifact/<id>` streaming.
pub async fn serve_on_unix(
    listener: tokio::net::UnixListener,
    protocol: ProtocolTools,
    cli: Arc<Cli>,
) -> mnemos_core::Result<()> {
    let token = mcp_token_from_env();
    let services = build_services(protocol, Arc::clone(&cli));
    loop {
        let (stream, _addr) = listener.accept().await.map_err(|err| {
            let failure = MnemosError::Http(format!("unix accept: {err}"));
            record_serve_error(&failure.to_string());
            failure
        })?;
        let services = services.clone();
        let token = token.clone();
        tokio::spawn(async move {
            serve_stream(TokioIo::new(stream), &services, token, "unix").await;
        });
    }
}
```

## ADD — bind with stale-socket healing

```rust
/// Bind a Unix socket, healing a stale one and refusing a live one.
pub fn bind_unix(path: &Path, mode: Option<u32>, group: Option<&str>)
    -> mnemos_core::Result<tokio::net::UnixListener>;
```

Protocol — order matters:

```text
1. create_dir_all(parent)                      // /run/engram
2. if path exists:
     match tokio::net::UnixStream::connect(path).await:
       Ok(_)  → a live daemon owns it → Err("socket in use: {path}")
       Err(e) if ECONNREFUSED | ENOENT → stale → remove_file(path)
       Err(e) → Err("cannot probe socket: {e}")   // do not unlink on an unknown error
3. UnixListener::bind(path)
4. chmod(path, mode) if Some
5. chgrp(path, group) if Some   (needs libc or a `chown`/`chgrp` syscall wrapper)
6. return the listener
```

**Do not unlink on an unrecognised error.** A permissions problem (EACCES) must surface,
not be "healed" by deleting a socket another process legitimately owns.

`chgrp` needs a syscall. Options: `std::os::unix::fs::chown` is unstable; use `libc::chown`
(one small unsafe block, contained) or shell out — **prefer `libc`**, and document the
`unsafe`. If the group is empty, skip entirely.

## ADD — startup wiring

`mnemos-app/src/main.rs:702-760` (`serve_forever`). Current shape: bind port → open storage
→ serve. New shape preserves the "bind before opening storage" guarantee for **both**
listeners:

```text
1. config load
2. bind TCP   (if tcp_enabled)
3. bind Unix  (if unix_socket set)        ← both before storage, so a second daemon
4. open storage                            fails at the bind, not after touching the DB
5. ensure_indexes
6. spawn serve_on(listener_tcp)    (if any)
7. spawn serve_on_unix(listener_unix) (if any)
8. await both / select
```

If both are disabled, refuse to start with a clear message — a daemon with no listener is
a silent misconfiguration.

## ADD — shutdown unlink

On graceful shutdown, remove the socket path. Implement by keeping the path in the serve
futures and unlinking after `select!` returns, or with a `Drop` guard:

```rust
struct SocketGuard(PathBuf);
impl Drop for SocketGuard {
    fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
}
```

SIGKILL leaves it behind — that is what step 2 of the bind protocol is for.

## ADD — client side

`try_daemon` (`main.rs:508-590`) reaches the daemon over TCP today. Add a Unix path driven
by `MNEMOS_SOCKET`:

```rust
async fn rpc_over_unix(socket: &Path, method: &str, path: &str, body: &[u8])
    -> Result<serde_json::Value>;
```

Implementation: `UnixStream::connect` → `TokioIo` → `hyper::client::conn::http1::handshake`
→ send `Request` → read body. `hyper` 1.11 is already a dependency; no new crate.

Only two calls need it: `POST /cli` and `GET /artifact/<id>`. Everything else already goes
through `/cli`.

> `reqwest` cannot dial a Unix socket, so do not try to reuse the existing HTTP client here.
> Write the ~50-line hyper client; it is less code than adding a connector dependency.

## MODIFY — `status`

Report the transport so a bad mount is diagnosable:

```json
{"transport": {"tcp": {"bound": "127.0.0.1:4545", "enabled": true},
               "unix": {"path": "/run/engram/engram.sock", "mode": "0660",
                        "live": true, "enabled": true},
               "instance_id": "engram-a1b2"}}
```

## DO NOT

- **Do not** write a second router or duplicate handlers.
- **Do not** unlink the socket on an unrecognised probe error.
- **Do not** open storage before binding all listeners.
- **Do not** start with zero listeners.
- **Do not** add `reqwest` Unix support via a new dependency when hyper is already there.

## Tests

1. **Parity:** one harness sends the same request set (`/health`, `/cli` ingest+recall,
   `/stats`, `/mcp/tools`, `GET /artifact/<id>`) over TCP and over a socket, and asserts
   equivalent responses.
2. Live socket → second start fails **before** storage opens (assert no "newer DB client"
   log line, and that the first daemon still works).
3. Stale socket (bind, then `remove_file` is wrong — simulate by killing the process) →
   restart succeeds.
4. `MNEMOS_TCP_ENABLED=0` → no listening TCP port (attempt `connect` fails), socket works.
5. Both disabled → startup error naming both env vars.
6. Mode is `0660` on the socket file after bind.
7. Graceful shutdown removes the socket path.
8. Client over `MNEMOS_SOCKET` returns identical JSON to the TCP client for `recall`.

## Acceptance

- [ ] endpoint parity across transports
- [ ] stale socket healed, live socket refused
- [ ] bind-before-storage preserved
- [ ] no duplicated routing code in the diff

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
