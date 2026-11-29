#![recursion_limit = "256"]
//! `mnemos-retrieval`: single-pass Cognitive Resonance Retrieval (CRR).
//!
//! Pipeline: embed query -> vector search (`search_engrams_full`) ->
//! [`compute_resonance`] -> sort desc -> truncate -> bump
//! `activation_count` (best-effort) -> stash seed attributions for
//! [`RetrievalPipeline::reward`].
//!
//! # CRR formula
//!
//! ```text
//! resonance = semantic_sim
//!     * recency_weight
//!     * (1 + |emotional_charge|)
//!     * identity_alignment (Engram -> Recalls -> Concepts -> Defines ->
//!       Identity traits; 1.0 when unlinked)
//!     * (contradiction_flag ? 0.5 : 1.0)
//! ```
//!
//! `recency_weight = exp(-decay_rate * days_elapsed).max(0.01)` with
//! `days_elapsed = (now - timestamp) / 86400`, using the candidate's own
//! per-engram `decay_rate` (doc 06), reimplemented locally via
//! [`mnemos_core::parse_timestamp_rfc3339`]. [`compute_resonance`] never
//! touches stimulation internals.
//!
//! # `HelixDB` grounding (verified against helix-db 3.0.0 / helix-ast 0.1.0)
//!
//! * `#[query]` is imported via `helix_db::dsl::prelude::*` (re-exported
//!   from `helix_ast::prelude` plus `helix_dsl_macros::query`).
//! * Grep of `helix-ast-0.1.0/src/traversal.rs` shows `vector_search_with`
//!   exists only as a mid-stream ranker on `Traversal<OnNodes>` /
//!   `Traversal<OnEdges>`; it is NOT a source op on `Traversal<Empty>`, so
//!   the reference doc's `g().vector_search_with("Engram", ...)` does not
//!   compile. Substitution: the source-stage equivalent
//!   `vector_search_nodes_with(label, property, query_vector:
//!   impl Into<PropertyInput>, k: impl Into<StreamBound>, tenant_value:
//!   Option<PropertyInput>) -> Traversal<OnNodes>`, which likewise returns
//!   `Engram` nodes directly (embedding lives on the node, no `HasVector`
//!   traversal). `Vec<f32>: Into<PropertyInput>` (via `PropertyValue::F32Array`)
//!   and `i64: Into<StreamBound>` are both implemented.
//! * `Client::query` signature (helix-db `src/lib.rs`):
//!   `pub fn query<R: for<'de> Deserialize<'de>>(&self, request: QueryRequest)
//!   -> QueryExecutionRequest<'_, 'static, R>` with
//!   `async fn send(self) -> Result<R, HelixError>`; responses are decoded
//!   as `serde_json::Value` and `candidates` extracted per the reference doc.
//! * No `HelixDbSource`, `Client::open*`, or embedded APIs are used: all DB
//!   access goes through [`mnemos_storage::Storage::client`].
//! * `#[query]` params support `Vec<f32>` / `i64` but NOT `u64`, so node ids
//!   cross the query boundary as `i64` (`i64::try_from` at the call site).
//!
//! # Stimulation contract (sibling crate may still be in flight)
//!
//! Only this surface of `mnemos_stimulation::StimulationEngine` is used:
//! `new(config, weights)`, `initial_activation(sem, rec, emo) -> f64`,
//! `transfer(idx, act) -> f64`, `neighbors(&self, storage, node_id, label)`.
//! Assumed shapes: `new(StimulationConfig, EdgeWeights)`, and
//! `initial_activation` callable as a method on the stored engine. `recall`
//! is single-pass CRR, so `transfer`/`neighbors` (multi-hop spreading) are
//! intentionally unused here and reserved for a future wave loop.

use helix_db::dsl::prelude::*;
use mnemos_core::{EngramCandidate, EngramId, MnemosError, ResonanceResult, Result};
use mnemos_edge_weights::{
    EdgeWeights, IDX_CONTRADICTS, IDX_RECALLS, IDX_REINFORCES, IDX_TEMPORAL_SEQ,
};
use mnemos_embedding_trait::EmbeddingProvider;
use mnemos_stimulation::StimulationEngine;
use mnemos_storage::Storage;
use std::collections::{BTreeMap, HashMap};

/// Which domains a recall is allowed to surface.
///
/// Enforcement is on the candidate set BEFORE scoring/truncation: filtering
/// after top-k silently returns fewer than `limit` rows when a foreign domain
/// dominates the vector search's nearest neighbours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallScope {
    /// Empty = no explicit request. Only `shared`/legacy rows are eligible.
    pub domains: Vec<String>,
    /// Explicit bridge: every domain is eligible.
    pub cross_domain: bool,
    /// Include reserved `shared` (default true).
    pub include_shared: bool,
}

impl Default for RecallScope {
    fn default() -> Self {
        Self {
            domains: Vec::new(),
            cross_domain: false,
            include_shared: true,
        }
    }
}

/// Domain eligibility test. Missing `domain` means a legacy row, treated as
/// `shared` so pre-domain memories keep behaving exactly as before.
#[must_use]
pub fn in_scope(candidate_domain: Option<&str>, scope: &RecallScope) -> bool {
    let d = candidate_domain.unwrap_or(mnemos_core::DOMAIN_SHARED);
    if scope.cross_domain {
        return true;
    }
    if scope.domains.iter().any(|s| s == d) {
        return true;
    }
    if scope.include_shared && d == mnemos_core::DOMAIN_SHARED {
        return true;
    }
    false
}

/// The single domain that defines the reward frame for a recall, when the
/// request names exactly one domain without a cross-domain bridge.
fn recall_domain_for(scope: &RecallScope) -> Option<&str> {
    if scope.cross_domain || scope.domains.len() != 1 {
        return None;
    }
    scope.domains.first().map(String::as_str)
}


/// Vector search over `Engram.embedding`, projecting every field
/// [`compute_resonance`] needs plus `$id` / `$distance`.
///
/// See the crate docs for why this uses `vector_search_nodes_with` instead
/// of the doc's `g().vector_search_with(...)` spelling.
#[query]
fn search_engrams_full(query_embedding: Vec<f32>, limit: i64) {
    read_batch()
        .var_as(
            "candidates",
            g()
                .vector_search_nodes_with("Engram", "embedding", query_embedding, limit, None)
                .value_map(Some(vec![
                    "$id",
                    "$distance",
                    "episode_raw",
                    "emotional_charge",
                    "importance_score",
                    "decay_rate",
                    "activation_count",
                    "timestamp",
                    "engram_type",
                    "compression_level",
                    "contradiction_flag",
                    "reward_score",
                    "reward_context",
                    "reward_updated_at",
                    "seq_head",
                    "seq_pos",
                    "seq_ord",
                    "document_id",
                    "chunk_ord",
                    "domain",
                ])),
        )
        .returning(["candidates"])
}

/// Read back one engram's `activation_count` (recall activation bump).
#[query]
fn get_engram_activation(engram_id: i64) {
    // `engram_id` binds via `NodeRef::param("engram_id")` below; the macro's
    // `Expr` binding is only referenced here to silence `unused_variables`.
    let _ = &engram_id;
    read_batch()
        .var_as(
            "engram",
            g().n(NodeRef::param("engram_id"))
                .value_map(Some(vec!["$id", "activation_count"])),
        )
        .returning(["engram"])
}

/// Read one full engram row (wave-merge phase of `recall_stimulated`).
///
/// Projects every field [`compute_resonance_with_alignment`] needs so
/// wave-discovered engrams score with real data, never synthetic placeholders.
#[query]
fn get_engram_full(engram_id: i64) {
    // See `get_engram_activation` for why this binding is referenced.
    let _ = &engram_id;
    read_batch()
        .var_as(
            "engram",
            g().n(NodeRef::param("engram_id")).value_map(Some(vec![
                "$id",
                "episode_raw",
                "emotional_charge",
                "importance_score",
                "decay_rate",
                "activation_count",
                "timestamp",
                "engram_type",
                "compression_level",
                "contradiction_flag",
                "reward_score",
                "reward_context",
                "reward_updated_at",
                "seq_head",
                "seq_pos",
                "seq_ord",
                "document_id",
                "chunk_ord",
                "domain",
            ])),
        )
        .returning(["engram"])
}

/// Write back one engram's `activation_count` (recall activation bump).
#[query]
fn set_engram_activation(engram_id: i64, activation_count: i64) {
    // See `get_engram_activation` for why this binding is referenced.
    let _ = &engram_id;
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("engram_id"))
                .set_property("activation_count", activation_count),
        )
        .returning(["updated"])
}

/// Read back one engram's learned reward state.
#[query]
fn get_engram_reward(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "engram",
            g().n(NodeRef::param("engram_id")).value_map(Some(vec![
                "$id",
                "reward_score",
                "reward_context",
                "reward_updated_at",
            ])),
        )
        .returning(["engram"])
}

/// Write back one engram's learned reward state (score + context + time).
#[query]
fn set_engram_reward(
    engram_id: i64,
    reward_score: f64,
    reward_context: Vec<f32>,
    reward_updated_at: String,
) {
    let _ = (&engram_id, &reward_score);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("engram_id"))
                .set_property("reward_score", reward_score)
                .set_property("reward_context", reward_context)
                .set_property("reward_updated_at", reward_updated_at),
        )
        .returning(["updated"])
}

/// Cognitive chain for one engram: `Engram -Recalls-> Concept -Defines->
/// Identity`, projecting each linked trait's `value` + `stability`.
///
/// Single chained traversal (no intermediate round-trips). Chainability is
/// grep-verified in `helix-ast`'s `traversal.rs`: `Traversal<OnNodes>::out`
/// returns `Traversal<OnNodes>`, so `.out(..).out(..)` chains, and
/// `value_map` is the terminal. Edge labels are static strings baked into
/// the AST (`out` takes `Option<impl Into<String>>`), so `Some("Recalls")` /
/// `Some("Defines")` are used directly; only the node id crosses the query
/// boundary as `i64` (see crate docs).
#[query]
fn engram_identity_traits(engram_id: i64) {
    // `engram_id` binds via `NodeRef::param("engram_id")` below; the macro's
    // `Expr` binding is only referenced here to silence `unused_variables`.
    let _ = &engram_id;
    read_batch()
        .var_as(
            "traits",
            g().n(NodeRef::param("engram_id"))
                .out(Some("Recalls"))
                .out(Some("Defines"))
                .value_map(Some(vec!["value", "stability"])),
        )
        .returning(["traits"])
}

/// Fetch direct `TemporalSequence` successors of an engram.
#[query]
fn get_temporal_next(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "next",
            g().n(NodeRef::param("engram_id"))
                .out(Some("TemporalSequence"))
                .id(),
        )
        .returning(["next"])
}

