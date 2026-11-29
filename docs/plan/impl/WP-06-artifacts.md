# WP-06 — Artifacts

**Wave:** B · **Owns:** `crates/mnemos-artifacts/**` (new), `crates/mnemos-mcp-http` · **Depends on:** WP-01, WP-02, WP-03

**Produces:** CAS bytes on disk; `Artifact` node; `find`; `GET /artifact/<id>`

---

## Non-negotiables (from the architecture doc)

1. **No bytes, no base64, no extracted text in HelixDB.** Ever.
2. **Bytes durable before the node exists.** A node must never point at missing bytes.
3. **Path derived from a hex-validated hash**, never from user input.
4. **`sha256` is immutable.** A changed file is a new artifact + `Supersedes`.
5. **Caption/ord live on the `AttachedTo` edge**, not on the artifact.

---

## ADD — workspace crate

`Cargo.toml` (workspace members + deps):

```toml
    "crates/mnemos-artifacts",
```

```toml
mnemos-artifacts = { path = "crates/mnemos-artifacts" }
```

`crates/mnemos-artifacts/Cargo.toml`:

```toml
[package]
name = "mnemos-artifacts"
version.workspace = true
edition.workspace = true
license.workspace = true

[dependencies]
mnemos-core = { workspace = true }
mnemos-storage = { workspace = true }
mnemos-telemetry = { workspace = true }
mnemos-embedding-trait = { workspace = true }
helix-db = { workspace = true }
serde = { workspace = true }
serde_json = { workspace = true }
tokio = { workspace = true }
chrono = { workspace = true }
sha2 = "0.11"
mime_guess = "2"
[lints]
workspace = true
```

> **Dependency reality check (verified in `Cargo.lock`):**
> - `sha2` **is** present, at **0.11.0** (line 4065) — it is transitive today. Pin to `0.11`
>   to match the lock, or adding `0.10` pulls a second copy.
> - `hex` is **not** present. Do not add it — write the 12-line encoder instead
>   (`fn to_hex(bytes: &[u8]) -> String`); the format is trivial and it keeps the dependency
>   surface flat.
> - `mime_guess` is **not** present; it is a new direct dependency and must be justified in
>   the PR. Alternative with zero new deps: a 20-line extension match table covering
>   pdf/md/txt/html/docx/png/jpg/svg/json/csv/zip. Prefer the table if `kind` only needs the
>   six buckets in `01-schema-types.md`.

## ADD — CAS layout & the `Cas` type

```rust
pub struct Cas { root: PathBuf }

impl Cas {
    /// `root/ab/cd/<sha256>` — path derived ONLY from a hex-validated hash.
    pub fn path_for(&self, sha256: &str) -> Option<PathBuf> {
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;                      // rejects "../", NUL, unicode lookalikes
        }
        let sha = sha256.to_ascii_lowercase();
        Some(self.root.join(&sha[0..2]).join(&sha[2..4]).join(&sha))
    }

    /// Stream `src` into `tmp/<uuid>`, hashing while copying, then fsync+rename.
    pub async fn store_from_path(&self, src: &Path) -> Result<StoredFile>;
    pub async fn store_from_bytes(&self, bytes: &[u8]) -> Result<StoredFile>;
    /// Open for streaming download. Error distinguishes missing (410) from denied.
    pub async fn open(&self, sha256: &str) -> Result<tokio::fs::File>;
    /// Walk the tree and yield every present hash.
    pub fn scan(&self) -> Result<Vec<String>>;
}

pub struct StoredFile {
    pub sha256: String,
    pub size_bytes: i64,
    /// True when the destination already existed (dedupe hit).
    pub existed: bool,
}
```

Write protocol (must be in this order):

```text
1. create_dir_all(root/{tmp,ab,cd}) as needed
2. open src → read in 64 KiB chunks → sha256.update(chunk) + write to tmp/<uuid>
3. file.sync_all().await                      ← durability
4. path = path_for(hex(sha))
5. if path.exists(): remove tmp file; return StoredFile { existed: true }
6. tokio::fs::rename(tmp, path).await          ← atomic within one filesystem
```

`tmp` must be **inside `root`** so the rename cannot cross a filesystem (EXDEV). Assert this
in a test.

## ADD — registration

