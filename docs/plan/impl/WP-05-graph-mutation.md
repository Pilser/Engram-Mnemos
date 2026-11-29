# WP-05 — Graph Mutation

**Wave:** B · **Owns:** `crates/mnemos-storage` (helpers), `crates/mnemos-cli`, `crates/mnemos-app` · **Depends on:** WP-01

**Produces:** link/unlink/update/forget over existing SDK primitives

---

## Verified primitives (vendored SDK)

| Need | Primitive | Where |
|---|---|---|
| Update a property | `set_property(name, value)` | `ast/traversal.rs:2309` |
| Remove a property | `remove_property(name)` | `:2318` |
| Delete a node + incident edges | `.drop()` | `:2323` |
| Drop all edges to a node | `drop_edge(to)` | `:2328` |
| Drop edges of one label | `drop_edge_labeled(to, label)` | `:2333` |
| Drop a specific edge | `drop_edge_by_id(EdgeRef::id(..))` | `:2345` |
| Drop edges only (keep nodes) | `e(..).drop()` | `:2357` |
| Node delete cascades edges | `delete_elements(edges, nodes, ..)` | `mutation/ops.rs:344-376` |
| Edge id + endpoints projection | `edge_properties()` → `$id`, `$from`, `$to` | `projection/rows.rs:270-320` |

**IDs are permanent.** The allocator is a monotonic lease that never consults deleted rows
(`id_allocator.rs:4-24,152-206`), and monotonic-under-concurrency is an existing test
(`:1150-1170`). So an id in a URL or an agent's notes can never resolve to a *different*
node after a delete. That is a real safety property — state it in the docs and do not add
UUIDs.

---

## ADD — `mnemos-storage` mutation helpers

Thin, typed wrappers so callers never hand-build traversal strings. Each label needs its
own `#[query]` because labels must be static.

```rust
/// Set one or more properties on a node in a single write.
#[query]
fn set_node_properties(node_id: i64 /* + one fn per field-set, or a JSON blob */);
```

Two viable shapes; pick one and be consistent:

- **A. One `#[query]` per mutation site** (`set_artifact_title`, `set_artifact_description`,
  …). Verbose but fully typed and greppable.
- **B. A single `set_properties_json(node_id, json: String)`** that parses in Rust and
  builds the `set_property` chain dynamically. Fewer fns, but property names become runtime
  strings — which the DSL supports (`set_property(impl Into<String>, …)`) but which loses
  compile-time checking.

**Recommendation: A** for the small, fixed set of mutable fields (title, description,
domain, tags), because each one has a validation rule anyway. Use B only for tags.

```rust
#[query] fn set_artifact_title(artifact_id: i64, title: String);
#[query] fn set_artifact_description(artifact_id: i64, description: String);
#[query] fn set_artifact_domain(artifact_id: i64, domain: String);
#[query] fn set_document_title(document_id: i64, title: String);
#[query] fn set_document_description(document_id: i64, description: String);
#[query] fn set_engram_domain(engram_id: i64, domain: String);

// generic edge ops (label is a param only where the DSL allows an enum; else one fn each)
#[query] fn link_attached_to(from_id: i64, to_id: i64, caption: String, ord: i64);
#[query] fn unlink_attached_to(from_id: i64, to_id: i64);
#[query] fn unlink_attached_to_one(edge_id: i64);
#[query] fn link_related_to(from_id: i64, to_id: i64, confidence: f64);
#[query] fn link_supersedes(from_id: i64, to_id: i64);
#[query] fn link_references(from_id: i64, to_id: i64);

#[query] fn drop_node(node_id: i64);                 // cascades incident edges
#[query] fn drop_edge_to(from_id: i64, to_id: i64);  // any label
#[query] fn drop_edge_labeled_to(from_id: i64, to_id: i64, label: String);
#[query] fn list_edges_for(node_id: i64);            // $id, $from, $to, label, props
```

`list_edges_for` is the one that makes "remove Figure 6, keep Figure 1" possible: two
`AttachedTo` edges between the same pair are only distinguishable by edge id.

```rust
#[query]
fn list_edges_for(node_id: i64) {
    let _ = &node_id;
    read_batch()
        .var_as("out", g().n(NodeRef::param("node_id")).out_e(None::<String>).edge_properties())
        .var_as("in",  g().n(NodeRef::param("node_id")).in_e(None::<String>).edge_properties())
        .returning(["out", "in"])
}
```

## ADD — CLI facade surface

```rust
// mnemos-cli
pub async fn link(&self, from: u64, to: u64, label: &str, caption: &str, ord: i64)
    -> Result<LinkOutcome>;         // LinkOutcome { linked: bool, already: bool, edge_id: Option<u64> }
pub async fn unlink(&self, from: u64, to: u64, label: &str, edge_id: Option<u64>)
    -> Result<bool>;
pub async fn links(&self, id: u64) -> Result<Vec<EdgeInfo>>;
pub async fn update(&self, target: UpdateTarget, patch: UpdatePatch)
    -> Result<UpdateOutcome>;       // { updated: bool, reembedded: bool }
pub async fn forget(&self, target: ForgetTarget, opts: ForgetOptions)
    -> Result<ForgetOutcome>;       // { deleted: bool, bytes_deleted: bool, refused: Option<String> }
```

### `link` is idempotent

```text
1. list_edges_for(from) → does (to, label) already exist?
2. if yes and caption matches → { linked: true, already: true }
   if yes but caption differs → still allow (this is how one file gets two captions),
   BUT refuse an exact (to, label, caption) duplicate.
3. ord: default = max(existing ord for that from+label) + 1
4. write the edge
```

