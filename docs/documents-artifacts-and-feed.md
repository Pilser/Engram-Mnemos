# Documents, Artifacts & Ordered Feed — Architecture Plan

Status: **proposal, not implemented**. Nothing in this repo changes until Phase 1 lands.
This is the companion to `docs/multi-domain-and-decision-architecture.md`: that doc adds
**domains** and **decision models** to the flat graph; this doc adds **order** and
**files** on top of the same graph, and answers where each concern must (and must not)
call a decision model.

Companion docs: `PROJECT-PLAN.md`, `SEQUENTIAL-PLAN.md`,
`docs/multi-domain-and-decision-architecture.md`, `docs/parallel-recall-risks.md`.

---

## 0. The four questions this doc answers

| Question | Short answer | Section |
|---|---|---|
| How do recall/feed behave for a document that has sequence and order top→bottom? | Order exists as `TemporalSequence` edges but is **lossy today**: `pos` is written and never read, fan-out siblings are dropped, and position is recomputed by walking to the head on every recalled row. Fix = materialize order on the node at write time, return order in recall, add an ordered `feed` read. | §2 |
| Can we store files on disk, registered in Engram with their location, linkable to engram/domain/each other, searchable by text + embedding + graph? | Yes. One metadata-only node per file (`Artifact`) + bytes in a content-addressed directory outside the graph. Text search (BM25), vector search, and graph edges are all already in the HelixDB SDK, and `drop`/`drop_edge`/`set_property` already exist for update/delete. | §3 |
| How, without bloating the system? | Bytes never enter the graph; one node per file; chunks are ordinary `Engram`s the **agent** supplies; exactly one embedding per artifact; no new decision-model round trip, and **no document parser or chunker in Engram at all**. | §4 |
| Is downloading a file from Engram simple for an agent? | Yes: one `GET /artifact/<id>` → bytes with `Content-Type`, `Content-Length`, `ETag`, `Content-Disposition`. No second lookup, no path guessing, no extra auth. Recall results carry the URL. | §5 |

---

## 1. Verified current state (file:line, this repo)

| Area | State | Where |
|---|---|---|
| `Engram` / `Concept` / `Identity` | No `domain`, no document/file fields, no order fields. Embedding inline on the node. | `crates/mnemos-core/src/types.rs:38-81` |
| Order primitive | `TemporalSequence` edges `earlier → later`. `pos` written as an edge property on the optional variant. | `crates/mnemos-ingestion/src/lib.rs:504-544` |
| Sequential ingest | `ingest_sequential(text, prev_id, seq_pos)` → `ingest_inner` then one edge write. No head/position stored on the node. | `crates/mnemos-ingestion/src/lib.rs:162-197` |
| Order read-back | `get_temporal_next` / `get_temporal_prev` project **only** `.id()` — the `pos` property is never read by anything. | `crates/mnemos-retrieval/src/lib.rs:227-251` |
| Sequence walk | `follow_sequence` and `sequence_info` take `first()` of the neighbour list → **fan-out siblings are silently dropped**. | `crates/mnemos-retrieval/src/lib.rs:1449-1518` |
| Sequence annotation | `recall_protocol_inner` calls `sequence_info()` **per result**, and `sequence_info` walks back to the head (up to 1024 DB round trips per recall). | `crates/mnemos-cli/src/lib.rs:384-400` |
| Vector search | `vector_search_nodes_with(label, property, vec, k, tenant)` — label-scoped source stage; `$distance` projected. | `crates/mnemos-retrieval/src/lib.rs:82-100` |
| Text search | `text_search_nodes_with(label, property, text, k, tenant)` → BM25, exposes `$score` as a virtual property. **Not used anywhere yet**, and no text index is ever created. | SDK `crates/ast/src/traversal.rs:1500-1533`, `$score` in `crates/db/src/execution/interpreter/access/restricted_text.rs:63` |
| Index bootstrap | Only `create_vector_index_nodes("Engram","embedding",…)`, stamp-guarded on first daemon boot. | `crates/mnemos-cli/src/lib.rs:121-138`, `crates/mnemos-app/src/main.rs:653-700` |
| Storage root | `MNEMOS_DATA_ROOT` (default `./data/helix`), resolved next to the binary when deployed as `deploy/engram`. | `crates/mnemos-core/src/config.rs:77-109` |
| HTTP surface | Local routes only: `/health`, `/cli`, `/mcp*`, `/tools`, `/telemetry*`. Everything else 404s. Bearer token gates all `/mcp/*` + `/telemetry*`. | `crates/mnemos-mcp-http/src/lib.rs:196-360` |
| Domains | **none** (see companion doc) | — |
| Decisions | **none** (see companion doc) | — |

Two facts drive the whole design:

1. **Order is derivable but not stored**, so it is currently *recomputed* — O(chain length)
   per recalled row — and *lossy* — fan-out is a stated feature
   (`SEQUENTIAL-PLAN.md:18`) that the reader cannot see.
2. **The graph is the expensive place to put bytes.** One `Engram` is already
   ~6 KB of embedding for a 384-dim vector (1536-dim = ~24 KB) plus text, and every write
   is replicated by the object-storage backend. A 2 MB PDF as base64 would be ~2.7 MB of
   node payload, ~450× the metadata node, and would be re-read on every traversal that
   touches it.

---

## Part A — Order and feed (§2)

### A1. Vocabulary (make the terms explicit)

- **Document** — a logical unit with a fixed reading order (a paper, a spec, a chat
  thread export, a book chapter). One `Document` node.
- **Chunk** — a contiguous ordered slice of a document. A chunk is an ordinary `Engram`
  (so it inherits CRR, reward learning, concepts, contradictions, and wave spreading
  for free).
- **Feed** — the *ordered, append-only* ingestion path for a document: chunks arrive in
  reading order and must be **read back in that order**, including fan-out (two chunks
  at the same position, e.g. a figure and its caption).
- **Recall** — relevance-ranked, order-agnostic. Answers "what do I know about X".
- **Feed** — order-first, relevance-second. Answers "what does this document say, in
  what order, and what is above/below this hit".

The distinction matters for the decision gateway: recall reranking is allowed to
reorder candidates; **feed must never reorder** except to correct for fan-out using
`pos`, and feed must not depend on an API call at all (see Part D).

### A2. Materialize order at write time (the core fix)

Today order lives only in edges, so every reader pays a graph walk. Ingest knows the
chain at write time; store the answer on the node in the same `add_n` that already
writes the engram (no extra write, one optional read).

New `Engram` properties, all optional so legacy rows stay valid:

```text
Engram.seq_head   : i64   // first engram id of this chain (None = not sequential)
Engram.seq_pos    : i64   // position within the chain, 0-based; siblings share a pos
Engram.seq_ord    : i64   // global tie-break: monotonically increasing write order
Engram.document_id: i64   // owning Document (optional; §A5a)
Engram.chunk_ord  : i64   // reading order inside the Document (0-based)
```

