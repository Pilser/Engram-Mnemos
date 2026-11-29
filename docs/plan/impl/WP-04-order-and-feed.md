# WP-04 — Order & Feed

**Wave:** B · **Owns:** `crates/mnemos-ingestion`, `crates/mnemos-retrieval`, `crates/mnemos-cli` · **Depends on:** WP-01, WP-02

**Produces:** Order stored on the node; fan-out visible; `feed`; `--within`

---

## What is wrong today (verified)

| Defect | Evidence |
|---|---|
| `pos` is written to the edge and **never read** | write: `ingestion:531-544`; reads project only `.id()`: `retrieval:227-251` |
| Position is recomputed by walking to the head, up to 1024 round trips | `retrieval:1449-1478` |
| Fan-out siblings silently dropped — every caller takes `.first()` | `retrieval:1494,1509,1525` |
| Recall annotation costs one `sequence_info` **per surfaced row** | `cli:384-400` |

Three fixes, in dependency order.

---

## ADD — ingestion: write order on the node

### `crates/mnemos-ingestion/src/lib.rs`

**A. Extend `create_full_engram`** (`:353-386`) with the six new properties. All are
`Option`, so pass `PropertyInput` for nullable values.

```rust
#[query]
fn create_full_engram(
    episode_raw: String,
    emotional_charge: f64,
    importance_score: f64,
    embedding: Vec<f32>,
    timestamp: String,
    engram_type: String,
    activation_count: i64,
    contradiction_flag: bool,
    decay_rate: f64,
    compression_level: i64,
    // new — order (§A2 of documents-artifacts-and-feed)
    seq_head: i64,
    seq_pos: i64,
    seq_ord: i64,
    // new — document membership (§05); -1 = none
    document_id: i64,
    chunk_ord: i64,
    // new — domain (§07); "" = unset, writer substitutes "shared"
    domain: String,
) {
    write_batch()
        .var_as(
            "engram",
            g().add_n(
                "Engram",
                vec![
                    ("episode_raw", episode_raw),
                    ("emotional_charge", emotional_charge),
                    ("importance_score", importance_score),
                    ("embedding", embedding),
                    ("timestamp", timestamp),
                    ("engram_type", engram_type),
                    ("activation_count", activation_count),
                    ("contradiction_flag", contradiction_flag),
                    ("decay_rate", decay_rate),
                    ("compression_level", compression_level),
                    ("seq_head", seq_head),
                    ("seq_pos", seq_pos),
                    ("seq_ord", seq_ord),
                    ("document_id", document_id),
                    ("chunk_ord", chunk_ord),
                    ("domain", domain),
                ],
            ),
        )
        .returning(["engram"])
}
```

> Why `-1` and `""` instead of omitting the property: the DSL's `collect_properties`
> takes a homogeneous `Vec<(K, V)>`; mixing present and absent properties means building
> two vectors and two `add_n` arms. A sentinel is simpler and is read back as "absent".
> Document that `-1`/`""` mean absent in the doc comment. Do **not** use `0` as the
> sentinel — id `0` and `chunk_ord 0` are both real.

**B. Add a predecessor read** for chained ingest:

```rust
/// Read the order state of a predecessor so a chained ingest can extend the
/// chain without a scan.
#[query]
fn get_seq_state(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "prev",
            g().n(NodeRef::param("engram_id")).value_map(Some(vec![
                "$id", "seq_head", "seq_pos", "seq_ord", "domain",
            ])),
        )
        .returning(["prev"])
}
```

**C. Add a max-`seq_ord` read** used to mint a monotonic tie-break:

```rust
/// Current maximum seq_ord across all engrams (-1 when none).
#[query]
fn get_max_seq_ord() {
    read_batch()
        .var_as(
            "ord",
            g().n_with_label("Engram")
                .order_by("seq_ord", Order::Desc)
                .limit(1_i64)
                .value_map(Some(vec!["seq_ord"])),
        )
        .returning(["ord"])
}
```

> This is O(1)-ish only because `seq_ord` gets an equality/range index in 10. **Do not
> ship 03 without the index** — a full label scan per ingest is a real regression on a
> large store. If 03 must land before 10, fall back to `seq_ord = new_engram_id` (ids are
> monotonic, `id_allocator.rs:4-24`) and skip the max read entirely. **Preferred:** use the
> id. `seq_ord = new_id` is monotonic, unique, and free. Keep `get_max_seq_ord` out of the
> code unless a non-monotonic source appears.