/// Fetch direct `TemporalSequence` predecessors of an engram.
#[query]
fn get_temporal_prev(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "prev",
            g().n(NodeRef::param("engram_id"))
                .in_(Some("TemporalSequence"))
                .id(),
        )
        .returning(["prev"])
}

/// Successors with their on-node order fields.
///
/// `out_e(...).out_n()` lands back on nodes, so the projection reads the
/// node's own `seq_pos` / `seq_ord` (the authority for readers) while the wave
/// keeps using the edge property. `out_e` yields `OnEdges`, `out_n` returns
/// `OnNodes` (helix-ast `traversal.rs`:1942/2362).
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

/// Predecessors with their on-node order fields (see `get_temporal_next_pos`).
///
/// `in_e` yields the incoming edges; `in_n` resolves each edge to its SOURCE
/// node (the predecessor). `out_n` would resolve to the target — this node
/// itself — so it is deliberately not used here (helix-ast `traversal.rs`:2362
/// `out_n` = target, `:2367` `in_n` = source; the vendor's own
/// "incoming_source" fixture uses `in_e(...).in_n()`).
#[query]
fn get_temporal_prev_pos(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "prev",
            g().n(NodeRef::param("engram_id"))
                .in_e(Some("TemporalSequence"))
                .in_n()
                .value_map(Some(vec!["$id", "seq_pos", "seq_ord"])),
        )
        .returning(["prev"])
}

/// One engram's stored order/membership fields (absent on legacy rows).
#[query]
fn get_order_state(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "engram",
            g().n(NodeRef::param("engram_id")).value_map(Some(vec![
                "$id",
                "seq_head",
                "seq_pos",
                "seq_ord",
                "document_id",
                "chunk_ord",
                "domain",
            ])),
        )
        .returning(["engram"])
}

/// Whether a learned reward may shape this candidate. A reward learned in a
/// different domain is neutral; legacy rows (no stored domain) and requests
/// with no single recall domain keep today's behaviour.
#[must_use]
fn domain_reward_allowed(candidate_domain: Option<&str>, recall_domain: Option<&str>) -> bool {
    match (candidate_domain, recall_domain) {
        (Some(cd), Some(rd)) => {
            cd == rd
                || cd == mnemos_core::DOMAIN_SHARED
                || rd == mnemos_core::DOMAIN_SHARED
        }
        _ => true,
    }
}

/// Context gate in `[0, 1]` for a learned reward: cosine between the current
/// query and the context the reward was recorded in.
///
/// `1.0` when the memory has no stored context (ungated / legacy) or the query
/// embedding is unavailable, so a negative on one topic only suppresses the
/// memory for *similar* queries and not for every future query.
fn reward_context_gate(query_embedding: &[f32], reward_context: &[f32]) -> f64 {
    if reward_context.is_empty() || query_embedding.is_empty() {
        return 1.0;
    }
    let cos = mnemos_core::cosine_similarity(query_embedding, reward_context);
    cos.clamp(0.0, 1.0)
}

/// Time decay for a learned reward: `exp(-0.01 * days_since_update)`.
///
/// Stale feedback fades so the memory is not permanently buried.
fn reward_decay(reward_updated_at: &str, now_unix_secs: f64) -> f64 {
    if reward_updated_at.is_empty() {
        return 1.0;
    }
    let ts = mnemos_core::parse_timestamp_rfc3339(reward_updated_at);
    let days = (now_unix_secs - ts) / 86400.0;
    (-0.01 * days).exp().clamp(0.0, 1.0)
}

/// Six-factor CRR scoring over vector-search candidates.
///
/// * `semantic_sims[i]` should be `1.0 - candidates[i].distance`; a missing
///   entry defaults to `0.5` (neutral).
/// * `alignments[i]` is the graph-derived identity alignment for
///   `candidates[i]` (see [`identity_alignment_for`]); a missing entry
///   defaults to `1.0` (neutral).
/// * `query_embedding` gates the learned per-engram reward by context
///   similarity (see [`reward_context_gate`]); pass `&[]` to disable gating.
/// * `recall_domain` is the requested reward frame: a candidate learned in a
///   different domain gets a neutral reward gate (`0.0`), so a negative
///   reward in `medicine` cannot bury a memory in `cooking`. `None` keeps the
///   legacy (ungated-by-domain) behaviour.
/// * `contradiction_flag` halves the score (`* 0.5`), otherwise `* 1.0`.
#[must_use]
pub fn compute_resonance_with_alignment(
    candidates: &[EngramCandidate],
    semantic_sims: &[f64],
    now_unix_secs: f64,
    alignments: &[f64],
    query_embedding: &[f32],
    recall_domain: Option<&str>,
) -> Vec<ResonanceResult> {
    let mut results: Vec<ResonanceResult> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| {
            // Factor 1: semantic similarity (from vector search).
            let semantic = semantic_sims.get(i).copied().unwrap_or(0.5);

            // Factor 2: recency — per-engram Ebbinghaus weight
            // (doc 06: exp(-decay_rate * days), floored; same decay_rate
            // the consolidation loop thresholds on).
            let engram_ts = mnemos_core::parse_timestamp_rfc3339(&c.timestamp);
            let days_elapsed = (now_unix_secs - engram_ts) / 86400.0;
            let recency = (-c.decay_rate * days_elapsed).exp().max(0.01);

            // Factor 3: emotional charge amplification.
            let emotional_boost = 1.0 + c.emotional_charge.abs();

            // Factor 4: identity alignment (graph-derived; neutral when absent).
            let identity_alignment = alignments.get(i).copied().unwrap_or(1.0);

            // Factor 5: contradiction penalty.
            let contradiction_factor = if c.contradiction_flag { 0.5 } else { 1.0 };

            // Factor 6: learned per-engram reward, gated by context similarity
            // and decayed over time. Neutral at 0.0; bounded so one memory can
            // neither dominate nor be erased.
            let same_domain = domain_reward_allowed(c.domain.as_deref(), recall_domain);
            let gate = if same_domain {
                reward_context_gate(query_embedding, &c.reward_context)
            } else {
                0.0
            };
            let decay = reward_decay(&c.reward_updated_at, now_unix_secs);
            let gated_reward = c.reward_score * gate * decay;
            let reward_factor = (1.0 + gated_reward).clamp(0.25, 4.0);

            let resonance = semantic
                * recency
                * emotional_boost
                * identity_alignment
                * contradiction_factor
                * reward_factor;

            ResonanceResult {
                engram_id: c.id,
                resonance_score: resonance,
                episode_raw: c.episode_raw.clone(),
                emotional_charge: c.emotional_charge,
                importance_score: c.importance_score,
                identity_alignment,
                semantic_sim: semantic,
                recency_weight: recency,
                reward_score: c.reward_score,
                reward_factor,
                seq_head: c.seq_head,
                seq_pos: c.seq_pos,
                document_id: c.document_id,
                chunk_ord: c.chunk_ord,
                domain: c.domain.clone(),
                artifacts: Vec::new(),
                documents: Vec::new(),
            }
        })
        .collect::<Vec<_>>();
    // Doc Step 4: highest resonance first (NaN-safe; recall() re-sorts anyway).
    results.sort_by(|a, b| {
        b.resonance_score
            .partial_cmp(&a.resonance_score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    results
}

/// Five-factor CRR scoring with neutral identity alignment.
///
/// Backward-compatible wrapper over [`compute_resonance_with_alignment`]
/// (all-`1.0` alignments); prefer the `_with_alignment` form once the
/// identity graph is reachable.
#[must_use]
pub fn compute_resonance(
    candidates: &[EngramCandidate],
    semantic_sims: &[f64],
    now_unix_secs: f64,
) -> Vec<ResonanceResult> {
    let neutral = vec![1.0; candidates.len()];
    compute_resonance_with_alignment(candidates, semantic_sims, now_unix_secs, &neutral, &[], None)
}

/// Graph-derived identity alignment for one engram (doc 06, Factor 4 +
/// Step 3: `GetCognitiveChain`, engram -> concepts via `Recalls` ->
/// identities via `Defines`; alignment weighted by trait `value` and
/// `stability`). No embeddings needed.
///
/// Best-effort: any failure (query build, transport, decode) records a
/// `recall.identity_alignment` telemetry event and returns `1.0` (neutral).
/// An engram with no linked traits also scores `1.0`.
pub async fn identity_alignment_for(storage: &Storage, engram_id: u64) -> f64 {
    let node_param = i64::try_from(engram_id).unwrap_or(i64::MAX);
    let request = match engram_identity_traits(node_param) {
        Ok(request) => request,
        Err(e) => {
            mnemos_telemetry::global().record(
                "mnemos-retrieval",
                "recall.identity_alignment",
                false,
                &format!("build engram_identity_traits: {e}"),
            );
            return 1.0;
        }
    };
    let response: serde_json::Value = match storage
        .client()
        .query(request)
        .send()
        .await
    {
        Ok(response) => response,
        Err(e) => {
            mnemos_telemetry::global().record(
                "mnemos-retrieval",
                "recall.identity_alignment",
                false,
                &format!("engram_identity_traits: {e}"),
            );
            return 1.0;
        }
    };
    alignment_from_traits_response(&response)
}

/// Pure fold over an `engram_identity_traits` response envelope:
/// `sum(value * stability) / count`, `1.0` when no usable traits, clamped
/// to `[0, 1]`. Traits missing a numeric `value`/`stability` are skipped.
fn alignment_from_traits_response(response: &serde_json::Value) -> f64 {
    let traits = match response
        .get("traits")
        .and_then(serde_json::Value::as_array)
    {
        Some(traits) => traits,
        None => return 1.0,
    };
    let mut sum = 0.0;
    let mut count = 0_u32;
    for t in traits {
        let (Some(value), Some(stability)) = (
            t.get("value").and_then(number_as_f64),
            t.get("stability").and_then(number_as_f64),
        ) else {
            continue;
        };
        sum += value * stability;
        count += 1;
    }
    if count == 0 {
        return 1.0;
    }
    (sum / f64::from(count)).clamp(0.0, 1.0)
}

/// A JSON number (`f64` or integer) as `f64`; `None` otherwise.
fn number_as_f64(v: &serde_json::Value) -> Option<f64> {
    v.as_f64()
}

/// Sequential chain info for an engram (when part of a `TemporalSequence`).
#[derive(Debug, Clone, serde::Serialize)]
pub struct SequenceInfo {
    /// Whether this engram participates in a sequential chain.
    pub sequential: bool,
    /// Position from sequence head (head = 0, next = 1 …).
    pub position: u64,
    /// Head engram id of the chain.
    pub head_id: Option<EngramId>,
    /// Direct predecessor, if any.
    pub prev_id: Option<EngramId>,
    /// Direct successors (fan-out at same logical position allowed).
    pub next_ids: Vec<EngramId>,
}

fn parse_temporal_ids(response: &serde_json::Value, key: &str) -> Vec<EngramId> {
    let Some(val) = response.get(key) else {
        return Vec::new();
    };
    match val {
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|v| {
                if let Some(n) = v.as_u64() {
                    return Some(n);
                }
                if let Some(n) = v.as_i64().and_then(|i| u64::try_from(i).ok()) {
                    return Some(n);
                }
                if let Some(o) = v.as_object() {
                    if let Some(id) = o.get("$id").or_else(|| o.get("id")) {
                        if let Some(n) = id.as_u64() {
                            return Some(n);
                        }
                        if let Some(n) = id.as_i64().and_then(|i| u64::try_from(i).ok()) {
                            return Some(n);
                        }
                        if let Some(s) = id.as_str().and_then(|s| s.parse::<u64>().ok()) {
                            return Some(s);
                        }
                    }
                }
                if let Some(s) = v.as_str().and_then(|s| s.parse::<u64>().ok()) {
                    return Some(s);
                }
                None
            })
            .collect(),
        serde_json::Value::Object(map) => map
            .get("$id")
            .or_else(|| map.get("id"))
            .and_then(|id| {
                if let Some(n) = id.as_u64() {
                    Some(vec![n])
                } else if let Some(n) = id.as_i64().and_then(|i| u64::try_from(i).ok()) {
                    Some(vec![n])
                } else {
                    None
                }
            })
            .unwrap_or_default(),
        v if v.is_u64() || v.is_i64() => v
            .as_u64()
            .or_else(|| v.as_i64().and_then(|i| u64::try_from(i).ok()))
            .map(|n| vec![n])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// One position level of a sequence walk. Fan-out siblings share a level.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SequenceLevel {
    pub pos: i64,
    pub ids: Vec<EngramId>,
}

/// Leveled view of a sequential walk, preserving fan-out siblings.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SequenceWalk {
    pub start_id: EngramId,
    pub direction: String,
    /// `None` for legacy rows with no stored document membership.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_id: Option<u64>,
    pub levels: Vec<SequenceLevel>,
}

/// Stored order fields of one engram. Every field is absent on legacy rows
/// written before order was kept on the node.
#[derive(Debug, Clone, Default)]
struct OrderState {
    head: Option<EngramId>,
    pos: Option<i64>,
    document_id: Option<u64>,
    chunk_ord: Option<i64>,
    domain: Option<String>,
}

/// Ingestion uses `-1` (never `0`) for absent order/membership integers.
const ORDER_ABSENT: i64 = -1;

/// Optional JSON id, mapping the -1 sentinel to `None`. Real id `0` is kept.
fn json_optional_id(value: Option<&serde_json::Value>) -> Option<EngramId> {
    let value = value?;
    if value.as_i64() == Some(ORDER_ABSENT) {
        return None;
    }
    if let Some(n) = value.as_u64() {
        return Some(n);
    }
    if let Some(n) = value.as_i64().and_then(|i| u64::try_from(i).ok()) {
        return Some(n);
    }
    value.as_str().and_then(|s| s.parse::<u64>().ok())
}

/// Optional JSON integer property, mapping the -1 sentinel to `None`.
/// Real zeroes (`seq_pos = 0`, `chunk_ord = 0`) are preserved.
fn json_optional_i64(value: Option<&serde_json::Value>) -> Option<i64> {
    let value = value?;
    if value.as_i64() == Some(ORDER_ABSENT) {
        return None;
    }
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|n| i64::try_from(n).ok()))
        .or_else(|| value.as_str().and_then(|s| s.parse::<i64>().ok()))
}