`ingest_sequential` gains one read (the predecessor's `seq_head`/`seq_pos`) and fills:

```rust
seq_head = prev.seq_head.unwrap_or(prev.id)
seq_pos  = prev.seq_pos + 1          // or the caller's explicit seq_pos (fan-out)
seq_ord  = monotonic counter (max(existing seq_ord) + 1, or the new node id)
```

Cost: **one extra point read per chained ingest**. Ingest already pays 4 provider round
trips (`crates/mnemos-ingestion/src/lib.rs:207-228`), so this is noise. The payoff is
that `sequence_info` becomes one point read instead of up to 1024.

Acceptance detail: `seq_pos` from the edge and from the node must agree. Keep writing
the edge property `pos` for graph-only consumers (the wave), and treat the node as the
authority for readers. If they ever disagree, the node wins and telemetry records the
drift (`ingest.seq_drift`) — do not silently reconcile.

### A3. Make fan-out visible

`temporal_ids()` currently returns `Vec<EngramId>` and every caller takes `.first()`.
Change it to return `Vec<(EngramId, i64 /*pos*/)>`, sorted by `(pos, seq_ord)`, and:

- `sequence_info` → `next_ids: Vec<EngramId>` (all siblings) plus `next_pos`.
- `follow_sequence(depth, dir)` → return **levels**, not a flat chain, because a flat
  list cannot express fan-out:

```json
{"document_id": 41, "start_id": 123, "direction": "down", "levels": [
  {"pos": 1, "ids": [124, 125]},
  {"pos": 2, "ids": [126]}
]}
```

Keep the old `{"sequential_chain": [...]}` shape behind `MNEMOS_SEQ_FLAT=1` until the
README examples are migrated (one release of overlap, then remove).

### A4. Cheap, correct recall annotation

`recall_protocol_inner` (`crates/mnemos-cli/src/lib.rs:368-403`) calls `sequence_info`
once per surfaced row. After A2 that becomes one point read per row — acceptable, but
still N reads. Better: `search_engrams_full` already projects a fixed field list
(`crates/mnemos-retrieval/src/lib.rs:82-100`); add `seq_head`, `seq_pos`, `document_id`,
`chunk_ord` there and carry them on `EngramCandidate` / `ResonanceResult`
(`crates/mnemos-core/src/types.rs:92-147`). Result:

- zero extra round trips per recalled row,
- annotation renders from the row itself,
- `follow_sequence` is only called when the agent asks for a walk.

### A5. Ordered feed read (the "feed" verb)

New read-only path; no LLM, no reranker, no vector search:

```sh
engram feed <document_id> [--from <chunk_ord>] [--limit N]   # ordered chunks
engram recall <query> --within <document_id> [--window 2]     # hit + neighbours in order
```

- `feed` → `Document -HasChunk-> Engram` sorted by `chunk_ord` (a document is tens to a
  few thousand chunks; sorting in memory is fine, and `MNEMOS_DOCUMENT_MAX_CHUNKS` bounds
  the worst case). No vector search, no BM25, no decision call.
- `recall --within` → normal CRR restricted to that document, then each hit expanded to
  `[chunk_ord-2 … chunk_ord+2]` **in document order**, returned as
  `{"chunks": [{ord, engram_id, episode_raw, rank}], "continuity": [...]}`.

This is the answer to "observe how recall and feed work for a document with sequence
from above to bottom": recall is still relevance-first, but every hit now arrives with
its **above/below context in reading order**, and `feed` exists for when order is the
question.

### A5a. The `Document` node

```rust
pub struct Document {
    pub id: Option<u64>,
    pub title: String,          // required; what makes find/feed results legible
    pub description: String,    // optional abstract
    pub domain: String,         // required, "shared" default
    pub source_artifact: Option<u64>, // the file this came from, if any
    pub chunk_count: i64,       // maintained on append/forget (cheap counter)
    pub next_ord: i64,          // append position; `document info` returns it for resume
    pub tail_id: Option<u64>,    // last chunk, so append needs no scan
    pub created_at: String,
    pub updated_at: String,
}
```

It carries **no embedding and no reward** — it is a container, not a memory. `next_ord`
and `tail_id` exist so an appending ingest is one point read instead of a document scan,
and so a crashed agent resumes correctly (§B6).

### A6. Sequence invariants (test these)

1. `seq_pos` strictly increases along `TemporalSequence` unless the caller explicitly
   passes `--seq-pos` (fan-out), in which case siblings share it.
2. `(seq_pos, seq_ord)` is a total order → deterministic reads, no `first()` races.
3. `seq_head` is identical for every member of one chain (checked in a fixture with
   3 chains in one DB).
4. `feed(document)` returns every chunk exactly once, ascending `chunk_ord`.
5. Recall of a mid-document chunk reports the same `seq_pos` that `feed` assigns it.

---

## Part B — File storage (§3)

### B1. The split: bytes on disk, metadata in the graph

```text
$MNEMOS_DATA_ROOT/artifacts/ab/cd/<sha256>       # bytes, content-addressed, sharded
$MNEMOS_DATA_ROOT/artifacts/tmp/<uuid>           # in-flight uploads (same filesystem)
$MNEMOS_DATA_ROOT/artifacts/index.jsonl          # optional append-only audit log
```

No bytes, no base64, no full text, ever, in HelixDB.

```rust
// crates/mnemos-core/src/types.rs — new
pub struct Artifact {
    pub id: Option<u64>,
    pub sha256: String,        // content hash; the CAS key and the dedupe key
    pub storage: String,       // "cas" (managed) | "file" (linked external) | "url"
    pub locator: String,       // "artifacts/ab/cd/<sha>" | canonical abs path | https URL
    pub size_bytes: i64,
    pub mime: String,
    pub kind: String,          // "document" | "code" | "image" | "data" | "archive" | "other"
    pub title: String,         // human name; default = file stem
    pub description: String,    // what it is; this is the searchable text
    pub tags: Vec<String>,      // flat, lowercase; cheap BM25 boost + exact filter
    pub document_id: Option<u64>, // the primary document this file belongs to
    pub domain: String,        // required; "shared" default (see Part C)
    pub embedding: Option<Vec<f32>>, // embed(title + description + tags) — ONE vector
    pub created_at: String,    // RFC3339
    pub source_uri: String,    // where it came from (may be empty)
}
```

Why a separate label and not a flag on `Engram`:

- `recall`'s candidate set stays exactly what it is today (label-scoped
  `vector_search_nodes_with("Engram", …)`), so artifacts can never pollute CRR,
  `source_count`, contradiction scans, or decay — no regression risk.
- Artifacts get their own vector index and their own BM25 index, both created
  idempotently in `setup`.
- An artifact's `description` is *metadata*, not an episode: it must not be rewarded,
  decayed, or compressed like a memory.