**Revised C:** drop `get_max_seq_ord`; set `seq_ord = new_engram_id as i64`. State this in
the doc comment so no one re-adds the scan.

**D. Rewrite `ingest_sequential`** (`:162-197`):

```rust
pub async fn ingest_sequential(
    &self,
    text: &str,
    engram_type: EngramType,
    importance: Option<f64>,
    prev_id: Option<EngramId>,
    seq_pos: Option<i64>,
) -> mnemos_core::Result<EngramId> {
    // Resolve chain state BEFORE writing, so the node and the edge agree.
    let (head, pos, domain) = match prev_id {
        Some(prev) => self.seq_state(prev).await?,
        None => (None, 0_i64, None),
    };
    let new_id = self
        .ingest_inner(text, engram_type, importance, SeqFields {
            head, pos, explicit_pos: seq_pos, document_id: None, chunk_ord: None, domain,
        })
        .await?;
    if let Some(prev) = prev_id {
        let req = match seq_pos {
            Some(p) => connect_temporal_sequence_edge_with_pos(to_i64(prev)?, to_i64(new_id)?, p)?,
            None => connect_temporal_sequence_edge(to_i64(prev)?, to_i64(new_id)?)?,
        };
        let _: serde_json::Value = self.storage.client().query(req).send().await
            .map_err(storage_error)?;
    }
    Ok(new_id)
}
```

`seq_state(prev)` reads `get_seq_state` and returns
`(Some(prev.seq_head.unwrap_or(prev.id)), prev.seq_pos + 1, prev.domain)`.

**E. Thread a struct through `ingest_inner`** rather than adding five more parameters
(it already has `(text, type, importance)` at `:207-212`):

```rust
/// Order/membership fields resolved before the node write.
#[derive(Debug, Clone, Default)]
pub struct SeqFields {
    pub head: Option<EngramId>,
    pub pos: i64,
    /// Caller's explicit `--seq-pos` (fan-out at one position).
    pub explicit_pos: Option<i64>,
    pub document_id: Option<u64>,
    pub chunk_ord: Option<i64>,
    pub domain: Option<String>,
}
```

Final on-node values: `seq_pos = explicit_pos.unwrap_or(pos)`,
`seq_head = head.unwrap_or(new_id)` **only when** `head.is_some()`; a standalone ingest
leaves `seq_head` absent so it is not mistaken for a one-element chain.

**F. Keep the edge `pos` write.** The wave reads edges, not nodes
(`stimulation` uses `TemporalSequence`). Do not remove `connect_temporal_sequence_edge_with_pos`.
Node is the reader's authority; edge stays for graph-only consumers. If they ever disagree,
the node wins and telemetry records `ingest.seq_drift`.

---

## MODIFY — retrieval: read order from the row, not from a walk

### `crates/mnemos-retrieval/src/lib.rs`

**A. Project the new fields** in `search_engrams_full` (`:76-100`) and `get_engram_full`
(`:122-147`):

```rust
                    "seq_head", "seq_pos", "seq_ord",
                    "document_id", "chunk_ord", "domain",
```

**B. Fill them in `compute_resonance_with_alignment`** (`:290-356`). Every
`ResonanceResult` literal needs the new fields; add them mechanically:

```rust
                seq_head: c.seq_head,
                seq_pos: c.seq_pos,
                document_id: c.document_id,
                chunk_ord: c.chunk_ord,
                domain: c.domain.clone(),
                artifacts: Vec::new(),   // filled by 04
                documents: Vec::new(),   // filled by 05
```

**C. Fix fan-out — `temporal_ids` returns positions** (`:1520-1539`):

```rust
/// Temporal neighbours with their edge `pos`, sorted by (pos, seq_ord).
async fn temporal_neighbors(&self, engram_id: EngramId, prev: bool)
    -> Vec<(EngramId, i64)>
```

Requires new queries that project the edge property. Since edge labels are static, add:

```rust
#[query]
fn get_temporal_next_pos(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "next",
            g().n(NodeRef::param("engram_id"))
                .out_e(Some("TemporalSequence"))
                .out_n()
                .value_map(Some(vec!["$id", "seq_pos", "seq_ord"])),
        )
        .returning(["next"])
}
```

With `out_e(...).out_n()` the traverser is nodes again and the node's own `seq_pos` /
`seq_ord` are available — which is exactly why WP-04 stored them on the node. Do the same for
`prev` with `in_e(..).out_n()`.

