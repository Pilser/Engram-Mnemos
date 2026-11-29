# WP-09 — Documents

**Wave:** C · **Owns:** `crates/mnemos-ingestion` (documents), `crates/mnemos-cli` · **Depends on:** WP-01, WP-04

**Produces:** `Document` node; append-in-order; `next_ord` resume

---

## The decision this work order implements

The agent already has the file open and has already extracted text. Engram's job is to
**store what it is given, keep the order, and remember which files belong to which chunk.**

Consequences, stated as prohibitions:

- **No PDF/DOCX/HTML/OCR parser.** No new text-extraction dependency, ever.
- **No chunker.** No chunk-size or overlap config.
- **No `--index` flag.** There is nothing to auto-index.

If a future contributor wants to "just add pdf-extract", the answer is no: it drags a
permanent parser-maintenance surface into a memory store, and duplicates what the caller
just did.

---

## ADD — Document queries (`mnemos-ingestion`)

```rust
#[query]
fn create_document(
    title: String, description: String, domain: String,
    source_artifact: i64, created_at: String,
) { /* add_n "Document" with chunk_count=0, next_ord=0 */ }

#[query]
fn get_document(document_id: i64) { /* value_map all Document props */ }

#[query]
fn set_document_tail(document_id: i64, tail_id: i64, next_ord: i64, chunk_count: i64, updated_at: String);

#[query]
fn connect_has_chunk(document_id: i64, engram_id: i64, chunk_ord: i64);

#[query]
fn connect_chunk_of(engram_id: i64, document_id: i64, chunk_ord: i64);

#[query]
fn list_chunks(document_id: i64, limit: i64);   // HasChunk → engram rows
```

`connect_has_chunk` carries `chunk_ord` on **both** edges. The `Engram.chunk_ord` node
property (from WP-04) is the reader's authority; the edge copy makes a `HasChunk` traversal
sortable without a second projection. Duplicate the value deliberately, and treat the node
as authoritative on mismatch (telemetry `document.ord_drift`).

## ADD — append path

```rust
/// Append one chunk to a document, in reading order.
///
/// Reads the document tail (one point read), sets chunk_ord = next_ord,
/// links HasChunk/ChunkOf, then advances the tail. Returns (engram_id, chunk_ord).
pub async fn ingest_chunk(
    &self,
    text: &str,
    engram_type: EngramType,
    importance: Option<f64>,
    document_id: u64,
    at: Option<i64>,           // explicit insert position
    attach: &[(u64, String)],  // (artifact_id, caption) to link after write
) -> mnemos_core::Result<(EngramId, i64)>;
```

Sequence:

```text
1. get_document(document_id)            ← must exist; error 404 otherwise
2. if doc.chunk_count >= documents.max_chunks → REFUSE (never truncate)
3. ord = at.unwrap_or(doc.next_ord)
4. seq fields for the chunk: head = first chunk id (or new id),
   pos = ord, document_id, chunk_ord = ord
5. ingest_inner(...) → engram_id
6. connect_has_chunk + connect_chunk_of
7. if at.is_some() → renumber tail (see WP-05 §D2.5); else advance tail:
   set_document_tail(doc.id, engram_id, ord + 1, chunk_count + 1, now)
8. for (artifact_id, caption) in attach → link_attached(artifact_id, engram_id, caption, ord)
```

Two invariants:

- **Step 2 refuses.** A 5000-page document is a configuration problem, not something to
  silently cut. Message names `MNEMOS_DOCUMENT_MAX_CHUNKS` and the current count.
- **Step 7 is the crash-resume contract.** If the process dies after step 5 and before 7,
  the chunk exists but `next_ord` is stale → a retry would duplicate. Mitigate by writing
  the tail in the **same** `write_batch` as the chunk link where possible; if the batch
  cannot contain all three writes, then `document info` must reconcile: if
  `count(list_chunks) > chunk_count`, trust the list and repair.

> Prefer one `write_batch` containing `add_n` + both edges + `set_property(next_ord)`. The
> DSL supports mixed plans in one batch (`crates/ast/src/batch.rs`), and that removes the
> window entirely. Do this if `var_as` can chain a second `var_as` referencing the first
> node — verify in `__vendors/helix-db`; otherwise serialize steps 5-7 and implement the
> reconcile rule in `document info`.

## ADD — `document info` (resume contract)

```json
{"document_id": 41, "title": "Attention Is All You Need",
 "chunk_count": 3, "next_ord": 3, "tail_id": 130,
 "ord_gaps": [], "domain": "ml"}
```

`ord_gaps` lists missing `chunk_ord` values so an agent can see a partial ingest without
scanning. Compute it from `list_chunks` (bounded by `max_chunks`).

## MODIFY — CLI

```sh
engram document create --title "..." [--description ...] [--domain d] [--source-artifact id]
engram document info <id>
engram document forget <id> [--hard]
engram ingest "<chunk text>" --document <id> [--at N] [--attach <artifact_id>[:caption]]...
engram feed <id> [--from N] [--limit N]
```

Parsing notes (`crates/mnemos-app/src/main.rs:96-130` is the existing arg parser):

- `Command::Ingest` gains `document: Option<u64>`, `at: Option<i64>`,
  `attach: Vec<(u64, String)>`.
- `--attach` accepts `12` and `12:Figure 6` (split on the **first** `:` so a caption may
  contain colons).
- `--document` + `--seq` in one call is an error with a clear message: a chunk's position
  comes from the document, and accepting both would let the two orders disagree.

## MODIFY — `usage()` / `usage_all()`

Add `document`, `feed`, and the new `ingest` flags. Keep the agent-facing `usage()` short —
it is 6 commands today; adding `document` and `feed` makes 8. Acceptable, but do not add
`attach`/`find` in the same breath (those are 04's surface; add them together in 11 so the
help text changes once, not twice).

## DO NOT

- **Do not** add any text-extraction crate.
- **Do not** add chunk-size/overlap config.
- **Do not** allow `--document` and `--seq` together.
- **Do not** truncate at `max_chunks`. Refuse.
- **Do not** put a document's chunks on a *new* chain per chunk. One chain per document,
  `seq_pos` = `chunk_ord`, so `TemporalSequence` and `HasChunk` agree.

## Tests

**In-memory DB:**
1. `document create` → 3 `ingest --document` calls → `chunk_ords` are 0,1,2; `next_ord` is 3.
2. Crash simulation: ingest 3 of 8, drop the pipeline, re-open, `document info` reports
   `next_ord = 3`; resuming produces 8 unique ords and no duplicates.
3. `--at 1` on a 4-chunk document inserts at 1 and renumbers the tail 2,3,4; `feed` returns
   reading order with no duplicate ord.
4. `max_chunks = 2`, ingest a third → explicit refusal naming the env var; `chunk_count`
   stays 2.
5. `--document` + `--seq` → parse error before any DB write.
6. Multi-artifact attach: one chunk with `--attach 128:"Figure 1" --attach 131:"Figure 6"`
   → recall shows both with the right captions and `ord` order.
7. **Cross-document isolation:** two documents ingesting concurrently (sequential awaits,
   interleaved calls) never interleave `seq_pos`/`chunk_ord`.

## Acceptance

- [ ] append order is exactly the call order
- [ ] `document info` lets a crashed agent resume with no duplicates
- [ ] no parser/chunker code or dependency exists in the diff
- [ ] refusal-at-cap, never truncation
- [ ] captions survive multiple artifacts on one chunk

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