### B2. Content addressing does four jobs at once

1. **Dedupe for free** — the same PDF attached twice is one CAS file and (after a
   lookup) one node. `register` is: hash → `if exists(sha256) return existing id`.
2. **Path safety** — the on-disk path is *derived* from a hex-validated hash
   (`artifacts/{sha[0..2]}/{sha[2..4]}/{sha}`), never from a user string. No `../`,
   no symlink games, no Windows drive-letter surprises.
3. **Integrity + cacheable download** — `ETag: "<sha256>"`, `If-None-Match` → 304,
   immutable responses.
4. **Orphan GC is trivial** — walk the CAS tree, drop files whose hash has no node;
   walk nodes, report missing bytes (`artifact.dangling`) without failing recall.

`storage` exists so a user can *register without copying*:

| `storage` | Meaning | Bytes copied? | Allowed when |
|---|---|---|---|
| `cas` | Managed by Engram under `data_root/artifacts` | yes | always (default) |
| `file` | Points at an existing absolute path | no | `MNEMOS_ARTIFACTS_ALLOW_EXTERNAL=1` **and** path is under `MNEMOS_ARTIFACTS_ROOTS` after `canonicalize()` |
| `url` | Points at an `http(s)://` URL | no | explicit `--link-url` |

`file` links are read-only and can rot; `engram artifact check` reports missing ones and
the response never leaks a path outside the allow-list.

### B3. Links: engram, domain, and artifact↔artifact

All additive edge labels, each label needs its own `#[query]` fn (the DSL requires static
label strings — see `crates/mnemos-ingestion/src/lib.rs:546-575`):

| Edge | From → To | Written at | Purpose |
|---|---|---|---|
| `HasChunk` | `Document → Engram` | feed/import | ordered membership (authority) |
| `ChunkOf` | `Engram → Document` | feed/import | reverse lookup from a recall hit |
| `AttachedTo` | `Artifact → Engram` | register (`--attach <id>`) | "this file belongs to this memory"; props `caption`, `ord` |
| `Mentions` | `Artifact → Concept` | register/consolidation | graph path from a file into knowledge |
| `InDomain` | `Artifact → Domain` | register (routing) | domain-scoped file listing |
| `DerivedFrom` | `Artifact → Artifact` | register | figure ← page ← paper |
| `RelatedTo` | `Artifact ↔ Artifact` | consolidation only | decided by `artifact.link`, never guessed at ingest |
| `Supersedes` | `Artifact → Artifact` | register (`--supersedes <id>`) | v2 replaces v1; old one is down-weighted, not deleted |

Graph-findable is then just traversal: `Artifact -Mentions-> Concept -Defines-> Identity`,
or `Engram -ChunkOf-> Document -HasChunk-> Engram` for neighbours.

### B3a. Many-to-many, and why the label lives on the edge

Every relationship above is a **set**, not a single pointer. Cardinality is explicit so
nothing is ambiguous at read time:

| Relationship | Cardinality | Meaning |
|---|---|---|
| `Engram` → `Artifact` (`AttachedTo`) | **many-to-many** | one chunk has figures 1 and 6; one figure is reused by 3 chunks |
| `Engram` → `Document` (`ChunkOf`) | many-to-one | a chunk belongs to exactly one document |
| `Engram` → `Document` (list) | many-to-many | `Engram -References-> Document` (a memory that *talks about* a paper, without being a chunk of it) |
| `Artifact` → `Document` | many-to-one | a figure's source is one document; a document has many artifacts |
| `Artifact` → `Artifact` | many-to-many | `RelatedTo`, `Supersedes`, `DerivedFrom` |

So yes: **one engram/chunk can carry many files, and one file can hang off many engrams.**
That is already true of the storage model (`add_e` per pair) — the only design decision is
*where the meaning of each link lives*:

- **`caption` / `ord` live on the `AttachedTo` edge, never on the `Artifact` node.**
  The same `fig1.png` used as "Figure 1" in chunk 2 and "Figure A" in chunk 40 is **one**
  Artifact (sha256 dedupe) and **two** edges with different captions. If the caption were
  a node property, dedupe would silently erase one of the two references.
- `ord` on `AttachedTo` gives a stable display order independent of edge-id order, so
  "Figure 1, Figure 6" does not come back shuffled.
- `status` on the edge (`active` | `orphaned`) lets a link be soft-deleted when the bytes
  vanish, without deleting the memory or the artifact record (§D4).

Recall renders them as a list, so the agent never issues a second query:

```json
{"engram_id": 42, "episode_raw": "...as shown in Figure 1 and Figure 6...",
 "documents": [
   {"document_id": 41, "title": "Attention Is All You Need", "chunk_ord": 2}],
 "artifacts": [
   {"artifact_id": 128, "caption": "Figure 1", "ord": 0, "kind": "image",
    "title": "fig1.png", "url": "/artifact/128"},
   {"artifact_id": 131, "caption": "Figure 6", "ord": 1, "kind": "image",
    "title": "fig6.png", "url": "/artifact/131"}],
 "related_documents": [
   {"document_id": 55, "title": "BERT", "via": "RelatedTo"}]}
```

`documents` is where this engram sits; `related_documents` is what it points at. Both are
plain graph reads from the hit, so discovery is `recall → related_documents →
engram feed <that document>` — no extra search.

### B4. Three searches, no new infrastructure

| Search | Mechanism | Cost |
|---|---|---|
| **Text** | `create_text_index_nodes("Artifact","description")` + `text_search_nodes_with(...)` → `$score` (BM25) | free, local |
| **Semantic** | one embedding of `title + description + tags` stored on the node; `vector_search_nodes_with("Artifact","embedding",…)` → `$distance` | 1 embedding call at register |
| **Graph** | edge traversal from a hit (§B3) | free, local |
| **Exact** | equality index on `Artifact.sha256`, `Artifact.domain` | free |

Unified verb:

```sh
engram find "arima stationarity proof" [--limit 5] [--domain stats] [--kind document]
engram find --sha <sha256>          # exact, for dedupe checks
```

`find` = text search + vector search + exact, merged with reciprocal-rank fusion, then
graph expansion for the top hits. No reranker, no decision model (Part D). BM25 `$score` is
unbounded, so normalize per result set before fusing (`s / (s + s̄)`); never mix raw
BM25 and cosine.

Index bootstrap: replace `setup_vector_index` with an idempotent `ensure_indexes()` that
creates (a) `Engram.embedding` vector, (b) `Artifact.embedding` vector,
(c) `Artifact.description` text, (d) `Artifact.sha256` + `Artifact.domain` equality.
All four are `create_index_if_not_exists`. Stamp-guarded as today
(`crates/mnemos-app/src/main.rs:653-700`); add the stamp version as a suffix so an
upgraded binary re-runs setup once.

### B5. Register / attach (write path)