```rust
pub struct ArtifactRegistry {
    storage: Storage,
    cas: Cas,
    embedder: Box<dyn EmbeddingProvider>,
    docs: DocumentsConfig,        // for nothing yet; kept for 05 wiring
}

pub struct RegisterRequest {
    pub path: Option<PathBuf>,     // server-side copy (cas)
    pub bytes: Option<Vec<u8>>,    // small inline upload
    pub link_url: Option<String>,  // storage=url
    pub link_path: Option<PathBuf>,// storage=file (needs allow_external)
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub kind: String,
    pub domain: String,
    pub attach_to: Vec<u64>,       // engram ids
    pub supersedes: Option<u64>,
    pub caption: String,           // used for every attach in this call
}

pub struct RegisterOutcome {
    pub artifact_id: u64,
    pub deduped: bool,
}
```

Order of operations (identical to the doc, this is the crash invariant):

```text
1. hash + store bytes to CAS                      (skip for link-only)
2. dedupe: get_artifact_by_sha(sha) → exists? link & return
3. embed(title + description + tags)             ← exactly ONE vector
4. create Artifact node
5. link: InDomain, AttachedTo*(caption), MENTIONS?, SUPERSEDES?
```

Step 2 **must** run before the embedding call: a dedupe hit should cost zero provider calls.

`kind` default: derive from extension via `mime_guess` when the caller omits it
(document/code/image/data/archive/other). Never fail on unknown — `other`.

`storage=file` validation:

```rust
fn validate_external(path: &Path, cfg: &ArtifactsConfig) -> Result<PathBuf> {
    if !cfg.allow_external { return Err(/* clear message naming the env var */); }
    let canon = path.canonicalize()?;                        // resolves symlinks
    let ok = cfg.roots.iter().any(|r| {
        Path::new(r).canonicalize().map(|root| canon.starts_with(&root)).unwrap_or(false)
    });
    if !ok { return Err(/* names the path and the roots */); }
    Ok(canon)
}
```

## ADD — queries (all in `mnemos-artifacts`)

Each label/property needs its own `#[query]` fn. Minimum set:

```rust
#[query] fn create_artifact(/* fields */);
#[query] fn get_artifact(artifact_id: i64);              // value_map of all props
#[query] fn get_artifact_by_sha(sha256: String);         // returns id or empty
#[query] fn list_artifacts_for_engram(engram_id: i64);   // AttachedTo reverse
#[query] fn connect_attached_to(artifact_id: i64, engram_id: i64, caption: String, ord: i64);
#[query] fn drop_attached_to(artifact_id: i64, engram_id: i64);   // by label
#[query] fn connect_in_domain(artifact_id: i64, domain: String);
#[query] fn connect_mentions(artifact_id: i64, concept_id: i64);
#[query] fn search_artifacts_text(query: String, k: i64);         // BM25 → $score
#[query] fn search_artifacts_vector(query_embedding: Vec<f32>, k: i64);
#[query] fn delete_artifact_node(artifact_id: i64);               // node + cascade
#[query] fn count_artifacts_by_sha(sha256: String);               // refcount for --delete-bytes
```

`search_artifacts_text` — the **only** new search mechanism, and it is already in the SDK:

```rust
#[query]
fn search_artifacts_text(query: String, k: i64) {
    read_batch()
        .var_as(
            "hits",
            g().text_search_nodes_with("Artifact", "description", query, k, None)
                .value_map(Some(vec![
                    "$id", "$score", "title", "description", "kind", "domain",
                    "sha256", "size_bytes", "mime", "tags",
                ])),
        )
        .returning(["hits"])
}
```

Verified: `text_search_nodes_with` is a source stage
(`__vendors/helix-db/crates/ast/src/traversal.rs:1518-1533`) and BM25 score is exposed as
the virtual property `$score` (`crates/db/src/execution/interpreter/access/restricted_text.rs:63`).

## ADD — `find` (fusion, API-free)

```rust
pub struct FindHit {
    pub artifact_id: u64,
    pub title: String,
    pub description: String,
    pub kind: String,
    pub domain: String,
    pub score: f64,
    /// "/artifact/<id>"
    pub url: String,
    /// Which signals fired: ["text"], ["vector"], ["text","vector"], ["exact"]
    pub matched: Vec<String>,
}

pub async fn find(&self, q: &FindQuery) -> Result<Vec<FindHit>>;
```

Fusion rules (do not invent anything fancier):

1. Run text search (k = `limit * 4`) and vector search (k = `limit * 4`) concurrently.
2. Normalize BM25 before fusing — it is unbounded:
   `text_norm = s / (s + s_max_of_set)`. **Never** mix raw BM25 with cosine.