/// Optional string property; ingestion's empty-string domain sentinel means
/// "absent".
fn json_optional_string(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Replace the on-write sentinels with JSON `null` before deserializing an
/// `EngramCandidate`: serde cannot coerce `-1` into `Option<u64>`, and leaving
/// an empty domain in place would surface `Some("")` to callers.
fn normalize_order_row(row: &mut serde_json::Value) {
    let Some(map) = row.as_object_mut() else {
        return;
    };
    for key in [
        "seq_head",
        "seq_pos",
        "seq_ord",
        "document_id",
        "chunk_ord",
    ] {
        if let Some(value) = map.get_mut(key) {
            if value.as_i64() == Some(ORDER_ABSENT) {
                *value = serde_json::Value::Null;
            }
        }
    }
    if let Some(value) = map.get_mut("domain") {
        if value.as_str() == Some("") {
            *value = serde_json::Value::Null;
        }
    }
}

/// Parse one `get_order_state` row into stored order fields.
fn parse_order_state(row: &serde_json::Value) -> Option<OrderState> {
    json_optional_id(row.get("$id").or_else(|| row.get("id")))?;
    Some(OrderState {
        head: json_optional_id(row.get("seq_head")),
        pos: json_optional_i64(row.get("seq_pos")),
        document_id: json_optional_id(row.get("document_id")),
        chunk_ord: json_optional_i64(row.get("chunk_ord")),
        domain: json_optional_string(row.get("domain")),
    })
}

/// Parse a `get_temporal_{next,prev}_pos` binding into `(id, pos)` pairs
/// sorted by `(pos, seq_ord)` so sibling order is stable.
fn parse_temporal_neighbors(response: &serde_json::Value, key: &str) -> Vec<(EngramId, i64)> {
    let Some(val) = response.get(key) else {
        return Vec::new();
    };
    let rows: Vec<&serde_json::Value> = match val {
        serde_json::Value::Array(items) => items.iter().collect(),
        object if object.is_object() => vec![object],
        scalar if scalar.is_u64() || scalar.is_i64() || scalar.is_string() => vec![scalar],
        _ => Vec::new(),
    };
    let mut triples: Vec<(EngramId, i64, i64)> = Vec::new();
    for row in rows {
        let (id, pos, ord) = if let Some(object) = row.as_object() {
            (
                json_optional_id(object.get("$id").or_else(|| object.get("id"))),
                json_optional_i64(object.get("seq_pos")).unwrap_or(0),
                json_optional_i64(object.get("seq_ord")).unwrap_or(0),
            )
        } else {
            (json_optional_id(Some(row)), 0, 0)
        };
        let Some(id) = id else {
            continue;
        };
        if triples.iter().any(|(existing, _, _)| *existing == id) {
            continue;
        }
        triples.push((id, pos, ord));
    }
    triples.sort_by_key(|(id, pos, ord)| (*pos, *ord, *id));
    triples
        .into_iter()
        .map(|(id, pos, _)| (id, pos))
        .collect()
}

/// Minimum semantic similarity for a recall hit to count as relevant.
///
/// Below this the memory is treated as "not known" and the caller answers
/// `I don't know` instead of returning an off-topic match. Override with
/// `MNEMOS_RECALL_MIN_SIM` (default `0.70`; `0.0` disables the floor).
#[must_use]
pub fn recall_min_similarity() -> f64 {
    std::env::var("MNEMOS_RECALL_MIN_SIM")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| (0.0..=1.0).contains(v))
        .unwrap_or(0.70)
}

/// Minimum resonance score for a recall hit (secondary floor).
///
/// Override with `MNEMOS_RECALL_MIN_SCORE` (default `0.0` = disabled).
#[must_use]
pub fn recall_min_score() -> f64 {
    std::env::var("MNEMOS_RECALL_MIN_SCORE")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| *v >= 0.0)
        .unwrap_or(0.0)
}

/// Keep only hits that clear the relevance floors.
///
/// The similarity floor is applied to *effective* relevance
/// (`semantic_sim * reward_factor`), so a memory strongly marked irrelevant in
/// a similar context can actually be withheld instead of merely down-ranked.
fn apply_relevance_floor(results: &mut Vec<ResonanceResult>) {
    let min_sim = recall_min_similarity();
    let min_score = recall_min_score();
    results.retain(|r| {
        let effective = r.semantic_sim * r.reward_factor;
        effective >= min_sim && r.resonance_score >= min_score
    });
}

/// One recall's ledger entry: edge attributions plus the engrams it surfaced.
///
/// `engram_ids` is what makes reward learning per-memory: on reward each
/// surfaced engram's `reward_score` moves toward the reward sign, and CRR
/// uses `reward_score` as a factor, so rewarded memories rank higher next time.
#[derive(Debug, Clone)]
struct RecallLedger {
    attributions: Vec<f64>,
    engram_ids: Vec<EngramId>,
    /// Query embedding of that recall (reward context for gating).
    query_embedding: Vec<f32>,
    /// Feature vectors of the surfaced engrams (online reranker fine-tuning).
    features: Vec<Vec<f64>>,
}

/// Path of the JSONL feedback log (reranker training data).
///
/// Override with `MNEMOS_FEEDBACK_LOG`; empty disables logging.
#[must_use]
pub fn feedback_log_path() -> String {
    std::env::var("MNEMOS_FEEDBACK_LOG")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "./data/helix/feedback.jsonl".to_string())
}

/// Single-pass CRR recall pipeline with reward-driven edge-weight learning.
pub struct RetrievalPipeline {
    storage: Storage,
    stimulation: StimulationEngine,
    edge_weights: EdgeWeights,
    embedder: Box<dyn EmbeddingProvider>,
    /// Seed contributions from the latest [`Self::recall`], folded uniformly
    /// into the `IDX_RECALLS` slot (seeds arrive via vector search over
    /// `Engram.embedding`, i.e. the Recalls pathway). Used as the fallback
    /// attribution source by [`Self::reward`].
    last_attributions: Vec<f64>,
    /// Engrams surfaced by the latest recall (fallback per-engram reward target).
    last_engram_ids: Vec<EngramId>,
    /// Query embedding of the latest recall (reward context for gating).
    last_query_embedding: Vec<f32>,
    /// Optional learned reranker (Option B). `None` = base CRR only.
    reranker: Option<mnemos_reranker::RerankerModel>,
    /// mtime of the loaded model file (hot-reload detection, no restart).
    reranker_mtime: Option<std::time::SystemTime>,
    /// Feature vectors of the latest recall's shown candidates (online tuning).
    last_features: Vec<Vec<f64>>,
    /// Recall ledger for parallel-safe reward (always on).
    /// `recall_id → RecallLedger` isolated per recall; `next_recall_id` is
    /// monotonic. Replaces the old single `last_attributions` fallback.
    ledger: std::collections::HashMap<u64, RecallLedger>,
    next_recall_id: u64,
}

