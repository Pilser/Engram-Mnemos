# WP-12 — Surfaces

**Wave:** D · **Owns:** `mnemos-app`, `mnemos-mcp-http`, `mnemos-mcp-tools`, `mnemos-mcp-protocol`, `mnemos-mcp-server` · **Depends on:** WP-04..WP-11

**Produces:** Every new verb on CLI + HTTP + MCP, one code path

---

## Rule: every surface is a thin wrapper

`Cli` (in `mnemos-cli`) is the single source of behaviour. Every transport calls a `Cli`
method. **No surface contains business logic** — that is how the four transports stay
consistent, and it is already true today (`mnemos-mcp-http/src/lib.rs:592-605` maps a path
to a command name, then calls the same executor).

If a new route needs logic that does not exist in `Cli`, add the `Cli` method first.

---

## A. CLI commands (all new)

```sh
# order / feed            (03, 05)
engram feed <document_id> [--from N] [--limit N]
engram recall "<query>" --within <document_id> [--window 2]

# documents               (WP-09)
engram document create --title "..." [--description ...] [--domain d] [--source-artifact id]
engram document info <id>
engram document forget <id> [--hard]
engram ingest "<chunk>" --document <id> [--at N] [--attach <artifact_id>[:caption]]...

# artifacts               (WP-06)
engram attach <path> --describe "..." [--title ...] [--domain d] [--kind k]
                     [--tag t]... [--link-url URL] [--link-path PATH]
                     [--attach-engram id]... [--supersedes id]
engram find "<query>" [--limit 5] [--domain d]... [--kind k] [--tag t] [--cross-domain]
engram find --sha <sha256>
engram artifact info <id> [--with-text]
engram artifact check
engram artifact gc [--dry-run]

# graph mutation          (WP-05)
engram link <from> <to> --as <label> [--caption "..."] [--ord N]
engram unlink <from> <to> --as <label> [--edge-id N]
engram links <id>
engram update <id> [--title ...] [--description ...] [--domain ...] [--tag t]...
engram forget engram|document|artifact <id> [--hard] [--delete-bytes] [--force]

# domains                 (07)
engram domain add|list|review|promote
```

### `usage()` vs `usage_all()`

`crates/mnemos-app/src/main.rs:357-404`. The agent-facing `usage()` currently lists 6
commands. It must stay **short enough to read**. Recommended split:

- `usage()` (agent): `ingest`, `recall`, `reward`, `consolidate`, `stats`, `status`, plus
  one line pointing at `find`/`attach`/`feed` as "memory + files".
- `usage_all()` (operator): everything.

Do not let `usage()` exceed ~12 lines. An agent that has to read 40 lines of help to find
`ingest` is a worse agent.

### Ops identity

Every new command forwards through `try_daemon` (`:508`). Add each to the `forwardable`
match at `:896-913` — a command that silently opens the embedded DB locally while the
daemon runs causes the "detected newer DB client" failure.

## B. HTTP mirror

`crates/mnemos-mcp-http/src/lib.rs:592-605` (`mirror_command`) + `mirror_help` (`:608-630`).

```rust
"/feed"            => Some("feed"),
"/find"            => Some("find"),
"/attach"          => Some("attach"),
"/document"        => Some("document"),
"/link"            => Some("link"),
"/update"          => Some("update"),
"/forget"          => Some("forget"),
"/artifact/info"   => Some("artifact_info"),
"/artifact/gc"     => Some("artifact_gc"),
"/artifact/check"  => Some("artifact_check"),
"/domain"          => Some("domain"),
```

**Special case — `GET /artifact/<id>` is binary, not JSON.** It cannot go through
`mirror_command`, which wraps everything in `{"ok":..,"data":..}`. Add it to
`handle_local`-style dispatch **before** the mirror check, in `handle_request`
(`:717-760`), and document the exception in `mirror_help`. A JSON envelope around bytes is
the one thing that would make downloads awkward for agents.