3. Reciprocal-rank fuse: `score = Σ 1/(60 + rank_i)` over each list.
4. Exact sha lookup short-circuits and returns immediately.
5. Dedupe by `artifact_id`, keep the union of `matched`.
6. **No reranker, no decision call.** This is an invariant (`docs/documents-artifacts-and-feed.md` Part D rule 2).

## ADD — download

Streaming, not buffered. In `mnemos-mcp-http`:

```rust
GET /artifact/<id>
  200 → Content-Type, Content-Length, ETag "\"<sha256>\"",
        Content-Disposition inline; filename="…", 
        Content-Security-Policy: sandbox,
        X-Engram-Artifact: id=… storage=… kind=… sha256=…
  304 → If-None-Match matches
  403 → external path outside allow-list
  404 → unknown id
  410 → node exists, bytes missing (body names the sha256)
```

`Content-Disposition` filename must be RFC 6266-safe: strip CR/LF/quotes, and emit
`filename*=UTF-8''…` percent-encoded when the name is non-ASCII. A raw `"` or newline in a
filename is a header-injection bug, not a cosmetic issue.

Body: `tokio_util::io::ReaderStream` → `StreamBody`. `tokio-util` is present in `Cargo.lock`
(transitively) — but confirm the `io` feature is enabled before relying on it; if not, add
`tokio-util = { version = "0.7", features = ["io"] }` as a direct dependency and note it.

## MODIFY — `ensure_indexes` (see 10, listed here for ordering)

Three artifact indexes are required or every search fails:

```
Artifact.embedding        vector  (dim from EMBEDDING_DIM)
Artifact.description      text
Artifact.sha256           equality
Artifact.domain           equality
```

## MODIFY — recall payload (small, but belongs here)

`mnemos-retrieval` fills `ResonanceResult.artifacts` for surfaced engrams. Do it as **one**
batched query, not N:

```rust
#[query]
fn artifacts_for_engrams(engram_ids: Vec<i64>) {
    let _ = &engram_ids;
    read_batch()
        .var_as(
            "links",
            g().n(NodeRef::param("engram_ids"))
                .in_(Some("AttachedTo"))
                .value_map(Some(vec!["$id", "title", "kind", "mime", "size_bytes", "ord", "caption"])),
        )
        .returning(["links"])
}
```

> If `NodeRef::param` cannot take a list, do `for_each` batching (`crates/ast/src/batch.rs:39-49`
> exposes `BatchEntry::ForEach`) or fall back to one query per surfaced row, capped at the
> recall limit. Record which path was taken in telemetry so the cost is visible.

## DO NOT

- **Do not** store `episode_raw`-style extracted text on `Artifact`. Chunks are Engrams.
- **Do not** parse the file in `attach`. Hashing is the only read.
- **Do not** embed `description` per chunk. One vector per artifact.
- **Do not** auto-delete bytes on `forget artifact`. Refcount first, and only with
  `--delete-bytes`.
- **Do not** let `locator` hold a user-supplied relative path for `storage=cas`. Derive it.

## Tests

**Pure:**
1. `path_for` rejects `../`, 63/65 chars, non-hex, uppercase-normalizes correctly.
2. Header filename sanitizer strips `"`, CR, LF; percent-encodes non-ASCII.
3. BM25 normalization: monotonically increasing, in `[0,1)`, single-element set → `0.5`.

**Filesystem (tempdir):**
4. `store_from_bytes` twice with identical bytes → one file, second `existed: true`.
5. `tmp` and `root` on the same fs (assert `rename` does not EXDEV) — the test fails loudly
   if the layout is changed to cross-fs.
6. Kill between step 1 and step 4 (simulate by not writing the node): `scan()` finds the
   file, node absent → `gc` removes it.

**In-memory DB + tempdir:**
7. Register the same 2 MiB file twice → one CAS file, one node, second `deduped: true`, and
   **zero** embedding calls on the second call (counting mock embedder).
8. `find` by a phrase present only in `description` returns the artifact via `text`; a
   paraphrase returns it via `vector`; both with `matched` listing the right signals.
9. `GET /artifact/<id>` returns byte-identical content and an `ETag` equal to the sha256.
10. Delete the CAS file → download is `410` with the sha256 in the body; `artifact check`
    reports it; recall still shows the metadata.

## Acceptance

- [ ] dedupe works and costs no provider call
- [ ] bytes-before-node invariant holds under simulated crash
- [ ] three index types exist and `find` uses all of them
- [ ] no bytes/base64 in any node property (assert by scanning a fixture DB for a known
      file's first bytes — this is a cheap, high-value guard test)
- [ ] `find` performs zero provider calls (counting mock)

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