```sh
engram attach ./paper.pdf --describe "Attention is All You Need; transformer paper" \
    --domain ml --kind document --tag transformer --tag 2017 \
    [--attach-engram 42] [--supersedes 17]
```

Sequence, in this order, on purpose:

```text
1. stream file → $DATA_ROOT/artifacts/tmp/<uuid>, hashing while copying (no double read)
2. fsync + atomic rename to artifacts/ab/cd/<sha256>          ← bytes durable FIRST
3. dedupe: get_artifact_by_sha(sha256) → exists? link + return
4. domain: explicit --domain > gateway domain.route > "unsorted"
5. embed(title + description + tags)                          ← ONE vector
6. write Artifact node + edges (domain, attach, supersedes)
```

`attach` **never reads the file's text** — it only hashes bytes and stores metadata.
Turning a file into chunks is the agent's job (`ingest --document`, §B6), never this path.

Step 2 before step 6 is the crash invariant: **a node can never point at bytes that do
not exist.** The failure window leaves an orphan CAS file, which `artifact gc` collects.
The reverse (node without bytes) is what `artifact check` reports, and it can only come
from an external `file:` link rotting.

### B6. Chunking — the agent does it, Engram does not

**Engram never extracts or chunks a document.** No pdf/docx/html parsers, no OCR, no
layout heuristics, no magic sniffing. The agent already has the file open and already
extracted the text; making Engram repeat that work adds a permanent parser-maintenance
tax to a memory store, and duplicates what the caller just did.

Engram's whole job is to **store what it is given, keep the order, and remember which
files belong to which chunk**.

Three separate calls, each doing one thing:

```sh
# 1. optional: register the original file (metadata + bytes, no text parsing)
engram attach ./paper.pdf --describe "Attention Is All You Need" \
    --domain ml --kind document --tag transformer
#    → {"artifact_id": 128}

# 2. create the ordered container
engram document create --title "Attention Is All You Need" \
    [--domain ml] [--source-artifact 128]
#    → {"document_id": 41}

# 3. the agent feeds chunks ONE AT A TIME, in order
engram ingest "<chunk text>" --document 41          # ord = 0
engram ingest "<chunk text>" --document 41          # ord = 1  (chains automatically)
engram ingest "<chunk text>" --document 41 --attach 128 --caption "Figure 6"   # ord = 2
```

Rules that fall out of "agent chunks":

- **Order is positional, not textual.** `--document 41` with no `--seq` means "append to
  the end of this document": Engram reads the current tail (`chunk_ord` max), links
  `TemporalSequence` tail→new, and sets `chunk_ord = tail + 1` in the same write. The
  agent does not have to track ids across calls, and cannot accidentally interleave two
  documents' chains.
- **Explicit insert is allowed**: `--document 41 --at 3` inserts between chunks and
  renumbers `chunk_ord` for the tail (a bounded rewrite of one document, §D2.5).
- **No chunk size is enforced.** Engram has no opinion on 2 KiB vs 20 KiB; only
  `MNEMOS_DOCUMENT_MAX_CHUNKS` and `MNEMOS_ARTIFACTS_MAX_BYTES` exist as sanity ceilings,
  refused loudly rather than silently truncated.
- **Resumability**: `engram document info 41` returns `next_ord`, so an agent that
  crashed mid-ingest resumes at the right place instead of guessing or duplicating.
- **A chunk with no document is just a normal `ingest`** — unchanged behaviour.

Consequence for the plan: `MNEMOS_CHUNK_MAX_BYTES` / `MNEMOS_CHUNK_OVERLAP_BYTES` and the
extractor plugin trait are **removed** from §F and Phase 2. The chunker is not Engram's
code.

### B7. Storage audit (why this is not bloat)

| Thing | Where | Approx size |
|---|---|---|
| 1 file, 2 MB PDF | `artifacts/ab/cd/<sha>` | 2 000 000 B |
| its `Artifact` node (384-dim) | HelixDB | ~1 200 B metadata + 1 536 B embedding |
| its `Artifact` node (1536-dim) | HelixDB | ~1 200 B metadata + 6 144 B embedding |
| same file, **counterfactual**: bytes base64 in a node | HelixDB | ~2 700 000 B per node, every read |

So the graph holds ~0.1 % of the payload at 384-dim, and the ratio **improves** with file
size. Text chunks are the only cost that scales with document length, which is why the
agent — not the store — decides how much to chunk, and why `MNEMOS_DOCUMENT_MAX_CHUNKS`
caps the worst case.

---

## Part C — Domain integration

Reuse the companion doc's model verbatim; a file is not a special case.

- **`Artifact.domain` is required**, default `shared`. Routing at `attach` uses the same
  cascade: explicit `--domain` > gateway `domain.route` > `unsorted` quarantine.
- **Description text participates**: `Artifact.description` is exactly the kind of text
  the domain router already sees, so a file attached to `medicine` inherits that domain
  unless the router is confident otherwise; low confidence goes to `unsorted`, never to a
  guess.
- **`find` is domain-scoped by default**, same rule as recall: requested domain(s) +
  `shared`, quarantined domains excluded; `--cross-domain` is the explicit bridge and
  tags every result with its domain.
- **Reward isolation applies**: a negative reward on an artifact surfaced in `medicine`
  must not bury it for `cooking`. Artifacts do **not** carry `reward_score` at all
  (§B1) — the reward goes to the `Engram` chunks and their concepts, which already have
  domain-scoped reward. This is deliberate: files are not memories.
- **Consolidation is per domain**: dedupe/`RelatedTo` proposals never cross domains
  except through a `CanonicalEntity` (§A6 of the companion doc). A paper about
  "Python (snake)" and a paper about "Python (language)" stay in their domains.
- **`Document` also carries `domain`**, inherited from its first chunk; a document that
  genuinely spans domains is refused rather than guessed (split two documents).

---

## Part D — Decision-model integration (and where it must not go)

The gateway from the companion doc (`domain.route`, `engram.type`,
`memory.importance`, `memory.valence`, `concept.link`, `recall.relevance`,
`recall.answerable`, `memory.contradicts`, `memory.keep`, `concept.mitosis`,
`concept.same_as`) is reused unchanged. New decisions, each batched into a call that
already happens — **no new provider round trips**:

| Decision | Type | Call site | Batched with | Never |
|---|---|---|---|---|
| `domain.route` | choice | `attach` / `document create` | itself only when `--domain` absent | — |
| `artifact.kind` | choice (document/code/image/data/archive/other) | `attach` | `domain.route` | must not be trusted over an explicit `--kind` |
| `artifact.link` | choice (duplicate/related/supersedes/none) over candidate artifacts | consolidation only | `concept.same_as` call | never at ingest (mirror of `SameAs`) |
| `recall.relevance` | predicate ×N | recall | artifacts are extra candidates in the **same** N predicates | — |

Rules:

