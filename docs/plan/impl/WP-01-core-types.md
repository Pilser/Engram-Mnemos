# WP-01 — Core Types

**Wave:** A · **Owns:** `crates/mnemos-core/**` · **Depends on:** nothing

**Produces:** New node shapes + edge-label constants; zero behaviour change

---

## Why this is first

Every later work order adds properties to nodes. If writes land before the shape is fixed,
changing a field means migrating real data. Declaring all optional fields now costs nothing
— legacy rows simply never set them — and removes migration from the critical path.

The rule for this work order: **add fields, change no semantics.** After 01, the binary
behaves exactly as before. Nothing reads the new fields yet.

---

## ADD — `Engram` new properties

`crates/mnemos-core/src/types.rs:38-56`

Append to the struct. All `Option` / `#[serde(default)]` so old rows deserialize.

```rust
    // ---- order (§documents-artifacts-and-feed A2) ----
    /// First engram id of this sequential chain. None = not sequential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_head: Option<EngramId>,
    /// 0-based position in the chain. Fan-out siblings share a value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_pos: Option<i64>,
    /// Global tie-break, monotonic with write order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_ord: Option<i64>,
    // ---- document membership (§05) ----
    /// Owning Document node id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_id: Option<u64>,
    /// 0-based reading order inside the Document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_ord: Option<i64>,
    // ---- domains (§07) ----
    /// Domain slug; "shared" for legacy/unrouted rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
```

## ADD — `EngramCandidate`

`crates/mnemos-core/src/types.rs:92-128`. The query projection carries these, so the
struct must too (otherwise `serde` drops them and recall cannot annotate for free).

```rust
    #[serde(default)]
    pub seq_head: Option<EngramId>,
    #[serde(default)]
    pub seq_pos: Option<i64>,
    #[serde(default)]
    pub document_id: Option<u64>,
    #[serde(default)]
    pub chunk_ord: Option<i64>,
    #[serde(default)]
    pub domain: Option<String>,
```

## ADD — `ResonanceResult`

`crates/mnemos-core/src/types.rs:132-147`. Same five fields, so the CLI/MCP layer can
render order and domain without a second query.

```rust
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_head: Option<EngramId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_pos: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_ord: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
```

## ADD — `Concept.domain`

`crates/mnemos-core/src/types.rs:60-69`

```rust
    /// Domain slug. With domains enabled, identity is (domain, name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
```

## ADD — `Identity.domain`

`crates/mnemos-core/src/types.rs:73-81`

```rust
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
```

## ADD — four new node types

New section at the end of the file, before the helpers. Keep them plain data, no methods
beyond constructors, so they stay cheap to derive.

