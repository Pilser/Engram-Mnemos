# engram-harness/deploy

Runtime configuration and the verification harness. Nothing here is compiled into the binary.

| Path | What it is |
|---|---|
| `.env.example` | Every env var the harness reads. Copy to `.env` and fill in. |
| `test/` | The end-to-end harness from WP-H07, plus the fake Docker script. |
| `bin/` | **Git-ignored.** A locally built binary lands here. CI rebuilds it. |

## Quick start

```sh
cp engram-harness/deploy/.env.example engram-harness/deploy/.env
# fill in provider keys — they stay in this file, which only the harness reads
cargo run -p engram-harness-app -- --config engram-harness/deploy/.env
```

Then, from another terminal:

```sh
curl -s localhost:8787/instances
curl -s -XPOST localhost:8787/instances \
  -H 'content-type: application/json' \
  -d '{"external_id":"550e8400e29b41d4a716446655440000"}'
```

## The id rule

`external_id` is a **UUID with the dashes removed** — 32 lowercase hex characters. A dashed
UUID is refused with `422 invalid_instance_id`, on purpose, because Engram would silently fall
back to a constant identity instead of failing. See
[`../docs/contracts/external-id.md`](../docs/contracts/external-id.md).

## Why no keys in the container

```
external service ──HTTP──► portal ──unix──► container
                             │
                             └── unix provider.sock ──HTTPS──► provider
```

The container dials `http+unix:///run/wrap/<id>.sock` for chat, embeddings, and decisions, and
holds an **empty** API key. The harness injects auth on the way out. A container escape leaks no
credential.

## Not tracked

`bin/`, `target/`, and `.env` are excluded by the root `.gitignore`. Everything else in this
folder — including `.env.example` and `test/` — is tracked in the Engram repo.