1. **One ingest = one decision call.** `attach` adds `artifact.kind` to the call that
   already answers `domain.route`. If the gateway is degraded, `kind` defaults from the
   extension and the artifact is still registered (§D2 of the companion doc).
2. **`find` is API-free.** Text + vector + graph fusion runs entirely locally. It returns
   `"degraded": false` trivially and can never fail because a provider is down.
3. **Downloads are API-free and provider-free.** `/artifact/<id>` does not embed, route,
   or decide — one `open(2)` and a streaming body. Latency and privacy both forbid it.
4. **Extraction and chunking are not decisions — and not Engram's work at all.** There is
   no `artifact.route_chunk` decision because there is no automatic indexing to gate: the
   agent decides what to ingest by calling `ingest --document` (§B6). Keeping parsing out
   of both the gateway *and* the store preserves the "only two wire formats" invariant and
   keeps `attach` latency flat regardless of file size or type.
5. **`artifact.link` is consolidation-only** for the same reason as `concept.same_as`:
   a wrong merge at ingest is unauditable; a proposal in the review pass is not.

---

## Part D2 — IDs, updates, deletes, and rewiring (verified against the vendored SDK)

Everything below is checked in `__vendors/helix-db` (shallow clone, commit
`76904050`), with the file:line it was read from.

### D2.1 Do the incremental ids hold up?

| Question | Answer | Evidence |
|---|---|---|
| Where does a node id come from? | A lease-based monotonic counter, `allocate() -> u64`, starting at `0`. Persisted watermark survives restart. | `crates/db/src/id_allocator.rs:4-24,152-206` |
| Can an id be reused after a delete? | **No.** The allocator never consults deleted rows; it only moves the watermark forward. `reserve_at_least` exists specifically to push past recovered ids. | `id_allocator.rs:188-206,297-330`; `crates/db/src/migrations/mod.rs:4108-4127` |
| Are ids monotonic under concurrency? | Yes — tested explicitly. | `id_allocator.rs:1150-1170` |
| Does a delete leak the id back? | No. Delete frees the row and adjacency, not the id. |
| Are edge ids separate? | Yes — `EdgeId = u64`, its own space. | `crates/ast/src/graph.rs:5-8` |

**Consequence for us: an engram/document/artifact id is a permanent handle.** It is safe to
put in a URL, an agent's notes, a `--seq` argument, or a `Supersedes` pointer, forever.
The only thing that changes is that it may return `404`/`410` after deletion (§D2.4).
This is why the plan can use bare integer ids everywhere and needs no UUIDs.

One caveat worth stating: since ids are never reused, **`forget` is not idempotent by id
reuse** — a deleted-then-recreated document gets a *higher* id, never the old one. Agents
must not treat "id 41" as a slot name.

### D2.2 Updating a node (property-level, no delete/recreate)

```rust
// verified: traversals.rs:2309 set_property, :2318 remove_property, :2323 drop
g().n(NodeRef::param("id")).set_property("title", title)   // one or more, one write
```

Rules this forces on the design:

- **Every mutable field must be a property, not derived state.** `title`, `description`,
  `tags`, `domain` are updatable in place. `chunk_ord` and `seq_pos` are *order* state and
  are only rewritten by the document renumber path (§D2.5), never by `update`.
- **`update` never touches bytes.** Changing an artifact's `description` leaves the CAS
  file alone; changing its `title` does not rename anything on disk.
- **`sha256` is immutable by design.** It *is* the content. A changed file is a new
  artifact linked with `Supersedes`; mutating the hash in place would silently corrupt
  dedupe for every other node sharing those bytes.
- **Embedding is refreshed only when text changes**: if `title|description|tags` changed,
  `update` re-embeds once and writes `embedding` in the same request. Otherwise zero
  provider calls.

### D2.3 Linking and unlinking (the graph is editable)

```rust
// verified primitives
g().n(a).add_e("Label", NodeRef::param("b"), vec![("caption", "...")])   // traversal.rs:2294
g().n(a).drop_edge_labeled(NodeRef::param("b"), "Label")                // traversal.rs:2333
g().n(a).drop_edge(NodeRef::param("b"))                                 // traversal.rs:2328
g().n(a).drop_edge_by_id(EdgeRef::param("edge_ids"))                    // traversal.rs:2345
g().e_with_label("Label").where_(...).drop()                            // traversal.rs:2357 (edges only)
```

- `link` is **idempotent by design**: the same `(from, to, label, caption)` pair read
  first and skipped if present. Duplicate edges are the one thing that genuinely rots a
  graph, and the DSL has no uniqueness constraint on edges — so the check is ours.
- `unlink` uses `drop_edge_labeled` (removes all edges of that label between the two
  nodes) or `drop_edge_by_id` when you must remove exactly one of several
  differently-captioned edges between the same pair. **This is why `engram links <id>`
  returns edge ids**: "remove Figure 6 but keep Figure 1" is only expressible by edge id.
- Both directions are writable: `Artifact → Document`, `Document → Artifact`,
  `Engram → Engram`, `Document → Document`, and so on. The graph is fully general; the
  label table in §B3 fixes *meaning*, not reachability.

### D2.4 Deleting (three distinct operations, deliberately not one)

```rust
g().n(NodeRef::param("id")).drop()      // traversal.rs:2323 — node + cascades incidents
```

Verified in `crates/db/src/execution/interpreter/mutation/ops.rs:344-376`: `drop` on a node
collects node ids, then `delete_elements(...)` with edges-before-nodes, and the observation
pass reads incident edges (`node.rs:528-560`, `717-760`) — i.e. **deleting a node removes
its incident edges; it does not orphan them.**

The three verbs exist because the three things have different value:

| Verb | Graph action | Bytes | Why this default |
|---|---|---|---|
| `forget engram <id>` | drop node + incident edges | — | a memory is disposable; this is the existing `prune` path |
| `forget document <id>` | drop `Document`, drop `HasChunk`/`ChunkOf` | — | **chunks survive as plain memories.** Deleting a container must not silently delete knowledge |
| `forget document --hard` | also drop the chunks | — | explicit, opt-in, and it names what it destroys |
| `forget artifact <id>` | drop `Artifact` + `AttachedTo`/`Mentions`/`InDomain` | **kept** | CAS bytes may be shared by other artifacts (dedupe). Files are user data; deleting them is explicit |
| `forget artifact --delete-bytes` | same, then GC the file if no other node shares its sha | deleted | only after a refcount check, else other links break |

The `--delete-bytes` refcount check is a real query, not an assumption:
`g().n_with_label_where("Artifact", Predicate::eq("sha256", …)).count()`.

### D2.5 Two rewrites that are O(document), and bounded

1. **Insert at `--at N`** shifts `chunk_ord` for the tail. This is a per-node `set_property`
   loop within one document (tens of nodes), executed in one write batch. It is the only
   operation that rewrites order, and it is bounded by `MNEMOS_DOCUMENT_MAX_CHUNKS`.