impl RetrievalPipeline {
    /// Assemble the pipeline. The stimulation engine is stored opaquely;
    /// only its documented 4-method surface is ever called.
    #[must_use]
    pub fn new(
        storage: Storage,
        stimulation: StimulationEngine,
        edge_weights: EdgeWeights,
        embedder: Box<dyn EmbeddingProvider>,
    ) -> Self {
        let mut loaded = edge_weights;
        // Opt-in persistence: load weights file if present (atomic writes on reward).
        if Self::ledger_enabled() {
            if let Some(path) = Self::weights_file_path() {
                if let Ok(data) = std::fs::read_to_string(&path) {
                    if let Ok(w) = serde_json::from_str::<EdgeWeights>(&data) {
                        loaded = w;
                    }
                }
            }
        }
        // CRITICAL: the stimulation engine owns its own `EdgeWeights`, and the
        // wave loop reads weights through `stimulation.transfer`. Push the
        // persisted/loaded weights into the engine so learning is not dead code.
        let mut stimulation = stimulation;
        *stimulation.weights_mut() = loaded.clone();
        let (reranker, reranker_mtime) = match Self::load_reranker() {
            Some((model, mtime)) => (Some(model), Some(mtime)),
            None => (None, None),
        };
        Self {
            storage,
            stimulation,
            edge_weights: loaded,
            embedder,
            last_attributions: Vec::new(),
            last_engram_ids: Vec::new(),
            last_query_embedding: Vec::new(),
            reranker,
            reranker_mtime,
            last_features: Vec::new(),
            ledger: std::collections::HashMap::new(),
            next_recall_id: 1,
        }
    }

    /// Whether the recall ledger is enabled — always on (parallel-safe by default).
    fn ledger_enabled() -> bool {
        true
    }

