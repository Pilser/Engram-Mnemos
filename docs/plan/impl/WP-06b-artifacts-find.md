# WP-06b — Artifacts: find & download

**Wave:** B · **Owns:** `crates/mnemos-artifacts/src/find.rs`, `crates/mnemos-mcp-http` · **Depends on:** WP-06a, WP-03

**Produces:** `find` (text + vector + exact fusion, API-free) and `GET /artifact/<id>`

**Split from WP-06.** This half is read-only: discovery and byte delivery. It assumes
WP-06a's `Cas`, registration, and the `Artifact` node already exist.

---

## Mission

An agent asks a question in words and gets the file back in one round trip. `find` never
calls a provider — that is an invariant, not an optimisation.

## ADD — `find`

```rust
pub struct FindHit {
    pub artifact_id: u64,
    pub title: String,
    pub description: String,
    pub kind: String,
    pub domain: String,
    pub score: f64,
    pub url: String,          // "/artifact/<id>"
    pub matched: Vec<String>, // "text" | "vector" | "exact"
}

pub async fn find(&self, q: &FindQuery) -> Result<Vec<FindHit>>;
```

Two new queries:

```rust
#[query]
fn search_artifacts_text(query: String, k: i64);
// g().text_search_nodes_with("Artifact", "description", query, k, None)
//   .value_map(Some(vec!["$id","$score","title","description","kind","domain",
//                        "sha256","size_bytes","mime","tags"]))

#[query]
fn search_artifacts_vector(query_embedding: Vec<f32>, k: i64);
```

Verified: `text_search_nodes_with` is a source stage
(`__vendors/helix-db/crates/ast/src/traversal.rs:1518-1533`) and BM25 surfaces as the
virtual property `$score` (`crates/db/src/execution/interpreter/access/restricted_text.rs:63`).

Fusion rules — do not invent anything fancier:

1. Run text (k = `limit*4`) and vector (k = `limit*4`) concurrently.
2. Normalise BM25 **before** fusing — it is unbounded: `text_norm = s / (s + s_max_of_set)`.
   Never mix a raw BM25 number with a cosine.
3. Reciprocal-rank fuse: `score = Σ 1/(60 + rank_i)`.
4. Exact sha lookup short-circuits and returns immediately.
5. Dedupe by `artifact_id`, union the `matched` signals.
6. **No reranker, no decision call.** Assert this with a counting mock provider that must
   see zero calls.

## ADD — download

`GET /artifact/<id>` in `mnemos-mcp-http`. **Binary, not JSON** — it must be dispatched
before `mirror_command`, or it gets wrapped in `{"ok":…,"data":…}`.

```text
200 → Content-Type, Content-Length, ETag "\"<sha256>\"",
       Content-Disposition inline; filename="…",
       Content-Security-Policy: sandbox,
       X-Engram-Artifact: id=… storage=… kind=… sha256=…
304 → If-None-Match matches the sha
403 → storage=file outside the allow-list
404 → unknown id
410 → node exists, bytes missing (body names the sha256)
```

`Content-Disposition` filename must strip CR/LF/quotes and percent-encode non-ASCII
(`filename*=UTF-8''…`). A raw quote or newline in a filename is header injection.

Body: `tokio_util::io::ReaderStream` → `StreamBody`. `tokio-util` is in the lock
transitively; confirm the `io` feature is enabled before relying on it.

## ADD — recall payload

`ResonanceResult.artifacts` is filled for surfaced engrams, as **one batched** query:

```rust
#[query]
fn artifacts_for_engrams(engram_ids: Vec<i64>);
// .in_(Some("AttachedTo")).value_map(Some(vec!["$id","title","kind","mime",
//                                              "size_bytes","ord","caption"]))
```

If `NodeRef::param` cannot take a list, use `BatchEntry::ForEach`
(`crates/ast/src/batch.rs:39-49`), or fall back to one query per surfaced row capped at the
recall limit. Record which path was taken in telemetry so the cost is visible.

## DO NOT

- Wrap the download in the JSON envelope.
- Let `find` touch a provider.
- Return bytes from an MCP tool; return the `url`.
- Mix raw BM25 with cosine before normalising.

## Tests

1. `find` by a phrase only in `description` returns the artifact via `text`; a paraphrase
   returns it via `vector`; `matched` lists the right signals.
2. BM25 normalisation: monotonic, in `[0,1)`, single-element set → `0.5`.
3. `find` performs **zero** provider calls (counting mock).
4. `GET /artifact/<id>` returns byte-identical content and `ETag == sha256`.
5. Delete the CAS file → `410` with the sha256 in the body; recall still shows metadata.
6. Filename sanitizer: quotes/CR/LF stripped, non-ASCII percent-encoded.

## Acceptance

- [ ] `find` uses all three signals and never calls a provider
- [ ] download streams bytes with the right headers
- [ ] 410 vs 404 vs 403 are distinguishable
- [ ] recall shows attached artifacts with captions

## Handoff note

_Not started._