2. **Delete a middle chunk** decrements the tail the same way, or (cheaper, and the
   default) leaves a **gap**. `feed` reads by `chunk_ord` order, so gaps are harmless;
   `--compact` runs the renumber when the agent wants dense ords.

**Never renumber across documents**, and never renumber on `recall` — recall is read-only.

### D2.6 What can still go wrong, and the honest answer

| Failure | Detected by | Response |
|---|---|---|
| Node exists, `file:` link's bytes vanished | `artifact check` | `410 Gone` on download, `AttachedTo.status = orphaned`, recall still shows the metadata |
| Two `AttachedTo` edges with the same caption on one chunk | `engram links <id>` | `link` refuses (idempotent check); no silent duplicates |
| Chunk deleted from the middle | `document info` shows ord gaps | fine by default; `--compact` to densify |
| Deleted id referenced by an agent's notes | `404`/`410` | ids are never reused, so this can never resolve to a *different* node — a real safety property |
| Artifact deleted while a chunk still references it | `forget artifact` checks `AttachedTo` count first | refuses by default, `--force` unlinks then deletes |

### D2.7 Acceptance tests for this part
1. `forget document 41` leaves all its chunk engrams recallable; `forget document 41
   --hard` removes them.
2. `forget artifact 128 --delete-bytes` on a file shared by two artifacts keeps the bytes;
   the second call removes them.
3. Deleting a node leaves zero dangling edges (assert with `engram links` on every former
   neighbour).
4. `link a b --as AttachedTo --caption "Fig 1"` twice → one edge, and the second call
   reports `already_linked: true`.
5. `update` a title with an unchanged description → zero embedding calls (assert via a
   counting mock embedder).
6. A deleted id used in `--seq` → explicit `404`, never a silent attach to a new node.

---

## Part D3 — Decision-model coverage: what to replace, what to keep as LLM

Verified inventory of every LLM call and every heuristic that currently makes an
organisational decision (file:line in this repo).

### D3.1 The five LLM call sites are all decision-shaped

| Crate | Prompt output | Lines | Shape |
|---|---|---|---|
| `mnemos-emotional-tagger` | one number −1..+1 | `:33-70` | **score** |
| `mnemos-importance-scorer` | one float 0..1 | `:36-65` | **score** |
| `mnemos-concept-extractor` | JSON `[{name, confidence}]`, ≤10 | `:91-110` | **choice**, but names are generated |
| `mnemos-contradiction` | JSON `{contradicts, explanation}` | `:174-205` | **predicate** + generated prose |
| `mnemos-mitosis` | JSON `{name, confidence}`, 2-6 words | `:376-405` | **choice**, name generated |

All five do `prompt → parse → retry once with a repair hint`. That retry loop exists only
because the output is untyped. Every one maps to a canonical decision type, which removes
the repair loop and the parser.

### D3.2 Decisions currently made by magic numbers (the real gap)

| Decision | Today | Problem | file:line |
|---|---|---|---|
| Concept identity | bare `name`, global | `Python`(snake) = `Python`(lang) | `ingestion:425-434` |
| **Engram dedupe** | **nothing — unconditional write** | the same fact stored N times is N nodes | `ingestion:231-246` |
| Contradiction candidate | emotional sign differs, gap `> 0.6`, cos `> 0.70` | sign-based gate is arbitrary | `contradiction:44,46,132-149` |
| Which pairs verified | `MAX_VERIFY_PAIRS_PER_SCAN = 10` | the rest silently deferred | `contradiction:256` |
| Mitosis split | HDBSCAN size + rank, `MIN_CHILD_CONFIDENCE=0.5` | size is not meaning | `mitosis:30-33,197-209` |
| Prune/compress/promote | 6 fixed thresholds | one policy for all content | `core/config.rs:304-327` |
| Identity trait | `0.5 + conf*0.5`, `stability = 0.6` | invented constants | `cli:603-605` |
| Reranking | 9-feature linear model | saturates, domain-blind | `reranker:27-40` |
| `engram_type` | always `Episodic` | semantic/procedural unreachable | `cli:216` |
| `recall type?`/`since?` | **accepted and ignored** | dead API | `mcp-protocol:336` |

Two honest defects worth naming:

- **Compression is fake.** `compress_engram` only sets `compression_level = 1`
  (`consolidation:66-76`); `episode_raw` is never rewritten. No summarisation happens.
- **`contradictions_linked` is always `0`** on the non-aggressive path
  (`consolidation:133-136`), regardless of what was found.

### D3.3 The invariant: decisions decide, LLMs write

A decision model can only **select, rank, or classify among options you hand it**. It
cannot invent text. So:

| Must stay LLM | Why |
|---|---|
| Concept names, mitosis child names | new strings must be generated |
| Compression summaries, document/chunk titles, artifact descriptions | generation |
| Contradiction *explanation* | generation (the true/false is a decision) |

The pattern per feature is **decision decides → LLM writes only if needed**. Mitosis:
`concept.split` picks split/merge/keep over HDBSCAN-proposed groups; the LLM then names
only the chosen children. Contradiction: `memory.contradicts` gives the boolean; the
explanation is optional second-pass text.

### D3.4 New decisions, ranked

**Fixes a real defect:**

| Decision | Type | Replaces |
|---|---|---|
| `memory.dedupe` | choice (new / duplicate-of-X / update-X) | nothing exists — highest value |
| `concept.split` | choice over cluster candidates | HDBSCAN threshold guess |
| `contradiction.candidate` | predicate | emotional-sign gate |
| `memory.tier` | choice episodic/semantic/procedural | hardcoded `Episodic` |
| `memory.compress` | predicate + summary | the fake compression flag |
| `identity.emit` | predicate + score (value, stability) | `0.5+conf*0.5`, `0.6` |
| `recall.filter` | predicate over type/since | ignored params |

**Organisation:**

| Decision | Type | Effect |
|---|---|---|
| `document.topic` | choice | route a whole document once, not per chunk |
| `feed.gap` | predicate | "does this document look complete?" |
| `link.validate` | predicate | gate a proposed `RelatedTo`/`AttachedTo` |
| `recall.expand` | predicate | should the wave spread from this hit? |

### D3.5 Batching (keeps cost flat)

- **Ingest** = one call: `domain.route`, `memory.tier`, `memory.importance`,
  `memory.valence`, `memory.dedupe`, plus N `concept.link`. Six decisions, one round trip.
- **Document ingest** = one call per document: `document.topic` + `domain.route`, then
  chunks inherit both — cheaper and more consistent than routing each chunk.
- **Consolidation** = one call per sweep: `memory.keep`, `memory.contradicts`,
  `concept.split`, `artifact.link`, `link.validate`.
- **Recall** = one call: N × `recall.relevance` + `recall.answerable` (+ `recall.expand`).