Order in `handle_request` matters:

```text
1. auth
2. /health, /cli
3. GET /artifact/<id>          ← binary, before the mirror
4. mirror_command(...)          ← JSON mirrors
5. /tools
6. /telemetry*
7. rmcp services (/mcp*)
8. 404
```

## C. MCP tools

`crates/mnemos-mcp-tools/src/lib.rs` — one tool per `Cli` method.

| Tool | Params | Returns |
|---|---|---|
| `engram_attach` | `path?`, `content_base64?`, `description`, `title?`, `domain?`, `kind?`, `tags?`, `attach_engram?` | `{artifact_id, deduped}` |
| `engram_find` | `query?`, `sha256?`, `limit?`, `domain?`, `kind?`, `tag?`, `cross_domain?` | `{results:[…]}` |
| `engram_artifact` | `artifact_id`, `with_text?` | metadata + `url` |
| `engram_document` | `op`, `title?`, `document_id?`, `keep_chunks?` | `{document_id, title, chunk_count, next_ord}` |
| `engram_feed` | `document_id`, `from?`, `limit?` | `{chunks:[{ord,engram_id,text,artifacts}]}` |
| `engram_link` | `from_id`, `to_id`, `label`, `caption?`, `ord?`, `remove?` | `{linked, edge_id?}` |
| `engram_update` | `id`, `title?`, `description?`, `domain?`, `tags?` | `{updated, reembedded}` |
| `engram_forget` | `kind`, `id`, `hard?`, `delete_bytes?` | `{deleted, bytes_deleted, refused_reason?}` |

Two-layer help (`:357-425`) needs an entry for each.

**`engram_artifact` must never return bytes.** It returns `url`. Bytes go over HTTP because
MCP tool results are JSON — base64 in a tool result is exactly the bloat this plan avoids.

## D. Protocol tools

`crates/mnemos-mcp-protocol/src/lib.rs` — four tools today (`:326-450`). Add nothing here
unless it is genuinely a *protocol* concern. `find`/`attach` belong in tools, not protocol.

**Do fix the dead params**: `recall`'s `type` and `since` are accepted and ignored
(`:335-336`). Either implement them (`recall.filter` decision from 09, or a plain
`engram_type` / `timestamp` predicate — the latter is cheaper and needs no API) or remove
them from the schema. A documented-but-ignored parameter is a lie in the tool description.

## E. `/tools` catalog

`tools_catalog()` (`:134-155`) lists every endpoint and tool. It must match reality or
agents will call routes that 404. Add each new route/tool, and add a test that compares the
catalog against `mirror_command` so they cannot drift.

## DO NOT

- **Do not** put logic in a route handler.
- **Do not** wrap binary downloads in the JSON envelope.
- **Do not** return bytes from an MCP tool.
- **Do not** expand `usage()` past ~12 lines.
- **Do not** add a command without adding it to `forwardable`.
- **Do not** leave `type`/`since` documented-but-ignored.

## Tests

1. Catalog drift: every `mirror_command` path appears in `tools_catalog`, and vice versa.
2. `forwardable` coverage: a table test asserting every non-process `Command` variant is
   forwarded (compile-time exhaustiveness where possible, a `match` with no `_` arm).
3. Round-trip parity: the same operation over CLI JSON-RPC and over `/mcp/tools` returns
   equivalent payloads (a small table of ops).
4. `GET /artifact/<id>` returns `Content-Type` from the artifact and does **not** contain
   `"ok":` in the body.
5. `engram_artifact` result JSON contains a `url` and no field longer than
   `inline_text_bytes`.
6. Help coverage: every tool name has a `help_*` entry (assert against a list).

## Acceptance

- [ ] one code path per operation
- [ ] catalog matches routes
- [ ] binary download is binary
- [ ] no tool returns bytes
- [ ] no documented-but-ignored parameter remains

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