```rust
// ---------------------------------------------------------------------------
// New node types (docs/documents-artifacts-and-feed, docs/multi-domain-*)
// ---------------------------------------------------------------------------

/// Logical container with a fixed reading order. NOT a memory: no embedding,
/// no reward, no decay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    pub id: Option<u64>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "shared_domain")]
    pub domain: String,
    /// File this came from, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_artifact: Option<u64>,
    /// Maintained counter (cheap, avoids a scan in status/feed).
    #[serde(default)]
    pub chunk_count: i64,
    /// Next append position; `document info` returns it for crash resume.
    #[serde(default)]
    pub next_ord: i64,
    /// Last chunk id, so append is one point read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_id: Option<u64>,
    pub created_at: String,
    pub updated_at: String,
}

/// File metadata. Bytes live on disk (CAS), never here.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifact {
    pub id: Option<u64>,
    /// Content hash: CAS key + dedupe key. Immutable.
    pub sha256: String,
    /// "cas" | "file" | "url"
    pub storage: String,
    /// Derived from sha256 (cas) or an allow-listed path / URL.
    pub locator: String,
    pub size_bytes: i64,
    pub mime: String,
    /// "document" | "code" | "image" | "data" | "archive" | "other"
    pub kind: String,
    pub title: String,
    /// The searchable text. BM25 indexes this property.
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_id: Option<u64>,
    #[serde(default = "shared_domain")]
    pub domain: String,
    /// ONE vector: embed(title + description + tags).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<Vec<f32>>,
    pub created_at: String,
    #[serde(default)]
    pub source_uri: String,
}

/// Logical domain. One per namespace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Domain {
    pub id: Option<u64>,
    /// Stable slug: "medicine", "code.rust", "cooking".
    pub name: String,
    /// Fed to the router as the option description.
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Centroid of member engrams (routing hint only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<Vec<f32>>,
    /// true => excluded from default recall/find.
    #[serde(default)]
    pub quarantine: bool,
    pub created_at: String,
}

/// Per-domain calibrated thresholds + counters (decision doc Part E).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DomainPolicy {
    pub id: Option<u64>,
    pub domain: String,
    pub tau_relevance: f64,
    pub tau_abstain: f64,
    pub tau_route_in: f64,
    pub tau_route_out: f64,
    /// Samples behind the current thresholds; 0 = still at defaults.
    #[serde(default)]
    pub sample_count: i64,
    #[serde(default)]
    pub rewarded: i64,
    #[serde(default)]
    pub unrewarded: i64,
    pub updated_at: String,
}

/// Cross-domain canonical entity (decision doc A6).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalEntity {
    pub id: Option<u64>,
    pub name: String,
    #[serde(rename = "type", default)]
    pub entity_type: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<Vec<f32>>,
    pub created_at: String,
}

/// Default domain for legacy/unrouted rows.
#[must_use]
pub fn shared_domain() -> String {
    "shared".to_string()
}

/// Reserved quarantine domain for low-confidence routing.
pub const DOMAIN_SHARED: &str = "shared";
pub const DOMAIN_UNSORTED: &str = "unsorted";
```

> `shared_domain` must be a free fn, not `String::default`, so `#[serde(default = "...")]`
> can name it. Keep both constants here so no other crate redeclares the strings.

## ADD — edge label constants

`crates/mnemos-core/src/lib.rs` (currently re-exports only). One module so no crate
typos a label.

```rust
/// Every edge label the engine writes. The DSL needs static strings, so each
/// label still gets its own `#[query]` fn; these constants keep the *names* in
/// one place and make the dispatch `match` exhaustive.
pub mod edges {
    // existing
    pub const RECALLS: &str = "Recalls";
    pub const ABSTRACTS_TO: &str = "AbstractsTo";
    pub const REINFORCES: &str = "Reinforces";
    pub const CONTRADICTS: &str = "Contradicts";
    pub const DEFINES: &str = "Defines";
    pub const SPAWNED_FROM: &str = "SpawnedFrom";
    pub const TEMPORAL_SEQUENCE: &str = "TemporalSequence";
    // new (05 documents, 04 artifacts, 07 domains)
    pub const HAS_CHUNK: &str = "HasChunk";
    pub const CHUNK_OF: &str = "ChunkOf";
    pub const REFERENCES: &str = "References";
    pub const ATTACHED_TO: &str = "AttachedTo";
    pub const MENTIONS: &str = "Mentions";
    pub const IN_DOMAIN: &str = "InDomain";
    pub const DERIVED_FROM: &str = "DerivedFrom";
    pub const RELATED_TO: &str = "RelatedTo";
    pub const SUPERSEDES: &str = "Supersedes";
    pub const SAME_AS: &str = "SameAs";
    pub const RELATED_ACROSS: &str = "RelatedAcross";
}
```

## ADD — `ArtifactRef` (recall payload)

So a recall hit can render "these files hang off me" without a second round trip.

```rust
/// One file attached to a surfaced engram, with the edge's own caption.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub artifact_id: u64,
    /// From the AttachedTo edge, not the Artifact node: the same file can carry
    /// different captions in different places (§B3a).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub caption: String,
    #[serde(default)]
    pub ord: i64,
    pub kind: String,
    pub title: String,
    pub mime: String,
    pub size_bytes: i64,
    /// Ready-to-fetch path: "/artifact/<id>".
    pub url: String,
}