### D3.6 Do not over-apply

- **Keep HDBSCAN.** Clustering 50 embeddings is genuinely better as math. Use the
  decision to interpret clusters, not to compute them.
- **Keep the CRR arithmetic.** Retrieval ranking is local, cheap, explainable.
- **Keep `mnemos-edge-weights`.** Adam on edge weights is a control loop, not a judgement.
- Anything on the hot download/feed path stays decision-free (Part D, rules 2-3).

---

## Part E — Interfaces

### E1. CLI (agent-facing, flat, no subcommand trees)

```sh
engram attach <path> --describe "..." [--title ...] [--domain d] [--kind k]
                     [--tag t]... [--attach-engram id]... [--supersedes id]
                     [--link-url URL]
engram find <query...> [--limit 5] [--domain d]... [--kind k] [--tag t] [--cross-domain]
engram find --sha <sha256>
engram artifact info <id>          # metadata + storage state + links (never bytes)
engram artifact gc [--dry-run]     # orphan CAS files, dangling nodes
engram artifact check              # verify every cas node's bytes exist
engram feed <document_id> [--from N] [--limit N]
engram recall <query> --within <document_id> [--window 2]
engram document create --title "..." [--domain d] [--source-artifact id]
engram document info <id>          # title, chunk count, next_ord, tail id

# linking (many-to-many, additive, idempotent)
engram link <from_id> <to_id> --as <edge-label> [--caption "..."] [--ord N]
engram unlink <from_id> <to_id> --as <edge-label> [--caption "..."]
engram links <id>                  # every edge in/out, with ids + labels, for repair

# update + delete (see §D)
engram update <id> --title "..." [--description "..."] [--domain d] [--tag t]...
engram forget engram <id>          # delete node + incident edges
engram forget document <id> [--keep-chunks]   # default: unlink chunks, keep memories
engram forget artifact <id> [--delete-bytes]  # default: keep CAS file (dedupe-safe)
```

`attach` prints only the id (like `ingest`), so `id=$(engram attach …)` composes.

### E2. HTTP (1:1 mirror, same envelope)

```text
POST /attach            JSON body (or multipart later); returns {"artifact_id":..}
ANY  /find              query params; returns {"results":[{artifact_id,title,score,domain,url}]}
ANY  /document          op=create|info|forget
ANY  /feed              {"document_id":..,"from":..,"limit":..} → {"chunks":[...]}
ANY  /link              {"from_id":..,"to_id":..,"label":..,"caption":..,"remove":false}
ANY  /update            {"id":..,"title":..,"description":..,"domain":..,"tags":..}
ANY  /forget            {"kind":"engram|document|artifact","id":..,"hard":false,"delete_bytes":false}
ANY  /artifact/info     {"artifact_id":..}
GET  /artifact/<id>     BYTES (not JSON) — see §E3
ANY  /artifact/gc       {"dry_run":true} → {"orphans":..,"dangling":..,"freed_bytes":..}
```

`/attach` accepts either a base64 field for small files or a server-side path when
`MNEMOS_ARTIFACTS_ALLOW_SERVER_PATH=1` (agent and daemon on one host). Multipart streaming
is a later refinement, not a prerequisite.

### E3. Download — make it trivially simple

```text
GET /artifact/128
200 OK
Content-Type: application/pdf
Content-Length: 2097152
ETag: "9f2c…"                       # sha256, immutable
Content-Disposition: inline; filename="paper.pdf"
Content-Security-Policy: sandbox
X-Engram-Artifact: id=128 storage=cas kind=document sha256=9f2c…
<bytes>
```

- `?download=1` flips to `attachment`, `?inline=0` for browsers that guess wrong.
- `If-None-Match: "9f2c…"` → `304`, so re-fetching is free.
- `Range` is answered when the backend supports it (nice-to-have; agents rarely need it).
- Errors are honest: `404` unknown id, `410 Gone` node exists but `cas` bytes are missing
  (with `{"error":"artifact bytes missing","sha256":…}`), `403` external path outside
  the allow-list.
- Only `?raw=1` + `application/octet-stream` is needed for binary safety; agents that
  want text get it from `artifact info` (`--with-text` up to
  `MNEMOS_ARTIFACTS_INLINE_TEXT_BYTES`, default 8 KiB) — never from the byte stream.

So an agent's full flow is: `find` → take `url` from the result → `curl -O <url>`. Three
commands to read order, one GET to download.

### E4. MCP tools

| Tool | Params | Returns |
|---|---|---|
| `engram_attach` | `path` or `content_base64`, `description`, `title?`, `domain?`, `kind?`, `tags?`, `attach_engram?` | `{"artifact_id":..,"deduped":bool}` |
| `engram_find` | `query` or `sha256`, `limit?`, `domain?`, `kind?`, `tag?`, `cross_domain?` | `{"results":[{artifact_id,title,description,score,domain,url}]}` |
| `engram_artifact` | `artifact_id`, `with_text?` | metadata + `url` (+ text) |
| `engram_document` | `op: create\|info\|forget`, `title?`, `document_id?`, `keep_chunks?` | `{document_id, title, chunk_count, next_ord}` |
| `engram_ingest` | `text`, `document_id?`, `at?`, `attach?`, `caption?` | `{"engram_id":..,"chunk_ord":..}` |
| `engram_feed` | `document_id`, `from?`, `limit?` | `{"chunks":[{ord,engram_id,text,artifacts:[...]}]}` |
| `engram_link` | `from_id`, `to_id`, `label`, `caption?`, `ord?`, `remove?` | `{"linked":bool,"edge_id":..}` |
| `engram_update` | `id`, `title?`, `description?`, `domain?`, `tags?` | `{"updated":bool,"reembedded":bool}` |
| `engram_forget` | `kind: engram\|document\|artifact`, `id`, `hard?`, `delete_bytes?` | `{"deleted":bool,"bytes_deleted":bool,"refused_reason?":..}` |

`engram_artifact` never returns bytes; it returns the URL. Agents that can read files
locally (opencode, Cursor) should prefer the on-disk path when
`MNEMOS_ARTIFACTS_EXPOSE_LOCAL_PATH=1`, otherwise the URL.

---

## Part F — Configuration (all optional, all defaulted)