> Verify the chain typechecks: `out_e` yields `Traversal<OnEdges>`, `out_n` returns
> `Traversal<OnNodes>` (`__vendors/helix-db/crates/ast/src/traversal.rs:1828-1841,2238-2240`).
> Projecting `seq_pos` on the *node* here is deliberate; projecting the edge `pos` would
> need `edge_properties()` and loses the node fields.

**D. `sequence_info` becomes one read + one neighbour read** (`:1449-1478`). Use the row's
own `seq_head`/`seq_pos` when present; only fall back to the walk when they are absent
(legacy rows). Cap the legacy walk at 256 and record telemetry when it hits the cap.

**E. `follow_sequence` returns levels** (`:1482-1518`):

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SequenceLevel {
    pub pos: i64,
    pub ids: Vec<EngramId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SequenceWalk {
    pub start_id: EngramId,
    pub direction: String,
    /// `None` for legacy rows with no stored head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_id: Option<u64>,
    pub levels: Vec<SequenceLevel>,
}
```

`MNEMOS_SEQ_FLAT=1` keeps the old `{"sequential_chain": [...]}` shape in the CLI renderer
only — do not branch inside the pipeline.

---

## MODIFY — CLI: annotate without extra round trips

### `crates/mnemos-cli/src/lib.rs`

Replace the per-result `sequence_info` call (`:383-400`):

```rust
            // Order is on the row now; no extra read per result.
            if let (Some(pos), Some(head)) = (r.seq_pos, r.seq_head) {
                out.push_str(&format!(
                    "[sequential: pos={pos} head={head}{}]\n",
                    r.chunk_ord
                        .map(|o| format!(" chunk_ord={o}"))
                        .unwrap_or_default()
                ));
            }
```

Add fan-out visibility only when it exists — one extra read **total** when any surfaced
row is sequential, not per row:

```rust
        // Collect the ids that actually need sibling info, then one batched pass.
        let seq_ids: Vec<EngramId> = top.iter()
            .filter(|r| r.seq_pos.is_some())
            .map(|r| r.engram_id)
            .collect();
        let siblings = self.sequence_siblings(&seq_ids).await; // best-effort, may be empty
```

If `sequence_siblings` returns nothing, render exactly as above (no regression).

**New `Cli` methods:**

```rust
pub async fn feed(&self, document_id: u64, from: usize, limit: usize)
    -> Result<Vec<FeedChunk>>;

pub async fn recall_within(&self, query: &str, document_id: u64, window: usize, limit: usize)
    -> Result<SequenceContext>;
```

`recall_within` = normal recall restricted to `document_id`, then each hit expanded by
`chunk_ord ± window` **in document order**. Restricting means filtering candidates by
`document_id` **before** scoring, not after truncation — otherwise a document's chunks get
crowded out by the global top-k and `--within` returns nothing for a valid document.
Implement it as a separate query:

```rust
#[query]
fn search_engrams_in_document(query_embedding: Vec<f32>, document_id: i64, limit: i64) {
    read_batch()
        .var_as(
            "candidates",
            g().n_with_label_where("Engram", SourcePredicate::eq("document_id", document_id))
                .where_(Predicate::eq("document_id", document_id))
                .vector_search("Engram", "embedding", query_embedding, limit, None::<PropertyValue>)
                .value_map(Some(vec![/* same list as search_engrams_full */])),
        )
        .returning(["candidates"])
}
```

> Verify this shape compiles: `vector_search` as a **mid-stream ranker** exists on
> `Traversal<OnNodes>` (`__vendors/helix-db/crates/ast/src/traversal.rs:1863-1897`). The
> existing code avoids it because the *source*-stage spelling does not compile
> (`retrieval/src/lib.rs:31-40` explains). A mid-stream ranker after a label+predicate
> source is the correct form here; if it fails, fall back to
> `search_engrams_full(…, limit * 20)` then filter — and record the fallback in telemetry
> so it is visible.

---


### Correction — predecessor traversal

The original text above said predecessor neighbours use
`in_e(Some("TemporalSequence")).out_n()`. **That is wrong.** Verified in
`__vendors/helix-db/crates/ast/src/traversal.rs:2361-2370`:

| method | returns |
|---|---|
| `out_n()` | the edge's **target** node |
| `in_n()` | the edge's **source** node |

For predecessor lookup, `in_e()` yields the incoming edges (A→B seen from B); the node we
want is that edge's *source*, so it is `.in_n()`. Using `.out_n()` returns the node itself
and the walk silently stands still. Successor lookup is `out_e().out_n()` — that pairing was
already correct.

## DO NOT

- **Do not** remove `connect_temporal_sequence_edge_with_pos`. The wave reads edges.
- **Do not** recompute `seq_pos` on read for rows that have it. Legacy fallback only.
- **Do not** put order in `mnemos-stimulation`. It is a retrieval/cli concern.
- **Do not** make `feed` use vector search. It is an ordered read; relevance is wrong there.
- **Do not** renumber anything here. Renumbering lands in WP-05.

## Tests

**Pure (no DB):**
1. `SeqFields` resolution: `explicit_pos` overrides computed pos; absent `head` leaves
   `seq_head` unset for a standalone ingest.
2. `SequenceWalk` serializes with `levels` and omits `document_id` when `None`.
3. Flat-shape renderer under `MNEMOS_SEQ_FLAT=1` produces the legacy `sequential_chain`
   JSON exactly (fixture compare).

**In-memory DB:**
4. Three chains, one with fan-out at pos 1: recall annotation, `sequence_info`, and `feed`
   all report the same `seq_pos` for the same engram.
5. `follow_sequence` returns **both** siblings at the fan-out level (the defect this order
   fixes).
6. A 40-chunk document: recall annotation performs **0** extra DB reads per surfaced row
   (count via a test wrapper around the storage client, not by eye).
7. Legacy fixture (rows without new fields): recall still annotates via the walk, and the
   walk is capped at 256.

## Acceptance

- [ ] fan-out siblings appear (test 5)
- [ ] no per-row DB round trip for annotation (test 6)
- [ ] `seq_pos` from node and edge agree; drift is telemetry, not silent
- [ ] `--within` returns chunks for a document even when global top-k is crowded (test:
      100 engrams from other documents, 5 from the target, `--within` still returns 5)
- [ ] legacy DB opens and recalls unchanged

## Handoff note

_Built 2026-11-30, commit `21076d0`, CI run `46320170459` (workspace check green).
Took two rounds — the agent hit its 40-step cap after ingestion and was resumed._

**Landed:**
- `create_full_engram` writes the six order/membership properties in the same `add_n`.
  Sentinels: `SEQ_ABSENT = -1` for ids/ordinals, `""` for domain.
- `SeqFields` + `ResolvedSeqFields`; `SeqFields::resolve(new_id)` applies the sentinels and
  sets `seq_ord = new_id` (ids are monotonic — no max scan).
- `get_seq_state` point read; `ingest_sequential` resolves the predecessor's state **before**
  the write, so node and edge cannot disagree.
- `search_engrams_full` / `get_engram_full` project the six fields.
- `OrderState` + sentinel normalization (`-1` → `None`, real `0` preserved).
- `temporal_neighbors` → `(id, pos)` sorted by `(pos, seq_ord)`.
- `sequence_info` reads the row; legacy fallback capped at 256 hops with telemetry.
- `follow_sequence` keeps `Vec<EngramId>` (five callers); `follow_sequence_leveled` returns
  `SequenceWalk { start_id, direction, document_id, levels }`.
- CLI annotation renders from row fields — zero extra reads for modern rows, walk only for
  legacy rows without `seq_pos`.
- `MNEMOS_SEQ_FLAT=1` branch lives in the renderer only.
- `FeedChunk` + `Cli::feed`; returns empty when no `Document` exists.

**Correction to this doc (important):** the text above says predecessors use
`in_e(...).out_n()`. That is wrong. `out_n()` returns an edge's *target*; `in_n()` returns
its *source* (`__vendors/helix-db/crates/ast/src/traversal.rs:2361-2370`). Predecessor
lookup is `in_e().in_n()` — with `out_n()` the walk returns the node itself and silently
stands still. The implementation uses `in_n()`; the doc has been corrected.

**Deviations:**
- `Cli::follow_sequence` unchanged to avoid breaking `mnemos-app`, `-mcp-tools`, `-mcp-http`,
  `-mcp-server`. The leveled variant is new and unused until WP-12.
- `MNEMOS_SEQ_FLAT=1` renders `-` for prev/next in text annotations because those values are
  not on the row; the legacy `sequential_chain` JSON shape is preserved by leaving
  `Cli::follow_sequence` as it was.
- `recall --within` deferred: needs `Document` nodes (WP-09) and the runtime index.
- Legacy rows without `seq_pos` still cost one `sequence_info` per surfaced row. Only
  modern rows are read-free.

**Opened:** none.