/// One document this engram sits in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentRef {
    pub document_id: u64,
    pub title: String,
    pub chunk_ord: i64,
}
```

And add to `ResonanceResult` (`:132-147`):

```rust
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<ArtifactRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<DocumentRef>,
```

## DO NOT

- **Do not** add `#[serde(deny_unknown_fields)]` anywhere. Legacy rows must still parse.
- **Do not** make any new field required (`String`, `i64`) on `Engram`/`Concept`/
  `Identity`. Optional only. `Document`/`Artifact`/`Domain` are new labels, so their
  required fields are fine.
- **Do not** add a `domain` default to `Concept`/`Identity` via `#[serde(default)]` on the
  *write* path yet — that lands in WP-10. Here, types only.
- **Do not** touch `EMBEDDING_DIM` (`:173`). Dimensions are per-store and already
  configurable via `EMBEDDING_DIM`.

## REMOVE

Nothing. This work order is purely additive.

## Tests

Pure, no DB:

1. `Engram` with no new fields deserializes from a legacy JSON fixture (the pre-01 shape)
   and all new fields are `None`.
2. `Engram` round-trips with all new fields set.
3. `Artifact` requires `sha256`/`storage`/`locator`; deserializing without them fails (this
   is intended — artifacts are always created by us).
4. `shared_domain()` returns `"shared"`, and `Document::default()`-shaped JSON without
   `domain` gets it.
5. Every constant in `edges::` is unique (a `HashSet` length assertion) — catches a
   copy-paste duplicate before it becomes a silent graph corruption.

## Acceptance

- [ ] workspace compiles with new types unused (no `dead_code` warnings: all new items are
      `pub`, and they are re-exported from `mnemos_core::lib`)
- [ ] legacy fixture test passes
- [ ] `edges::` uniqueness test passes
- [ ] zero behaviour change: `ingest`, `recall`, `stats` outputs are byte-identical to
      before this work order (assert on a fixture DB snapshot)

## Handoff note

_Built 2026-11-29, commit `1c8dd1e`, CI run `46314668887` (green)._

**Landed:**
- `Engram`: `seq_head`, `seq_pos`, `seq_ord`, `document_id`, `chunk_ord`, `domain` — all
  `Option` with `#[serde(default, skip_serializing_if)]`.
- `EngramCandidate`: the five projection fields. `ResonanceResult`: the same five plus
  `artifacts: Vec<ArtifactRef>` and `documents: Vec<DocumentRef>`.
- `Concept.domain`, `Identity.domain`.
- `Document`, `Artifact`, `Domain`, `DomainPolicy`, `CanonicalEntity`, `ArtifactRef`,
  `DocumentRef`.
- `shared_domain()` + `DOMAIN_SHARED` / `DOMAIN_UNSORTED`.
- `mnemos_core::edges` — all 18 labels.

**Consequence handled in this WP:** the new fields broke four exhaustive struct literals
(`mnemos-reranker:370`, `mnemos-retrieval:335`, `:1223`, `:1583`). The two production sites
**propagate** from the candidate (`c.seq_head`, `c.domain.clone()`, …) rather than
defaulting to `None` — defaulting would have compiled and silently dropped order/domain
data. The two `#[cfg(test)]` helpers use literal `None`s.

**Tests:** 2 added, both kept deliberately.
- `legacy_engram_json_deserializes_with_new_fields_none` — this WP's acceptance criterion:
  a pre-WP-01 store still parses. Fails the moment a future field lands without
  `#[serde(default)]`.
- `edge_labels_are_unique` — a duplicate label silently merges two edge types.

Three further tests from the plan were written and then **removed**: serde round-trip,
`Artifact` required-field rejection, and `Document` default-domain. They asserted
`serde_derive` behaviour, not this code.

**Deviations from this doc:**
- `edges` was added as an inline `pub mod` in `lib.rs` after the existing module
  declarations (the doc implied a separate section; inline is simpler and matches the file).
- Doc comment backticks on `AttachedTo` and test locals renamed — both to satisfy pedantic
  clippy, no behavioural effect.

**Opened:** none.