```text
MNEMOS_BACKEND=disk
MNEMOS_DATA_ROOT=./data/helix

# Artifacts
MNEMOS_ARTIFACTS=1                          # 0 = endpoints 404, attach refuses
MNEMOS_ARTIFACTS_DIR=                       # default: $MNEMOS_DATA_ROOT/artifacts
MNEMOS_ARTIFACTS_MAX_BYTES=268435456        # 256 MiB per file
MNEMOS_ARTIFACTS_ALLOW_EXTERNAL=0           # allow `storage=file` links
MNEMOS_ARTIFACTS_ROOTS=                     # csv of allowed absolute roots
MNEMOS_ARTIFACTS_ALLOW_SERVER_PATH=0        # POST /attach with a server-side path
MNEMOS_ARTIFACTS_INLINE_TEXT_BYTES=8192     # artifact info --with-text cap
MNEMOS_ARTIFACTS_EXPOSE_LOCAL_PATH=0

# Documents / feed
# NOTE: no chunk-size or overlap knobs — Engram does not chunk (§B6).
MNEMOS_DOCUMENT_MAX_CHUNKS=4096
MNEMOS_SEQ_FLAT=0                           # 1 = old flat sequential_chain shape

# Indexes (created idempotently on boot, stamp-versioned)
MNEMOS_INDEXES_AUTO=1
```

---

## Part G — Phases, acceptance, and what is deliberately not built

### Phase 0 — Order, honestly (no new node types, no migration)

- `seq_head` / `seq_pos` / `seq_ord` on `Engram`; filled by `ingest_sequential`.
- `temporal_ids` returns `(id, pos)`; `first()` removed; fan-out preserved.
- `sequence_info` / `follow_sequence` return levels; flat shape behind `MNEMOS_SEQ_FLAT`.
- Recall projects the seq fields → annotation with zero extra reads.

**Accept:** a 3-chain fixture (one with fan-out at pos 1) reports identical
`seq_pos` from recall annotation, `sequence_info`, and `feed`; `follow_sequence` returns
both siblings; a 40-chunk document recall costs 0 extra DB reads per row (count
assertions in a test, not by eye).

### Phase 1 — Artifacts, metadata only

- `Artifact` node + `attach` + CAS writer + dedupe by sha256 + `find` (text + vector +
  exact) + `GET /artifact/<id>` + `artifact info|gc|check`.
- `attach` hashes and stores bytes; it **never parses the file's content**.
- Index bootstrap becomes `ensure_indexes()` (Engram vector, Artifact vector, Artifact
  text, Artifact equality).

**Accept:** attach the same 2 MiB file twice → one CAS file, one node, second call
returns `deduped: true`; killing the process between steps 2 and 6 leaves only an orphan
file that `gc` removes and `check` reports clean; `find` returns the file by a phrase
that appears only in its `description` (text) **and** by paraphrase (vector) with no
provider call; `curl` of the returned URL yields byte-identical content and a matching
`ETag`.

### Phase 2 — Documents and feed

- `Document` node, `HasChunk`/`ChunkOf`, `feed`, `recall --within`.
- `document create|info`, `ingest --document <id> [--at N]`, `next_ord` resumability.
- **No extractor, no chunker, no `--index`** — the agent supplies chunks (§B6).
- `link`/`unlink`/`links`, `update`, `forget engram|document|artifact` (§D2).

**Accept:** `feed` returns all chunks in order exactly once; `recall --within` returns
each hit with its immediately-above and immediately-below chunks; an agent that ingests 3
of 8 chunks, crashes, and re-reads `document info` resumes at `next_ord = 3` with no
duplicates; `forget document` leaves its chunks recallable; `link` is idempotent; a
deleted id in `--seq` returns `404` rather than silently attaching.

### Phase 3 — Auto-linking and consolidation decisions

- `link`/`unlink`/`links` ship in Phase 2; this phase adds **automatic** proposals only.
- `artifact.link` in the review pass; `RelatedTo`/`Supersedes` written automatically only
  there (an explicit `engram link … --as RelatedTo` is still allowed and recorded).
- `Mentions` from artifact chunks → existing domain concepts.

**Accept:** no `RelatedTo` edge exists without an audit record of the decision that
created it; cross-domain `RelatedTo` is refused; dedupe proposals never auto-apply.

### Phase 4 — Domains and decisions wired in

Depends on the companion doc's Phases 0–1 landing first. `Artifact.domain`,
`InDomain`, domain-scoped `find`, `--cross-domain`, `artifact.kind` +
`artifact.route_chunk` batched into the ingest decision call.

**Accept:** zero cross-domain leakage in `find` over a two-domain fixture; killing every
provider leaves `find` byte-for-byte unchanged and `attach` working with
`kind` from the extension and `route_chunk` defaulted.

### Explicitly not built (and why)

- **No bytes, base64, or extracted full text in the graph.** This is the whole point of
  §B7; if a future feature wants full text searchable, it indexes chunk *Engrams*, not
  the artifact node.
- **No document parsing or chunking inside Engram.** The agent extracts and chunks; Engram
  stores chunks via `ingest --document` (§B6). No pdf/docx/html/OCR dependencies.
- **No generic S3/object-store artifact backend yet.** `MNEMOS_BACKEND=object` already
  moves the *graph*; artifacts stay on local disk until someone needs shared storage.
  The `storage`/`locator` pair is the seam where that lands later.
- **No streaming multipart upload, no resumable uploads.** Server-side path + base64 is
  enough for the agent-on-same-host case; multipart is a refinement.
- **No encryption at rest for artifacts.** Documented as out of scope; the deployment
  owns disk encryption.
- **No automatic re-index on file change.** `file:` links are read-only and can rot;
  `artifact check` is the honest answer, not a watcher.
- **No decision model in `find` or downloads.** Stated as an invariant, tested by
  killing providers (§Phase 4 accept).

---

## Part H — Open questions (resolve before Phase 1)

1. **`Document` vs. "just a chain"?** A `Document` node costs one node + N edges and buys
   a title, a domain, and `feed` by range. Cheaper alternative: only `seq_head` +
   `chunk_ord` on chunks, no document node. Recommendation: keep `Document` — a title is
   what makes `find` results legible to an agent, a title is what `--document` appends to,
   and the node is one per file.
2. **Should `Artifact.description` be user-written only, or auto-summarised?** Auto-summary
   = one more provider call per attach. Recommendation: user/agent-written now; an
   explicit `artifact describe <id>` command later if needed.
3. **Do artifacts participate in the wave?** Recommendation: yes via `Mentions`/`HasChunk`
   only, at a lower edge weight than `Recalls`, and never as CRR seeds.
4. **Dedupe granularity.** sha256 catches byte-identical files only; the same paper as
   `.pdf` and `.md` is two artifacts. Recommendation: that is correct — link them with
   `RelatedTo` in consolidation, never merge bytes.
5. **Retention.** Should `gc` delete artifacts whose engram `decay` would have pruned?
   Recommendation: no. Files are user data, not learned memory; deleting them is explicit.
6. **Middle-chunk delete: gap or renumber?** Recommendation: gap by default (cheap, and
   `feed` reads by ord order, so a gap is invisible), `--compact` for dense ords when an
   agent wants `chunk_ord == position`.
7. **Who sets `chunk_ord` — client or server?** Recommendation: server, from the document
   tail, so an agent cannot interleave two documents' chains or duplicate an ord. `--at N`
   stays available for deliberate inserts.