    fn weights_file_path() -> Option<String> {
        let p = std::env::var("MNEMOS_WEIGHTS_FILE")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "./data/helix/mnemos-weights.json".to_string());
        Some(p)
    }

    /// Path of the locally-trained reranker model (`MNEMOS_RERANKER_MODEL`).
    fn reranker_model_path() -> String {
        std::env::var("MNEMOS_RERANKER_MODEL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "./data/helix/reranker.json".to_string())
    }

    /// Path of the shipped seed model (`MNEMOS_RERANKER_SEED`), used until a
    /// local model exists. Also probed next to the binary.
    fn reranker_seed_paths() -> Vec<String> {
        let mut paths = Vec::new();
        if let Ok(p) = std::env::var("MNEMOS_RERANKER_SEED") {
            if !p.trim().is_empty() {
                paths.push(p);
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                paths.push(dir.join("models/reranker-seed.json").to_string_lossy().to_string());
            }
        }
        paths.push("./models/reranker-seed.json".to_string());
        paths
    }

    /// Load the local model, else the shipped seed. Returns the model plus the
    /// source file's mtime (for hot-reload detection).
    fn load_reranker() -> Option<(mnemos_reranker::RerankerModel, std::time::SystemTime)> {
        let local = Self::reranker_model_path();
        if let Some(model) = mnemos_reranker::RerankerModel::load(&local) {
            let mtime = std::fs::metadata(&local)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            return Some((model, mtime));
        }
        for seed in Self::reranker_seed_paths() {
            if let Some(model) = mnemos_reranker::RerankerModel::load(&seed) {
                let mtime = std::fs::metadata(&seed)
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                return Some((model, mtime));
            }
        }
        None
    }

    /// Hot-reload the reranker when its file changes on disk (e.g. after a
    /// `train-reranker` run) — no daemon restart needed.
    fn maybe_reload_reranker(&mut self) {
        let current = std::fs::metadata(Self::reranker_model_path())
            .and_then(|m| m.modified())
            .ok();
        // Only reload when the local file exists and its mtime changed.
        if let Some(mtime) = current {
            if Some(mtime) != self.reranker_mtime {
                if let Some(model) = mnemos_reranker::RerankerModel::load(&Self::reranker_model_path()) {
                    self.reranker = Some(model);
                    self.reranker_mtime = Some(mtime);
                    mnemos_telemetry::global().record(
                        "mnemos-retrieval",
                        "reranker.reload",
                        true,
                        "model reloaded from disk",
                    );
                }
            }
        }
    }

    /// Online fine-tuning: nudge the reranker toward the reward for the
    /// features of the engrams this recall surfaced, then persist so the
    /// improvement survives restart. Gated by `MNEMOS_RERANKER_ONLINE`
    /// (default on); learning happens even in shadow (`alpha == 0`).
    fn online_reranker_update(&mut self, features: &[Vec<f64>], reward: f64) {
        if !Self::reranker_online_enabled() || features.is_empty() || reward == 0.0 {
            return;
        }
        let mut model = self.reranker.take().unwrap_or_else(mnemos_reranker::RerankerModel::seed);
        let lr = Self::reranker_online_lr();
        for f in features {
            model.online_update(f, reward, lr);
        }
        // One reward event per reward call (drives the auto-alpha ramp).
        model.record_reward();
        // Persist to the LOCAL path so the seed stays pristine.
        let _ = model.save(&Self::reranker_model_path());
        self.reranker = Some(model);
        self.reranker_mtime = std::fs::metadata(Self::reranker_model_path())
            .and_then(|m| m.modified())
            .ok();
    }

    /// Whether online reranker fine-tuning is enabled (`MNEMOS_RERANKER_ONLINE`,
    /// default `true`).
    fn reranker_online_enabled() -> bool {
        match std::env::var("MNEMOS_RERANKER_ONLINE").ok().as_deref().map(str::trim) {
            None | Some("") => true,
            Some(v) => !matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"),
        }
    }

    /// Online learning rate (`MNEMOS_RERANKER_LR`, default `0.02`).
    fn reranker_online_lr() -> f64 {
        std::env::var("MNEMOS_RERANKER_LR")
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| *v > 0.0 && *v <= 1.0)
            .unwrap_or(0.02)
    }

    /// Resolve the blend alpha for a model with `reward_events` observations.
    ///
    /// Default mode is `auto`: it ramps `0.0 → max_alpha` as reward events
    /// accumulate (`MNEMOS_RERANKER_MIN_PAIRS`, default 500), so the agent
    /// never has to manage it. A numeric `MNEMOS_RERANKER_ALPHA` pins it.
    fn reranker_alpha_for(reward_events: u64) -> f64 {
        let raw = std::env::var("MNEMOS_RERANKER_ALPHA").ok();
        let min_pairs = std::env::var("MNEMOS_RERANKER_MIN_PAIRS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(500);
        let max_alpha = std::env::var("MNEMOS_RERANKER_MAX_ALPHA")
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| (0.0..=1.0).contains(v))
            .unwrap_or(0.5);
        mnemos_reranker::RerankerModel::resolve_alpha(
            raw.as_deref(),
            reward_events,
            min_pairs,
            max_alpha,
        )
    }

    /// Apply the learned reranker blend to scored results (in place).
    ///
    /// Neutral when no model is loaded or the resolved alpha is `0.0`, so base
    /// CRR is unaffected until enough feedback has accumulated.
    fn apply_reranker(&self, results: &mut [ResonanceResult]) {
        let Some(model) = &self.reranker else {
            return;
        };
        let alpha = Self::reranker_alpha_for(model.reward_events);
        if alpha <= 0.0 {
            return;
        }
        for (position, r) in results.iter_mut().enumerate() {
            let features = mnemos_reranker::features_from_result(r, position);
            let p = model.score(&features);
            r.resonance_score = mnemos_reranker::blend(r.resonance_score, p, alpha);
        }
    }

    fn persist_weights(&self) {
        if !Self::ledger_enabled() {
            return;
        }
        let Some(path) = Self::weights_file_path() else {
            return;
        };
        if let Ok(json) = serde_json::to_string_pretty(&self.edge_weights) {
            if let Some(parent) = std::path::Path::new(&path).parent() {
                let _ = std::fs::create_dir_all(parent);
                let tmp = format!("{path}.tmp");
                if std::fs::write(&tmp, json).is_ok() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
        }
    }

    /// Push the pipeline's authoritative weights into the stimulation engine
    /// so the wave loop (`stimulation.transfer`) uses learned values, not the
    /// stale defaults it was constructed with.
    fn sync_weights(&mut self) {
        *self.stimulation.weights_mut() = self.edge_weights.clone();
    }

    /// Append one JSONL feedback record (best-effort, never fails recall).
    fn log_feedback(value: &serde_json::Value) {
        let path = feedback_log_path();
        if let Some(parent) = std::path::Path::new(&path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let Ok(line) = serde_json::to_string(value) else {
            return;
        };
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(file, "{line}");
        }
    }

    /// Log the candidates shown for one recall (features + position) so the
    /// reranker can be trained offline later. Best-effort.
    fn log_recall_candidates(recall_id: Option<u64>, results: &[ResonanceResult]) {
        let Some(recall_id) = recall_id else {
            return;
        };
        let rows: Vec<serde_json::Value> = results
            .iter()
            .enumerate()
            .map(|(position, r)| {
                serde_json::json!({
                    "engram_id": r.engram_id,
                    "position": position,
                    "semantic_sim": r.semantic_sim,
                    "recency_weight": r.recency_weight,
                    "emotional_charge": r.emotional_charge,
                    "importance_score": r.importance_score,
                    "identity_alignment": r.identity_alignment,
                    "reward_score": r.reward_score,
                    "reward_factor": r.reward_factor,
                    "resonance_score": r.resonance_score,
                })
            })
            .collect();
        Self::log_feedback(&serde_json::json!({
            "kind": "recall",
            "recall_id": recall_id,
            "ts": chrono::Utc::now().to_rfc3339(),
            "results": rows,
        }));
    }

    /// Recall top-`limit` memories for `query`.
    ///
    /// Embeds the query, runs `search_engrams_full`, fetches per-candidate
    /// identity alignment via [`identity_alignment_for`], scores with
    /// [`compute_resonance_with_alignment`] (`semantic = 1 - distance`),
    /// sorts descending,
    /// truncates, bumps `activation_count` on recalled engrams (best-effort:
    /// per-item failures are ignored), and records seed attributions for
    /// [`Self::reward`].
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when embedding, query building, the vector
    /// search, or candidate decoding fails.
    pub async fn recall(&mut self, query: &str, limit: usize) -> Result<Vec<ResonanceResult>> {
        self.recall_scoped(query, limit, &RecallScope::default()).await
    }

    /// Domain-scoped recall. This is the enforcement path: the vector search
    /// cannot take a predicate, so we over-fetch `limit * 4` candidates, drop
    /// out-of-scope rows BEFORE scoring, then truncate to `limit`. The cost is
    /// recorded as `recall.oversample` telemetry.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when embedding, query building, the vector
    /// search, or candidate decoding fails.
    pub async fn recall_scoped(
        &mut self,
        query: &str,
        limit: usize,
        scope: &RecallScope,
    ) -> Result<Vec<ResonanceResult>> {
        // Pick up a retrained model without restarting the daemon.
        self.maybe_reload_reranker();
        // Step 1: embed the query client-side (no server-side Embed()).
        let query_embedding = match self.embedder.embed(query).await {
            Ok(v) => v,
            Err(e) => {
                mnemos_telemetry::global().record(
                    "mnemos-retrieval",
                    "recall",
                    false,
                    &format!("embed: {e}"),
                );
                return Err(e);
            }
        };

        // Remember the query embedding: it is the reward context (gating) and
        // the feedback-log feature for later reranker training.
        self.last_query_embedding.clone_from(&query_embedding);

        // Step 2: vector search returns Engram nodes directly. No predicate
        // can be pushed into the vector index, so oversample and filter below.
        let oversampled = limit.saturating_mul(4);
        let fetch = i64::try_from(oversampled).unwrap_or(i64::MAX).max(0);
        let request = match search_engrams_full(query_embedding.clone(), fetch) {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("build search_engrams_full: {e}");
                mnemos_telemetry::global().record("mnemos-retrieval", "recall", false, &msg);
                return Err(MnemosError::Storage(msg));
            }
        };
        let response: serde_json::Value = match self
            .storage
            .client()
            .query(request)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("search_engrams_full: {e}");
                mnemos_telemetry::global().record("mnemos-retrieval", "recall", false, &msg);
                return Err(MnemosError::Storage(msg));
            }
        };

        // Step 3: deserialize candidates. Sentinels become `None` before
        // serde sees them (-1 cannot be coerced into `Option<u64>`).
        let mut candidate_rows = response
            .get("candidates")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        if let Some(rows) = candidate_rows.as_array_mut() {
            for row in rows {
                normalize_order_row(row);
            }
        }
        let candidates: Vec<EngramCandidate> = match serde_json::from_value(candidate_rows) {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("decode candidates: {e}");
                mnemos_telemetry::global().record("mnemos-retrieval", "recall", false, &msg);
                return Err(MnemosError::Storage(msg));
            }
        };

        // Step 4 (domain isolation): filter BEFORE scoring and BEFORE
        // truncation. A foreign domain in the oversampled top-k must not
        // consume any of the caller's `limit` slots.
        let fetched = candidates.len();
        let candidates: Vec<EngramCandidate> = candidates
            .into_iter()
            .filter(|c| in_scope(c.domain.as_deref(), scope))
            .collect();
        mnemos_telemetry::global().record(
            "mnemos-retrieval",
            "recall.oversample",
            true,
            &format!(
                "requested={limit} fetched={fetched} in_scope={} factor=4",
                candidates.len()
            ),
        );

        // Step 5: semantic similarities (1.0 - cosine distance).
        let semantic_sims: Vec<f64> =
            candidates.iter().map(|c| 1.0 - c.distance).collect();

        // Step 6: per-candidate identity alignment (graph-derived via the
        // cognitive chain; best-effort neutral on failure) + resonance
        // scoring. Candidates are bounded by the seed limit (~30), so
        // sequential awaits are fine.
        let now_unix_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let mut alignments = Vec::with_capacity(candidates.len());
        for c in &candidates {
            alignments.push(identity_alignment_for(&self.storage, c.id).await);
        }
        let mut results = compute_resonance_with_alignment(
            &candidates,
            &semantic_sims,
            now_unix_secs,
            &alignments,
            &query_embedding,
            recall_domain_for(scope),
        );

        // Step 6: optional learned reranker (shadow unless alpha > 0), then
        // drop off-topic hits (relevance floor), sort, take top N.
        self.apply_reranker(&mut results);
        apply_relevance_floor(&mut results);
        results.sort_by(|a, b| {
            b.resonance_score
                .partial_cmp(&a.resonance_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        results.truncate(limit);

        // Step 7: activate recalled engrams (best-effort).
        for r in &results {
            self.bump_activation(r.engram_id).await;
        }

        // Step 8: record seed contributions — uniform per recalled engram
        // (each seed contributed equally to this recall wave), strength from
        // `StimulationEngine::initial_activation`, averaged into IDX_RECALLS.
        let mut total = 0.0;
        let mut count = 0.0;
        for r in &results {
            total += self.stimulation.initial_activation(
                r.semantic_sim,
                r.recency_weight,
                r.emotional_charge,
            );
            count += 1.0;
        }
        let mut attr = vec![0.0; 8];
        if count > 0.0 {
            attr[IDX_RECALLS] = total / count;
        }
        let engram_ids: Vec<EngramId> = results.iter().map(|r| r.engram_id).collect();
        let features: Vec<Vec<f64>> = results
            .iter()
            .enumerate()
            .map(|(i, r)| mnemos_reranker::features_from_result(r, i))
            .collect();
        self.last_attributions.clone_from(&attr);
        self.last_engram_ids.clone_from(&engram_ids);
        self.last_features.clone_from(&features);
        // Opt-in ledger: isolate per-recall attributions + surfaced engrams
        // for parallel-safe, per-memory reward.
        if Self::ledger_enabled() {
            let id = self.next_recall_id;
            self.next_recall_id = self.next_recall_id.wrapping_add(1);
            self.ledger.insert(
                id,
                RecallLedger {
                    attributions: attr,
                    engram_ids,
                    query_embedding: self.last_query_embedding.clone(),
                    features: features.clone(),
                },
            );
            // Keep ledger bounded (evict oldest when > 1024).
            if self.ledger.len() > 1024 {
                if let Some(k) = self.ledger.keys().next().copied() {
                    self.ledger.remove(&k);
                }
            }
            // Telemetry hint for the agent.
            mnemos_telemetry::global().record(
                "mnemos-retrieval",
                "recall.ledger",
                true,
                &format!("recall_id={id} consider rewarding this recall"),
            );
            // Feedback log: candidates shown (reranker training data).
            Self::log_recall_candidates(Some(id), &results);
        }

        mnemos_telemetry::global().record(
            "mnemos-retrieval",
            "recall",
            true,
            &format!("results={}", results.len()),
        );
        Ok(results)
    }

    /// Recall with spreading activation (Stimulation Layer wave loop).
    ///
    /// 1. Seed via single-pass [`Self::recall`] (without bumping activation twice).
    /// 2. Spread `max_iterations` waves: for each surfaced engram above `tau`,
    ///    fetch neighbors via `Reinforces` / `TemporalSequence` / `Contradicts`,
    ///    transfer activation via `stimulation.transfer`, decay by `gamma`,
    ///    and surface new engrams. This is the doc 07 wave loop in minimal form.
    /// 3. Merge wave-discovered engrams (attenuated) with seed results, resort.
    ///
    /// Best-effort: neighbor fetch failures are skipped via telemetry.
    pub async fn recall_stimulated(&mut self, query: &str, limit: usize) -> Result<Vec<ResonanceResult>> {
        self.recall_stimulated_scoped(query, limit, &RecallScope::default())
            .await
    }

    /// Domain-scoped spreading-activation recall. Wave-discovered engrams
    /// must clear the same scope as seeds, otherwise an edge from a seed into
    /// a foreign domain reintroduces the leakage this WP removes.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when the seed recall fails.
    pub async fn recall_stimulated_scoped(
        &mut self,
        query: &str,
        limit: usize,
        scope: &RecallScope,
    ) -> Result<Vec<ResonanceResult>> {
        // Pick up a retrained model without restarting the daemon.
        self.maybe_reload_reranker();
        // Seed phase: reuse scoped recall but avoid double activation bump.
        let mut seed_results = self.recall_scoped(query, limit, scope).await?;
        if seed_results.is_empty() || self.stimulation.config().max_iterations == 0 {
            return Ok(seed_results);
        }
        let tau = self.stimulation.config().tau_threshold;
        let gamma = self.stimulation.config().gamma_decay;
        let mut seen: HashMap<u64, f64> = seed_results
            .iter()
            .map(|r| (r.engram_id, r.resonance_score))
            .collect();
        let mut wave_ids: Vec<u64> = seed_results
            .iter()
            .filter(|r| r.resonance_score > tau)
            .map(|r| r.engram_id)
            .collect();

        // Per-edge-label credit: how much activation each traversed label
        // actually contributed. Fed back to `reward` so those weights learn
        // (previously only IDX_RECALLS ever received attribution).
        let mut label_credit: HashMap<usize, (f64, usize)> = HashMap::new();

        for _ in 0..self.stimulation.config().max_iterations {
            let mut next_wave: Vec<(u64, f64)> = Vec::new();
            for &engram_id in &wave_ids {
                let base_act = seen.get(&engram_id).copied().unwrap_or(0.0);
                if base_act <= tau {
                    continue;
                }
                // Spread via engram->engram edges (Reinforces, TemporalSequence, Contradicts).
                for (label, idx) in [
                    ("Reinforces", IDX_REINFORCES),
                    ("TemporalSequence", IDX_TEMPORAL_SEQ),
                    ("Contradicts", IDX_CONTRADICTS),
                ] {
                    let neighbors = match self
                        .stimulation
                        .neighbors(&self.storage, engram_id, label)
                        .await
                    {
                        Ok(ids) => ids,
                        Err(e) => {
                            mnemos_telemetry::global().record(
                                "mnemos-retrieval",
                                "recall_stimulated.neighbors",
                                false,
                                &e.to_string(),
                            );
                            Vec::new()
                        }
                    };
                    for nid in neighbors {
                        if seen.contains_key(&nid) {
                            continue;
                        }
                        let transferred = self.stimulation.transfer(idx, base_act);
                        let decayed = StimulationEngine::apply_decay(transferred, gamma);
                        if decayed > tau {
                            // Record this label's contribution for learning.
                            let entry = label_credit.entry(idx).or_insert((0.0, 0));
                            entry.0 += decayed.abs();
                            entry.1 += 1;
                            next_wave.push((nid, decayed));
                        }
                    }
                }
            }
            if next_wave.is_empty() {
                break;
            }
            // Insert wave results into seen and prepare next iteration.
            let mut next_ids = Vec::new();
            for (id, act) in next_wave {
                seen.insert(id, act);
                next_ids.push(id);
            }
            wave_ids = next_ids;
        }
        // Merge: wave-discovered engrams NOT in seed get real rows fetched
        // (episode text + metadata) and honest resonance from transferred
        // activation × identity alignment × contradiction penalty. Nodes that
        // fail to fetch are skipped (best-effort) and counted in telemetry.
        let now_unix_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let mut wave_added = 0_usize;
        let mut wave_skipped = 0_usize;
        for (id, act) in &seen {
            if seed_results.iter().any(|r| &r.engram_id == id) {
                continue;
            }
            let node_param = i64::try_from(*id).unwrap_or(i64::MAX);
            let Ok(read_req) = get_engram_full(node_param) else {
                wave_skipped += 1;
                continue;
            };
            let Ok(row_resp) = self
                .storage
                .client()
                .query::<serde_json::Value>(read_req)
                .send()
                .await
            else {
                wave_skipped += 1;
                continue;
            };
            let Some(row) = row_resp.get("engram").and_then(|v| v.get(0)) else {
                wave_skipped += 1;
                continue;
            };
            let mut wave_row = row.clone();
            normalize_order_row(&mut wave_row);
            let Ok(candidate) = serde_json::from_value::<EngramCandidate>(wave_row) else {
                wave_skipped += 1;
                continue;
            };
            if !in_scope(candidate.domain.as_deref(), scope) {
                wave_skipped += 1;
                continue;
            }
            let identity_alignment = identity_alignment_for(&self.storage, *id).await;
            let contradiction_factor = if candidate.contradiction_flag {
                0.5
            } else {
                1.0
            };
            let engram_ts = mnemos_core::parse_timestamp_rfc3339(&candidate.timestamp);
            let days_elapsed = (now_unix_secs - engram_ts) / 86400.0;
            let recency = (-candidate.decay_rate * days_elapsed).exp().max(0.01);
            let same_domain =
                domain_reward_allowed(candidate.domain.as_deref(), recall_domain_for(scope));
            let gate = if same_domain {
                reward_context_gate(&self.last_query_embedding, &candidate.reward_context)
            } else {
                0.0
            };
            let decay = reward_decay(&candidate.reward_updated_at, now_unix_secs);
            let reward_factor =
                (1.0 + candidate.reward_score * gate * decay).clamp(0.25, 4.0);
            seed_results.push(ResonanceResult {
                engram_id: *id,
                // Transferred activation already encodes the path
                // (seed semantic × edge weights × decay); identity,
                // contradiction and learned reward shape it like CRR factors.
                resonance_score: act
                    * identity_alignment
                    * contradiction_factor
                    * reward_factor,
                episode_raw: candidate.episode_raw,
                emotional_charge: candidate.emotional_charge,
                importance_score: candidate.importance_score,
                identity_alignment,
                semantic_sim: 1.0 - candidate.distance,
                recency_weight: recency,
                reward_score: candidate.reward_score,
                reward_factor,
                seq_head: candidate.seq_head,
                seq_pos: candidate.seq_pos,
                document_id: candidate.document_id,
                chunk_ord: candidate.chunk_ord,
                domain: candidate.domain.clone(),
                artifacts: Vec::new(),
                documents: Vec::new(),
            });
            wave_added += 1;
        }
        mnemos_telemetry::global().record(
            "mnemos-retrieval",
            "recall_stimulated.wave",
            true,
            &format!("added={wave_added} skipped={wave_skipped}"),
        );

        // Fold per-label wave credit into the seed attributions, then rewrite
        // the ledger entry for this recall so `reward` updates EVERY edge type
        // the recall actually traversed (not just IDX_RECALLS).
        let mut combined = self.last_attributions.clone();
        if combined.len() < 8 {
            combined.resize(8, 0.0);
        }
        for (idx, (sum, count)) in &label_credit {
            if *idx < combined.len() && *count > 0 {
                combined[*idx] = sum / (*count as f64);
            }
        }
        self.last_attributions.clone_from(&combined);
        let engram_ids: Vec<EngramId> = seed_results.iter().map(|r| r.engram_id).collect();
        let features: Vec<Vec<f64>> = seed_results
            .iter()
            .enumerate()
            .map(|(i, r)| mnemos_reranker::features_from_result(r, i))
            .collect();
        self.last_engram_ids.clone_from(&engram_ids);
        self.last_features.clone_from(&features);
        if let Some(id) = self.last_recall_id() {
            self.ledger.insert(
                id,
                RecallLedger {
                    attributions: combined,
                    engram_ids,
                    query_embedding: self.last_query_embedding.clone(),
                    features,
                },
            );
        }

        // Optional learned reranker, relevance floor, resort, truncate.
        self.apply_reranker(&mut seed_results);
        apply_relevance_floor(&mut seed_results);
        seed_results.sort_by(|a, b| {
            b.resonance_score
                .partial_cmp(&a.resonance_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        seed_results.truncate(limit);
        Self::log_recall_candidates(self.last_recall_id(), &seed_results);
        Ok(seed_results)
    }

    /// Apply a scalar `reward` to edge weights via Adam.
    ///
    /// An empty `attributions` slice falls back to the seed contributions
    /// recorded by the latest [`Self::recall`]; otherwise the given slice is
    /// used (and stored for future fallback calls).
    ///
    /// # Errors
    ///
    /// Currently infallible (returns `Result` for forward compatibility with
    /// fallible weight stores).
    pub async fn reward(&mut self, attributions: &[f64], reward: f64) -> Result<()> {
        if attributions.is_empty() {
            let last = self.last_attributions.clone();
            self.edge_weights.adam_update(&last, reward);
        } else {
            self.edge_weights.adam_update(attributions, reward);
            self.last_attributions.clone_from(&attributions.to_vec());
        }
        self.sync_weights();
        self.persist_weights();
        // Per-memory learning: move each surfaced engram's reward_score.
        let targets = self.last_engram_ids.clone();
        let context = self.last_query_embedding.clone();
        self.apply_engram_reward(&targets, reward, &context).await;
        // Online reranker fine-tuning (works even in shadow).
        let features = self.last_features.clone();
        self.online_reranker_update(&features, reward);
        Self::log_feedback(&serde_json::json!({
            "kind": "reward",
            "recall_id": self.last_recall_id(),
            "reward": reward,
            "ts": chrono::Utc::now().to_rfc3339(),
        }));
        mnemos_telemetry::global().record_weights(serde_json::to_value(&self.edge_weights).unwrap_or_default());
        Ok(())
    }

    /// Move each surfaced engram's learned `reward_score` toward the reward
    /// sign, storing the reward *context* (current query embedding) and the
    /// update time. Uses an exponential moving average (not an unbounded
    /// accumulator) so the score means "recent fraction of times relevant",
    /// and decays stale feedback. Best-effort: failures are swallowed.
    async fn apply_engram_reward(
        &self,
        engram_ids: &[EngramId],
        reward: f64,
        context: &[f32],
    ) {
        /// EMA weight for the newest observation.
        const EMA_ALPHA: f64 = 0.3;
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let now_rfc3339 = chrono::Utc::now().to_rfc3339();
        for id in engram_ids {
            let node_param = i64::try_from(*id).unwrap_or(i64::MAX);
            let Ok(read_req) = get_engram_reward(node_param) else {
                continue;
            };
            let Ok(current) = self
                .storage
                .client()
                .query::<serde_json::Value>(read_req)
                .send()
                .await
            else {
                continue;
            };
            let row = current.get("engram").and_then(|v| v.get(0));
            let cur_score = row
                .and_then(|r| r.get("reward_score"))
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.0);
            let cur_updated = row
                .and_then(|r| r.get("reward_updated_at"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            // Decay the old belief, then blend in the new observation.
            let decayed = cur_score * reward_decay(cur_updated, now_unix);
            let next = (decayed * (1.0 - EMA_ALPHA) + reward * EMA_ALPHA).clamp(-1.0, 1.0);
            let Ok(write_req) =
                set_engram_reward(node_param, next, context.to_vec(), now_rfc3339.clone())
            else {
                continue;
            };
            let _ = self
                .storage
                .client()
                .query::<serde_json::Value>(write_req)
                .send()
                .await;
        }
    }

    /// Parallel-safe reward: `recall_id` must be from a prior `recall`.
    /// Falls back to `reward([], score)` when the id is missing (telemetry records the miss).
    pub async fn reward_with_id(&mut self, recall_id: u64, score: f64) -> Result<()> {
        if !Self::ledger_enabled() {
            return self.reward(&[], score).await;
        }
        let Some(entry) = self.ledger.remove(&recall_id) else {
            mnemos_telemetry::global().record(
                "mnemos-retrieval",
                "reward.ledger_miss",
                false,
                &format!("recall_id={recall_id} not found (expired or already rewarded)"),
            );
            return self.reward(&[], score).await;
        };
        self.edge_weights.adam_update(&entry.attributions, score);
        self.last_attributions.clone_from(&entry.attributions);
        self.sync_weights();
        self.persist_weights();
        // Per-memory learning for exactly the engrams this recall surfaced,
        // gated by that recall's own query context.
        self.apply_engram_reward(&entry.engram_ids, score, &entry.query_embedding)
            .await;
        // Online reranker fine-tuning on this recall's feature vectors.
        self.online_reranker_update(&entry.features, score);
        Self::log_feedback(&serde_json::json!({
            "kind": "reward",
            "recall_id": recall_id,
            "reward": score,
            "ts": chrono::Utc::now().to_rfc3339(),
        }));
        mnemos_telemetry::global().record_weights(serde_json::to_value(&self.edge_weights).unwrap_or_default());
        mnemos_telemetry::global().record(
            "mnemos-retrieval",
            "reward.ledger_hit",
            true,
            &format!("recall_id={recall_id} score={score}"),
        );
        Ok(())
    }

    /// Last ledger recall id, if ledger is enabled and at least one recall ran.
    #[must_use]
    pub fn last_recall_id(&self) -> Option<u64> {
        if !Self::ledger_enabled() || self.ledger.is_empty() {
            return None;
        }
        // next_recall_id is one past the last inserted, so last is next-1 if present.
        let candidate = self.next_recall_id.wrapping_sub(1);
        if self.ledger.contains_key(&candidate) {
            Some(candidate)
        } else {
            self.ledger.keys().next().copied()
        }
    }

    /// Sequential info for one engram (best-effort).
    ///
    /// New rows carry `seq_head` / `seq_pos` on the node, so this is one point
    /// read plus one neighbour read. Legacy rows fall back to the old head
    /// walk, capped at 256 hops (with telemetry when the cap is hit).
    pub async fn sequence_info(&self, engram_id: EngramId) -> Option<SequenceInfo> {
        let node_param = i64::try_from(engram_id).unwrap_or(i64::MAX);
        let state = self.order_state(node_param).await;
        let prev_neighbors = self.temporal_neighbors(engram_id, true).await;
        let next_neighbors = self.temporal_neighbors(engram_id, false).await;
        let prev = prev_neighbors.first().map(|(id, _)| *id);
        let next_ids: Vec<EngramId> = next_neighbors.iter().map(|(id, _)| *id).collect();
        let stored = state
            .as_ref()
            .filter(|s| s.head.is_some() || s.pos.is_some());
        let sequential = prev.is_some() || !next_ids.is_empty() || stored.is_some();
        if !sequential {
            return None;
        }
        let (head, position) = match stored {
            Some(s) => {
                let head = s.head.unwrap_or(engram_id);
                let pos = s.pos.unwrap_or(0);
                (head, u64::try_from(pos).unwrap_or(0))
            }
            None => {
                let mut head = engram_id;
                let mut hops = 0_u64;
                let mut cur = engram_id;
                let mut capped = false;
                for _ in 0..256 {
                    let p = self.temporal_neighbors(cur, true).await;
                    if let Some((pid, _)) = p.first() {
                        head = *pid;
                        hops += 1;
                        cur = *pid;
                        capped = true;
                    } else {
                        capped = false;
                        break;
                    }
                }
                if capped {
                    mnemos_telemetry::global().record(
                        "mnemos-retrieval",
                        "sequence_info.legacy_cap",
                        false,
                        &format!("engram_id={engram_id} hops=256"),
                    );
                }
                (head, hops)
            }
        };
        Some(SequenceInfo {
            sequential: true,
            position,
            head_id: Some(head),
            prev_id: prev,
            next_ids,
        })
    }

    /// Follow a sequential chain from `start_id` for `depth` steps in `dir`
    /// (`"up"`/`"down"`/`"both"`). Flat id contract is preserved for existing
    /// callers; fan-out siblings are no longer dropped. For the leveled shape
    /// use [`Self::follow_sequence_leveled`].
    pub async fn follow_sequence(
        &self,
        start_id: EngramId,
        depth: usize,
        dir: &str,
    ) -> Result<Vec<EngramId>> {
        let walk = self.follow_sequence_leveled(start_id, depth, dir).await?;
        Ok(walk.levels.into_iter().flat_map(|level| level.ids).collect())
    }

    /// Leveled walk: each `SequenceLevel` holds every sibling at one `pos`.
    pub async fn follow_sequence_leveled(
        &self,
        start_id: EngramId,
        depth: usize,
        dir: &str,
    ) -> Result<SequenceWalk> {
        let node_param = i64::try_from(start_id).unwrap_or(i64::MAX);
        let state = self.order_state(node_param).await;
        let own_pos = state.as_ref().and_then(|s| s.pos).unwrap_or(0);
        let mut levels = Vec::new();
        if dir == "up" || dir == "both" {
            let mut up = self.sequence_levels(start_id, true, depth).await;
            up.reverse();
            levels.extend(up);
        }
        if dir == "both" {
            levels.push(SequenceLevel {
                pos: own_pos,
                ids: vec![start_id],
            });
        }
        if dir == "down" || dir == "both" {
            levels.extend(self.sequence_levels(start_id, false, depth).await);
        }
        Ok(SequenceWalk {
            start_id,
            direction: dir.to_string(),
            document_id: state.and_then(|s| s.document_id),
            levels,
        })
    }

    /// Gather fan-out levels in one direction, following all siblings at each
    /// hop rather than taking `.first()`.
    async fn sequence_levels(
        &self,
        start_id: EngramId,
        prev: bool,
        depth: usize,
    ) -> Vec<SequenceLevel> {
        let mut current = vec![start_id];
        let mut seen: std::collections::HashSet<EngramId> =
            std::collections::HashSet::from([start_id]);
        let mut levels = Vec::new();
        for _ in 0..depth {
            let mut by_pos: BTreeMap<i64, Vec<EngramId>> = BTreeMap::new();
            let mut next = Vec::new();
            for &id in &current {
                for (neighbor, pos) in self.temporal_neighbors(id, prev).await {
                    if !seen.insert(neighbor) {
                        continue;
                    }
                    by_pos.entry(pos).or_default().push(neighbor);
                    next.push(neighbor);
                }
            }
            if by_pos.is_empty() {
                break;
            }
            levels.extend(
                by_pos
                    .into_iter()
                    .map(|(pos, ids)| SequenceLevel { pos, ids }),
            );
            current = next;
        }
        levels
    }

    /// Point-read one engram's stored order fields.
    async fn order_state(&self, engram_id: i64) -> Option<OrderState> {
        let request = get_order_state(engram_id).ok()?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .ok()?;
        let row = response.get("engram").and_then(|v| match v {
            serde_json::Value::Array(items) => items.first(),
            other => Some(other),
        })?;
        parse_order_state(row)
    }

    /// Temporal neighbours with their on-node `seq_pos`, sorted by
    /// `(pos, seq_ord)` so fan-out siblings appear in write order.
    async fn temporal_neighbors(&self, engram_id: EngramId, prev: bool) -> Vec<(EngramId, i64)> {
        let node_param = i64::try_from(engram_id).unwrap_or(i64::MAX);
        let request = if prev {
            get_temporal_prev_pos(node_param)
        } else {
            get_temporal_next_pos(node_param)
        };
        let Ok(request) = request else {
            return self
                .legacy_temporal_ids(engram_id, prev)
                .await
                .into_iter()
                .map(|id| (id, 0))
                .collect();
        };
        let Ok(response) = self.storage.client().query(request).send().await else {
            return self
                .legacy_temporal_ids(engram_id, prev)
                .await
                .into_iter()
                .map(|id| (id, 0))
                .collect();
        };
        parse_temporal_neighbors(&response, if prev { "prev" } else { "next" })
    }

    /// Legacy `.id()` neighbour read, kept as the fallback when the ordered
    /// projection cannot be built or sent.
    async fn legacy_temporal_ids(&self, engram_id: EngramId, prev: bool) -> Vec<EngramId> {
        let node_param = i64::try_from(engram_id).unwrap_or(i64::MAX);
        let request = if prev {
            match get_temporal_prev(node_param) {
                Ok(r) => r,
                Err(_) => return Vec::new(),
            }
        } else {
            match get_temporal_next(node_param) {
                Ok(r) => r,
                Err(_) => return Vec::new(),
            }
        };
        let Ok(response) = self.storage.client().query(request).send().await else {
            return Vec::new();
        };
        parse_temporal_ids(&response, if prev { "prev" } else { "next" })
    }

    /// Read-modify-write `activation_count + 1`. All failures are swallowed
    /// by design (recall must not fail because activation bookkeeping did).
    async fn bump_activation(&self, engram_id: EngramId) {
        let node_param = i64::try_from(engram_id).unwrap_or(i64::MAX);
        let Ok(read_req) = get_engram_activation(node_param) else {
            return;
        };
        let Ok(current) = self
            .storage
            .client()
            .query::<serde_json::Value>(read_req)
            .send()
            .await
        else {
            return;
        };
        let count = current
            .get("engram")
            .and_then(|v| v.get(0))
            .and_then(|r| r.get("activation_count"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        let Ok(write_req) = set_engram_activation(node_param, count.saturating_add(1)) else {
            return;
        };
        let _ = self
            .storage
            .client()
            .query::<serde_json::Value>(write_req)
            .send()
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mnemos_core::{Result as CoreResult, StimulationConfig};
    use std::future::Future;
    use std::pin::Pin;

    fn candidate(id: EngramId, distance: f64, contradiction_flag: bool) -> EngramCandidate {
        EngramCandidate {
            id,
            episode_raw: format!("episode {id}"),
            emotional_charge: 0.3,
            importance_score: 0.8,
            decay_rate: 0.01,
            activation_count: 0,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            engram_type: "episodic".to_string(),
            compression_level: 0,
            contradiction_flag,
            reward_score: 0.0,
            reward_context: Vec::new(),
            reward_updated_at: String::new(),
            distance,
            seq_head: None,
            seq_pos: None,
            document_id: None,
            chunk_ord: None,
            domain: None,
        }
    }

    /// One day after the fixed candidate timestamp.
    const NOW: f64 = 1_767_225_600.0 + 86400.0;

    #[test]
    fn higher_semantic_similarity_wins() {
        let candidates = vec![candidate(1, 0.1, false), candidate(2, 0.4, false)];
        let sims = vec![0.9, 0.6];
        let results = compute_resonance(&candidates, &sims, NOW);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].engram_id, 1);
        assert!(results[0].resonance_score > results[1].resonance_score);
    }

    #[test]
    fn contradiction_penalty_halves_score() {
        let plain = vec![candidate(1, 0.2, false)];
        let flagged = vec![candidate(1, 0.2, true)];
        let sims = vec![0.8];
        let a = compute_resonance(&plain, &sims, NOW);
        let b = compute_resonance(&flagged, &sims, NOW);
        assert!(a[0].resonance_score > 0.0);
        let ratio = b[0].resonance_score / a[0].resonance_score;
        assert!((ratio - 0.5).abs() < 1e-12, "ratio was {ratio}");
    }

    #[test]
    fn empty_input_gives_empty_output() {
        assert!(compute_resonance(&[], &[], NOW).is_empty());
    }

    #[test]
    fn missing_semantic_entry_defaults_to_neutral() {
        let results = compute_resonance(&[candidate(1, 0.2, false)], &[], NOW);
        assert_eq!(results.len(), 1);
        assert!((results[0].semantic_sim - 0.5).abs() < 1e-12);
    }

    #[test]
    fn high_alignment_wins_semantic_tie() {
        let candidates = vec![candidate(1, 0.2, false), candidate(2, 0.2, false)];
        let sims = vec![0.8, 0.8];
        let results =
            compute_resonance_with_alignment(&candidates, &sims, NOW, &[0.2, 0.9], &[], None);
        assert_eq!(results.len(), 2);
        // Same semantics/recency/emotion: the aligned engram scores higher.
        assert_eq!(results[0].engram_id, 2);
        assert!((results[0].identity_alignment - 0.9).abs() < 1e-12);
        assert!((results[1].identity_alignment - 0.2).abs() < 1e-12);
        assert!(results[0].resonance_score > results[1].resonance_score);
    }

    #[test]
    fn empty_alignments_default_to_neutral() {
        let candidates = vec![candidate(1, 0.2, false)];
        let sims = vec![0.8];
        let aligned = compute_resonance_with_alignment(&candidates, &sims, NOW, &[], &[], None);
        let neutral = compute_resonance(&candidates, &sims, NOW);
        assert!((aligned[0].identity_alignment - 1.0).abs() < 1e-12);
        assert!((aligned[0].resonance_score - neutral[0].resonance_score).abs() < 1e-12);
    }

    #[test]
    fn recall_scope_in_scope_rules() {
        let default = RecallScope::default();
        assert!(in_scope(None, &default), "legacy rows act as shared");
        assert!(in_scope(Some(mnemos_core::DOMAIN_SHARED), &default));
        assert!(!in_scope(Some("medicine"), &default));
        assert!(!in_scope(Some(mnemos_core::DOMAIN_UNSORTED), &default));
        assert!(in_scope(
            Some("medicine"),
            &RecallScope {
                domains: vec!["medicine".to_string()],
                ..RecallScope::default()
            }
        ));
        // An explicit `unsorted` request is the documented exception.
        assert!(in_scope(
            Some(mnemos_core::DOMAIN_UNSORTED),
            &RecallScope {
                domains: vec![mnemos_core::DOMAIN_UNSORTED.to_string()],
                ..RecallScope::default()
            }
        ));
        let bridged = RecallScope {
            cross_domain: true,
            ..RecallScope::default()
        };
        assert!(in_scope(Some("medicine"), &bridged));
        assert!(in_scope(Some(mnemos_core::DOMAIN_UNSORTED), &bridged));
        let no_shared = RecallScope {
            include_shared: false,
            ..RecallScope::default()
        };
        assert!(!in_scope(None, &no_shared));
    }

    #[test]
    fn cross_domain_reward_cannot_bury_another_domain() {
        let embedding = vec![1.0, 0.0];
        let foreign = EngramCandidate {
            id: 1,
            domain: Some("medicine".to_string()),
            reward_score: -1.0,
            reward_context: embedding.clone(),
            reward_updated_at: chrono::Utc::now().to_rfc3339(),
            ..candidate(1, 0.1, false)
        };
        let home = EngramCandidate {
            id: 2,
            domain: Some("cooking".to_string()),
            ..candidate(2, 0.2, false)
        };
        let sims = [0.9, 0.8];
        let scoped = compute_resonance_with_alignment(
            &[foreign.clone(), home.clone()],
            &sims,
            NOW,
            &[1.0, 1.0],
            &embedding,
            Some("cooking"),
        );
        let alone = compute_resonance_with_alignment(
            std::slice::from_ref(&home),
            std::slice::from_ref(&sims[1]),
            NOW,
            &[1.0],
            &embedding,
            Some("cooking"),
        );
        let mixed_home = scoped.iter().find(|r| r.engram_id == 2).expect("home row");
        assert_eq!(
            mixed_home.resonance_score.to_bits(),
            alone[0].resonance_score.to_bits(),
            "a foreign negative reward changed the home ranking"
        );
        assert_eq!(mixed_home.reward_factor, 1.0);
        let foreign_row = scoped.iter().find(|r| r.engram_id == 1).expect("foreign row");
        assert_eq!(foreign_row.reward_factor, 1.0, "gate must be neutral");
        let ungated = compute_resonance_with_alignment(
            &[foreign],
            &[0.9],
            NOW,
            &[1.0],
            &embedding,
            None,
        );
        assert!(
            ungated[0].reward_factor < 1.0,
            "legacy/no-scope path keeps today's reward behaviour"
        );
    }

    #[test]
    fn alignment_response_averages_value_times_stability() {
        let response: serde_json::Value = serde_json::json!({
            "traits": [
                { "value": 0.8, "stability": 0.9 },
                { "value": 0.6, "stability": 0.4 },
            ]
        });
        let want = f64::midpoint(0.8 * 0.9, 0.6 * 0.4);
        let got = alignment_from_traits_response(&response);
        assert!((got - want).abs() < 1e-12, "got {got}, want {want}");
    }

    #[test]
    fn alignment_response_defaults_and_clamps() {
        let empty: serde_json::Value = serde_json::json!({ "traits": [] });
        assert_eq!(alignment_from_traits_response(&empty), 1.0);
        let missing: serde_json::Value = serde_json::json!({ "other": [] });
        assert_eq!(alignment_from_traits_response(&missing), 1.0);
        // Traits without numeric value/stability are skipped -> neutral.
        let unusable: serde_json::Value =
            serde_json::json!({ "traits": [{ "value": "high" }, {}] });
        assert_eq!(alignment_from_traits_response(&unusable), 1.0);
        // Out-of-range means clamp to [0, 1].
        let big: serde_json::Value =
            serde_json::json!({ "traits": [{ "value": 2.0, "stability": 2.0 }] });
        assert_eq!(alignment_from_traits_response(&big), 1.0);
        let negative: serde_json::Value =
            serde_json::json!({ "traits": [{ "value": -2.0, "stability": 1.0 }] });
        assert_eq!(alignment_from_traits_response(&negative), 0.0);
    }

    /// Fixed-vector embedder. Hand-written `Future` impl so unit tests need
    /// no extra dependencies (`async-trait` is not in `[dev-dependencies]`).
    /// Signature mirrors the `async-trait 0.1` expansion exactly: one
    /// lifetime per elided reference (`&self` -> `'life0`, `text` ->
    /// `'life1`) plus `'async_trait` on the boxed future.
    struct FixedEmbedder(Vec<f32>);

    impl EmbeddingProvider for FixedEmbedder {
        fn embed<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _text: &'life1 str,
        ) -> Pin<Box<dyn Future<Output = CoreResult<Vec<f32>>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            let v = self.0.clone();
            Box::pin(async move { Ok(v) })
        }
    }

    #[test]
    fn search_query_builds_typed_read_request() {
        // No live DB: proves the #[query] wiring (params, kind, name).
        let req = search_engrams_full(vec![0.1, 0.2], 5).expect("builds");
        assert_eq!(req.query_name(), Some("search_engrams_full"));
        assert!(matches!(
            req.request_type(),
            helix_db::QueryRequestType::Read
        ));
        let params = req.parameters().expect("parameters present");
        assert!(matches!(
            params.get("limit"),
            Some(helix_db::QueryValue::I64(5))
        ));
        assert!(matches!(
            params.get("query_embedding"),
            Some(helix_db::QueryValue::Array(v)) if v.len() == 2
        ));
    }

    #[test]
    fn identity_traits_query_builds_typed_read_request() {
        // No live DB: proves the cognitive-chain #[query] wiring (params,
        // kind, name). Node ids cross the query boundary as i64.
        let req = engram_identity_traits(7).expect("builds");
        assert_eq!(req.query_name(), Some("engram_identity_traits"));
        assert!(matches!(
            req.request_type(),
            helix_db::QueryRequestType::Read
        ));
        let params = req.parameters().expect("parameters present");
        assert!(matches!(
            params.get("engram_id"),
            Some(helix_db::QueryValue::I64(7))
        ));
    }

    #[test]
    fn sequence_walk_serializes_levels_and_omits_missing_document() {
        let walk = SequenceWalk {
            start_id: 7,
            direction: "down".to_string(),
            document_id: None,
            levels: vec![
                SequenceLevel {
                    pos: 1,
                    ids: vec![8, 9],
                },
                SequenceLevel {
                    pos: 2,
                    ids: vec![10],
                },
            ],
        };
        let json = serde_json::to_value(&walk).expect("walk serializes");
        assert!(json.get("document_id").is_none());
        assert_eq!(json["start_id"], 7);
        assert_eq!(json["direction"], "down");
        assert_eq!(json["levels"][0]["pos"], 1);
        assert_eq!(json["levels"][0]["ids"], serde_json::json!([8, 9]));
        assert_eq!(json["levels"][1]["ids"], serde_json::json!([10]));
    }

    #[test]
    fn order_sentinels_normalize_to_none_but_zero_survives() {
        let mut row = serde_json::json!({
            "$id": 3,
            "seq_head": -1,
            "seq_pos": 0,
            "seq_ord": 42,
            "document_id": -1,
            "chunk_ord": 0,
            "domain": "",
        });
        normalize_order_row(&mut row);
        let state = parse_order_state(&row).expect("row has an id sentinel absorbed");
        assert_eq!(state.head, None);
        assert_eq!(state.pos, Some(0));
        assert_eq!(state.document_id, None);
        assert_eq!(state.chunk_ord, Some(0));
        assert_eq!(state.domain, None);

        // A real row with an id parses fully, including a real document id.
        let with_id = serde_json::json!({
            "$id": 3,
            "seq_head": 1,
            "seq_pos": 2,
            "document_id": 41,
            "chunk_ord": 0,
            "domain": "code.rust",
        });
        let state = parse_order_state(&with_id).expect("id present");
        assert_eq!(state.head, Some(1));
        assert_eq!(state.pos, Some(2));
        assert_eq!(state.document_id, Some(41));
        assert_eq!(state.chunk_ord, Some(0));
        assert_eq!(state.domain.as_deref(), Some("code.rust"));
    }

    #[test]
    fn temporal_neighbors_keep_fan_out_and_sort_by_pos_then_ord() {
        let response = serde_json::json!({
            "next": [
                {"$id": 12, "seq_pos": 2, "seq_ord": 12},
                {"$id": 10, "seq_pos": 1, "seq_ord": 10},
                {"$id": 11, "seq_pos": 1, "seq_ord": 11},
                {"$id": 10, "seq_pos": 1, "seq_ord": 10},
            ]
        });
        assert_eq!(
            parse_temporal_neighbors(&response, "next"),
            vec![(10, 1), (11, 1), (12, 2)]
        );
    }

    /// Live round-trip: vector search -> CRR -> activation bump -> reward.
    /// Requires a running `HelixDB` with the MNEMOS schema + vector index.
    #[tokio::test]
    #[ignore = "needs live HelixDB at HELIX_URL (default http://localhost:6969)"]
    async fn recall_and_reward_against_live_db() {
        let storage = Storage::from_config(&mnemos_core::StorageConfig::default())
            .await
            .expect("storage builds without network I/O");
        let stimulation =
            StimulationEngine::new(StimulationConfig::default(), EdgeWeights::defaults());
        let mut pipe = RetrievalPipeline::new(
            storage,
            stimulation,
            EdgeWeights::defaults(),
            Box::new(FixedEmbedder(vec![0.1; 8])),
        );
        let results = pipe.recall("a joyful celebration", 5).await.expect("recall");
        assert!(results.len() <= 5);
        pipe.reward(&[0.5; 8], 1.0).await.expect("explicit-attribution reward");
        pipe.reward(&[], 1.0).await.expect("stored-attribution reward");
    }

    /// Live cognitive chain: Engram -> Recalls -> Concepts -> Defines ->
    /// Identity traits folded to a unit-range alignment. Requires a running
    /// `HelixDB` with the MNEMOS schema (an engram with id 1 need not exist:
    /// unlinked ids fall back to neutral 1.0).
    #[tokio::test]
    #[ignore = "needs live HelixDB at HELIX_URL (default http://localhost:6969)"]
    async fn live_identity_alignment_is_unit_range() {
        let storage = Storage::from_config(&mnemos_core::StorageConfig::default())
            .await
            .expect("storage builds without network I/O");
        let alignment = identity_alignment_for(&storage, 1).await;
        assert!(
            (0.0..=1.0).contains(&alignment),
            "alignment in [0,1]: {alignment}"
        );
    }
}