Duplicate edges are the one thing that genuinely rots a graph, and the DSL has no unique
constraint on edges — so this check is ours, and it must be a test.

### `update` rules

| Field | Allowed on | Notes |
|---|---|---|
| `title`, `description` | Artifact, Document | changing either triggers **one** re-embed for Artifact |
| `domain` | Artifact, Engram, Document | also rewrites `InDomain` (add new, drop old) |
| `tags` | Artifact | no re-embed if `description` unchanged? **Yes re-embed** — tags are part of the embedded text |
| `sha256` | **never** | it is the content; a new file is a new artifact + `Supersedes` |
| `chunk_ord`, `seq_pos` | **never via update** | order moves only through the document renumber path |

`reembedded` is reported honestly so the caller can see the cost.

### `forget` — three verbs, different blast radii

| Target | Graph | Bytes |
|---|---|---|
| `engram` | drop node + incident edges | — |
| `document` (default) | drop Document + `HasChunk`/`ChunkOf` edges | — |
| `document --hard` | + drop the chunk engrams | — |
| `artifact` (default) | drop Artifact + its edges | **kept** |
| `artifact --delete-bytes` | + delete CAS file **iff** refcount == 1 | deleted |

Refcount is a real query, not an assumption:

```rust
let n = count_artifacts_by_sha(sha).await?;   // Artifact nodes sharing this sha
if n > 1 { return Ok(ForgetOutcome { deleted: true, bytes_deleted: false,
    refused: Some(format!("bytes shared by {n} artifacts")) }); }
```

## MODIFY — `mnemos-app` commands

```sh
engram link <from_id> <to_id> --as <label> [--caption "..."] [--ord N] [--remove]
engram links <id>
engram update <id> [--title ...] [--description ...] [--domain ...] [--tag ...]...
engram forget engram|document|artifact <id> [--hard] [--delete-bytes] [--force]
```

`--as` validates against `mnemos_core::edges::*` and rejects unknown labels with the list
of valid ones. Typos in edge labels are otherwise invisible until a traversal silently
returns nothing.

## ADD — renumbering (the only O(document) writes)

Two operations rewrite order, both bounded by `max_chunks`:

```rust
/// Insert at `at`, shifting the tail up.
async fn renumber_shift_up(&self, document_id: u64, at: i64) -> Result<()>;
/// Compact gaps (opt-in), densifying chunk_ord.
async fn compact_document(&self, document_id: u64) -> Result<()>;
```

Use `BatchEntry::ForEach` (`crates/ast/src/batch.rs:39-49`) over the tail ids so it is one
round trip, not N. Each item sets `chunk_ord` on the node and on both edges.

**Never** renumber across documents. **Never** renumber during recall.


### Correction — two SDK constraints the original text got wrong

Verified in `__vendors/helix-db/sdks/rust/helix-dsl-macros/src/lib.rs:395-410`. The
`#[query]` macro **rewrites every parameter** before inlining the body:

```rust
let #ident = ::helix_db::Expr::param(#name_str);
```

So inside a query body a parameter is an `Expr`, never its declared type. Two consequences:

1. **`EdgeRef::id(u64)` cannot take a parameter.** Use `EdgeRef::param("edge_id")` instead.
   `EdgeRef::id` still works with a literal, but there is no reason to.

2. **A label cannot be a runtime parameter.** `add_e` / `drop_edge_labeled` take
   `impl Into<String>`, and `Expr` is not `Into<String>`. Every label needs its **own**
   `#[query]` fn with a static string — which is why the implementation has
   `unlink_related_to`, `unlink_supersedes`, `unlink_references` as separate functions
   rather than one `unlink(label)`.

This is the same constraint the ingestion crate already hit and documented
(`crates/mnemos-ingestion/src/lib.rs:546-556`). Do not fight it; write the per-label fns.

## DO NOT

- **Do not** add UUIDs or external ids. Monotonic ids are safe and simpler.
- **Do not** delete bytes on `forget artifact` by default.
- **Do not** allow mutating `sha256`.
- **Do not** cascade `forget document` into its chunks by default.
- **Do not** implement "delete by traversal" (`drop()` on a filtered stream) for anything
  unbounded — collect ids first, then drop in bounded batches, so a bug cannot delete a
  label.

## Tests

1. `forget document 41` → chunks still recallable; `--hard` → gone.
2. `forget artifact 128 --delete-bytes` on a shared sha → `bytes_deleted: false` with a
   reason; after the second artifact is forgotten → bytes gone.
3. Delete a node → assert **zero** dangling edges by running `links <id>` on every former
   neighbour.
4. `link a b --as AttachedTo --caption "Fig 1"` twice → one edge, second `already: true`.
5. `link` with a different caption between the same pair → two edges; `unlink` by edge id
   removes exactly one.
6. `update` title with unchanged description → `reembedded: false`; changing `tags` →
   `reembedded: true`.
7. `update` domain rewrites `InDomain`: exactly one `InDomain` edge remains.
8. Unknown `--as` label rejected before any write, listing valid labels.

## Acceptance

- [ ] no dangling edges after any delete
- [ ] dedupe-safe byte deletion
- [ ] idempotent linking, distinguishable edges
- [ ] renumbering is bounded and batched
- [ ] deleted ids never resolve to another node (documented + asserted in a test that
      creates a node, deletes it, creates another, and checks the new id is greater)

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
