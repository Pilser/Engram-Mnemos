# deploy/ — run Engram over sockets, no Docker, no wrapper

Two pieces, both stdlib-only Python:

| Path | What it is |
|---|---|
| `proxy/` | **Egress proxy.** The only thing holding provider keys. Listens on a unix socket and forwards provider-shaped paths upstream, injecting auth. |
| `test/` | **Harness.** Drives Engram's own socket and asserts the flow works end to end. |

This is the wrapper's job, minus containers. The point is to prove the air-gapped
contracts *before* building the wrapper:

```text
                 no keys here                         keys only here
  ┌────────────┐  AF_UNIX  ┌────────┐  HTTPS  ┌──────────────┐
  │   engram   │──────────►│ proxy  │────────►│ provider APIs│
  │  :sock     │  /v1/...  │ (py)   │         └──────────────┘
  └────────────┘           └────────┘
        ▲
        │ AF_UNIX  /cli, /status, /artifact
  ┌─────┴──────┐
  │ test/probe │
  └────────────┘
```

Engram never sees a provider key. If this works, the wrapper's design is sound; if it
does not, the wrapper would have inherited the bug.

## Why two sockets, not one

| Socket | Direction | Listener | Acceptor |
|---|---|---|---|
| Control (`MNEMOS_UNIX_SOCKET`) | inbound | **Engram** | `test/probe` (and later the wrapper) |
| Provider (`PROXY_SOCKET`) | outbound | **proxy** | Engram |

Different trust. The provider socket accepts only provider-shaped paths
(`/chat/completions`, `/embeddings`, `/v1/systemone`, `/v1/models`); everything else is
404. If the two were one socket, a container could reach another container's control
surface — the lateral-movement path the split exists to prevent.

## Quick start

```sh
cp deploy/.env.example deploy/.env      # then fill in keys
python3 -m deploy.proxy                 # terminal 1
MNEMOS_SETTINGS=deploy/.env ./bin/engram serve   # terminal 2
python3 -m deploy.test --socket /tmp/engram.sock  # terminal 3
```

See `README` in each subdirectory for the flags and what the assertions mean.
