# Multi-Domain Memory + Decision Gateway — Architecture Spec

Status: **proposal, not implemented**. This document is the agreed layout for the next
development phase. No code in this repository has been changed to match it yet.

Companion docs: `PROJECT-PLAN.md`, `docs/parallel-recall-risks.md`,
`docs/documents-artifacts-and-feed.md` (order, file storage, and where decisions must *not*
be used), `docs/interfaces-and-airgapped-containers.md` (Unix socket + no-outbound
deployment).

---

## 1. Problem statement

Today Engram stores one flat, global graph:

- `Engram`, `Concept`, `Identity` have **no domain / namespace / tenant field**.
- `Concept` identity is the bare `name`, so "Python" (language) and "Python" (snake)
  collapse into one node; `AbstractsTo` edges then cross-contaminate.
- Reranking is a 9-feature linear model learned from `feedback.jsonl`. It cannot
  condition on domain, and it saturates quickly.
- `reward_context` is a cosine gate over query embeddings only; overlapping vocabulary
  makes a negative reward in one domain suppress memories in another.
- Ingestion makes 3–4 separate LLM round trips (tagger, scorer, extractor), each
  uncalibrated and independently prompted.

Result: as soon as a user stores more than one kind of knowledge, recall gets noisy,
concepts merge incorrectly, and feedback from one domain pollutes another.

## 2. Goals

1. **Deterministic domain isolation.** Cross-domain results never appear unless
   explicitly requested. Concept identity is `(domain, name)`.
2. **One small, provider-agnostic decision gateway.** No provider URL, model id, header,
   or wire format is hardcoded in engine logic. Adding a provider is a config edit.
3. **Replace the trainable reranker and the LLM feature extractors** with typed,
   calibrated decisions (`predicate` / `choice` / `score`).
4. **Keep adaptation without training.** `reward` drives per-domain thresholds and a
   persistent decision cache.
5. **Measurable reliability.** Per-domain precision@k, abstention rate, and
   cross-domain leakage rate (target ≈ 0).

## 3. Honest non-goal

This will not outperform Google at web search: crawl scale and freshness are not in play.
The winnable target is **generic retrieval (BM25 / embedding-only RAG) over private,
multi-domain agent memory**, where Google has no coverage and Engram has per-user
feedback plus graph structure. All benchmarks below target that, not Google's index.

---

## 4. Current state (verified in this repo)

| Area | State |
|---|---|
| Workspace | 28 crates, ~14k LOC Rust, HelixDB embedded |
| Retrieval | CRR scoring + spreading activation (`mnemos-retrieval`) |
| Learning | `mnemos-edge-weights` (Adam) + `mnemos-reranker` (linear, pairwise, shadow at `alpha=0`) |
| Feature extraction | `mnemos-emotional-tagger`, `mnemos-importance-scorer`, `mnemos-concept-extractor` (all LLM) |
| Feedback | `reward` → EMA `reward_score`, cosine-gated by `reward_context` |
| Interfaces | CLI, HTTP (`engramapi.txt`), MCP stdio + HTTP |
| Domain support | **none** |
| Decision API support | **none** |

---

## Part A — Multi-domain model

### A1. `Domain` node

New node type, one per logical domain:

```rust
pub struct Domain {
    pub id: Option<DomainId>,
    pub name: String,              // stable slug: "medicine", "code.rust", "cooking"
    pub description: String,       // fed to the router as the option description
    pub parent: Option<String>,    // optional hierarchy: "code" -> "code.rust"
    pub embedding: Option<Vec<f32>>, // centroid of member engrams (for routing hints)
    pub quarantine: bool,          // true => not used for default recall
    pub created_at: DateTime<Utc>,
}
```

A reserved domain `shared` exists for genuinely cross-domain content. A reserved
`unsorted` domain is the quarantine target for low-confidence routing.

### A2. Schema changes

Add to every memory-bearing node and edge:

```text
Engram.domain      : String     // required, default "shared" for legacy rows
Concept.domain     : String     // required
Identity.domain    : String     // required
<all edges>.domain : String     // inherited from the source node at write time
```

Concept uniqueness becomes `(domain, name)`. A concept lookup must always be scoped;
there is no global concept namespace.

Migration: on first open of an existing database, backfill missing `domain` with
`shared` and log a one-time `migration: domain backfilled` line.

### A3. Routing at ingest

New optional inputs on ingest: `--domain <slug>` (explicit override).

If absent, the gateway answers `domain.route` (`choice`) over the **registered,
non-quarantined domains** plus `shared`. Rules:

- `confidence >= τ_route_in` → assign that domain.
- `τ_route_in > confidence >= τ_route_out` → assign best domain, set
  `domain_confidence` on the node, and flag for review in telemetry.
- `confidence < τ_route_out`, or no domains registered → **`unsorted` quarantine**.
  Never silently merge into an existing domain.

The router sees only domain *names + descriptions*, not the whole registry schema, to
keep the `state` small.

### A4. Scoping at recall

Recall signature gains `domain: Option<Vec<String>>` and
`cross_domain: bool = false`.

- Default: candidates come only from the requested domain(s) and `shared`.
  Quarantined (`unsorted`, `quarantine=true`) domains are excluded.
- `cross_domain = true`: the explicit bridge search. It runs per-domain retrieval and
  merges with a per-domain score normalization, and **tags each result with its domain**.
- Query without an explicit domain: gateway answers `domain.route` on the query; if
  confidence is low, search `shared` + all non-quarantined domains with per-domain
  calibration instead of guessing one.

This is where most "noise" disappears: foreign-domain candidates never enter CRR.

### A5. Reward isolation

Replace the cosine-only gate with a two-part gate:

```text
if candidate.domain != recall.domain (and neither is "shared"):
    reward_factor = 1.0            // neutral, hard stop
else:
    gate = cosine(query_embedding, candidate.reward_context)   // existing soft gate
    reward_factor = clamp(1 + reward_score * gate * decay, 0.25, 4.0)
```

A negative reward in `medicine` can never bury a memory in `cooking`.

### A6. Cross-domain canonical entities

New node type `CanonicalEntity` (name, type, description) for things that genuinely
span domains (e.g. "Apple Inc.", "Rust (programming language)").

- Domain-scoped `Concept` nodes link to it via `SameAs` with a confidence.
- Cross-domain recall may expand through `CanonicalEntity`, but never by merging
  concepts automatically.
- `SameAs` links are created only by the consolidation pass with a `choice` decision;
  never at ingest.

### A7. Consolidation scoping

- Decay / prune / compress: per domain (a per-domain sweep, so thresholds can differ).
- Contradiction detection: **within a domain only**. Cross-domain differences are
  different frames, not contradictions; `CanonicalEntity` overlap is recorded as
  `RelatedAcross`, and it never down-weights.
- Mitosis (concept split) and merge: within a domain. Cross-domain merge requires an
  explicit `SameAs` decision.
- Identity crystallization: per domain.

### A8. Quarantine

`unsorted` starts quarantined. A quarantine review pass (CLI `engram domain review`)
lists quarantined engrams with the router's best guess and confidence. Promotion is an
explicit action, and promotion moves the node + its edges atomically.

---

## Part B — Decision gateway

### B1. There is one verified wire format (plus a thin normaliser for compat)

**Correction to an earlier draft of this document.** The "OpenAI Decisions" format
(`POST /v1/decisions` with `questions: [...]` and `predicate`/`options`/`levels`) is
**not a real OpenAI API**. `https://api.openai.com/v1/decisions` returns `404`, and the
gateway list (agentgateway / TrueFoundry / OpenRouter aliases) was asserted without a
source. Planning against it would mean implementing an adapter for an envelope that no
endpoint accepts.

**Correction, verified 2026-11-30.** `/v1/decisions` *does* exist at some providers:
`https://api.inceptionlabs.ai/v1/decisions` answers 200 with the System One envelope
(`{model, answers, usage}`), and so does `/v1/systemone` on the same host. So the
*path* is not universal, and a hardcoded `{base}/v1/systemone` breaks on a base that
already carries one — which is why the URL is now derived from the configured base
(`SystemOneProvider` URL builder) rather than appended blindly. The statement above
stands for `api.openai.com` only.

The **only** format verified against a live spec is System One. From the vendored
`__vendors/typesafe-docs/openapi.json`:

| Fact | Value |
|---|---|
| Server | `https://api.typesafe.ai` |
| Endpoints | `POST /v1/systemone`, `GET /v1/models` |
| Auth | `HTTPBearer` — `Authorization: Bearer $TYPESAFE_API_KEY` |
| Request | `{model, state, questions, assets?}` — `model`, `state`, `questions` required |
| `state` | `string \| object \| array` |
| `questions` | **object/map** keyed by question name (min 1 property) |
| `assets` | optional map of image placeholders → `{type:"image", format, data_base64}` |
| Response | `{model, answers, usage:{input_tokens, output_tokens}}` |
| `answers` | **object/map** keyed by the same question names |
| `model` in response | may differ from the request alias — **log it, it is the version** |

```json
// POST /v1/systemone
{"model":"jev-latest",
 "state":{"text":"the sky is blue","candidates":[{"id":7,"text":"sky color"}]},
 "questions":{
   "is_claim":     {"type":"noul","instructions":"Does `text` assert a fact?",
                    "criteria":{"true":"a factual assertion","false":"a question or opinion"}},
   "mem_type":     {"type":"choice","instructions":"What kind of memory is `text`?",
                    "criteria":{"episodic":"an event","semantic":"a fact","procedural":"a how-to"}},
   "importance":   {"type":"score","instructions":"How important is `text` long-term?",
                    "criteria":["trivial","minor","useful","important","critical"]},
   "relevant_7":   {"type":"noul","instructions":"Does `candidates[0]` answer the question in `text`?"}
 }}
```

Question types, exactly as the spec defines them:

| Canonical | `type` | `criteria` shape | Answer fields |
|---|---|---|---|
| predicate | `noul` | optional `{true, false}` (plain descriptions, **not** "not X") | `noul` (0-1). **No `confidence`** |
| choice | `choice` | object map, min 1, **max 255** options | `choice`, `probabilities` (map), `confidence` |
| score | `score` | ordered array, min 1, **max 10** levels | `score` (fractional expected value), `probabilities`, `confidence`, `legend` |
| box (images) | `box` | — | `box:{top,bottom,left,right}`, `confidence` |

Hard limits worth encoding in the gateway, because they change request shape:
`choice.criteria` ≤ **255** options, `score.criteria` ≤ **10** levels. A recall call with
N=20 candidates needs 20 `noul` questions — fine — but a `concept.link` choice over more
than 255 candidate concepts must be **split or pre-filtered**, not silently truncated.

Two operational constraints from the docs:

- Image requests require the header `TypeSafe-Danger-Zone-Images: true`; box questions
  require their own opt-in header. Both are provider-config, never engine logic.
- `instructions` accepts `string | object | array`, so structured questions are native.

**Consequence.** The engine has **one** adapter (`systemone`) and one optional
`openai_compat` normaliser for self-hosted look-alikes. Any future provider that speaks a
different envelope is a *new adapter*, and the doc should say so honestly rather than
claiming "adding a provider never requires engine changes".

Sources (vendored locally, no network needed at implementation time):
`__vendors/typesafe-docs/openapi.json`, `api.md`, `primitives.md`, `models.md`;
skill guidance at `__vendors/typesafe-skills/skills/typesafe-ai/SKILL.md`.

### B2. No hardcoded URLs — provider registry

All provider endpoints, models, headers, and auth come from config. Code contains **no**
default base URL and **no** vendor model id. The only built-in strings are the two wire
formats' *field names*.

Config file, path from `MNEMOS_DECISION_CONFIG` (TOML or JSON), with env-only mode as a
fallback for single-provider deployments:

```toml
[gateway]
default_provider = "primary"
timeout_ms        = 8000
max_retries       = 2
circuit_failures  = 5
circuit_reset_ms  = 30000
cache_path        = "./data/helix/decision-cache.sqlite"
cache_ttl_secs    = 86400
cache_max_entries = 200000

# ---- providers: add as many as you want, any mixture of formats ----

[[provider]]
id        = "primary"
kind      = "systemone"                # "systemone" | "openai_compat" (see B1 correction)
base_url  = "${MNEMOS_DECISION_BASE_URL}"   # REQUIRED, always from config
model     = "${MNEMOS_DECISION_MODEL}"
auth      = { type = "bearer", token_env = "MNEMOS_DECISION_API_KEY" }
headers   = {}                           # arbitrary extra headers
max_questions = 64
max_state_tokens = 64000                 # gateway trims; provider limits enforced
price_input_per_mtok = 0.0               # optional, for cost telemetry

[[provider]]
id        = "jev"
kind      = "systemone"
base_url  = "${JEV_BASE_URL}"
model     = "${JEV_MODEL}"
auth      = { type = "bearer", token_env = "JEV_API_KEY" }

[[provider]]
id        = "clef"
kind      = "systemone"
# URL templates are config, not code: {account_id} is substituted from env/config.
base_url  = "${CLOUDFLARE_AI_URL_TEMPLATE}"
model     = "${CLEF_MODEL}"
auth      = { type = "bearer", token_env = "CLOUDFLARE_AUTH_TOKEN" }

[[provider]]
id        = "local"
kind      = "systemone"
base_url  = "${LOCAL_DECISION_URL}"
model     = "s1-fast"
auth      = { type = "none" }

# ---- per-decision routing, cheapest capable provider first ----

[route]
domain_route      = ["primary"]
engram_type       = ["primary"]
memory_importance = ["primary"]
memory_valence    = ["primary"]
concept_link      = ["primary"]
recall_relevance  = ["primary", "jev"]
recall_answerable = ["primary"]
contradiction     = ["local"]
memory_keep       = ["local"]
concept_mitosis   = ["local"]
```

Notes:

- `kind` selects the adapter (`systemone` → direct; `openai_compat` → a thin normaliser for
  self-hosted envelopes that differ only in field names). A genuinely different envelope is
  a new adapter, not a config change.
- `auth.type` supports at minimum `none` | `bearer` | `header` (custom header name and
  token env). New auth shapes are added to config, not to engine call sites.
- `base_url` supports `{account_id}`-style placeholders resolved from config/env, which
  covers Cloudflare-style per-account URLs without hardcoding anything.
- Provider catalog (Jev, OpenAI, Clef, Decision Models, OpenRouter, Microsoft Foundry,
  self-hosted Kev/Laya/Strands) lives in `docs/`, as examples only.

### B3. Rust surface

New crate `mnemos-decision-gateway`:

```rust
pub enum Question {                     // canonical, wire-agnostic
    Predicate { name, instructions },
    Choice    { name, instructions, options: BTreeMap<String, String> },
    Score     { name, instructions, levels: Vec<String> },   // low -> high
}

pub struct DecisionRequest {
    pub kind: DecisionKind,             // enum of the registry names (B1 route keys)
    pub state: serde_json::Value,       // string | object | array
    pub questions: Vec<Question>,
    pub provider_override: Option<String>,
}

pub struct Answer {
    pub name: String,
    pub value: AnswerValue,             // Probability(f64) | Choice{choice, probabilities, confidence} | Score{score, probabilities}
    pub model_version: String,
}

#[async_trait]
pub trait DecisionProvider: Send + Sync {
    fn id(&self) -> &str;
    fn supports(&self) -> WireFormat;
    async fn decide(&self, req: &DecisionRequest) -> Result<Vec<Answer>>;
}
```

Implementations: `SystemOneProvider`, `OpenAiCompatProvider` (normaliser only),
`MockProvider` (tests, no network). The gateway owns retries, circuit breaker, routing, caching, and cost
accounting; adapters only translate.

### B4. Resilience (required because the deployment is API-required)

- **Retry** with exponential backoff on 429/5xx/timeout (bounded by `max_retries`).
- **Circuit breaker** per provider: after `circuit_failures`, open for `circuit_reset_ms`.
- **Fallback chain** per decision kind (`route.*`).
- **Degraded mode**: if every provider fails, recall still returns CRR-only results with
  `"degraded": true` and the failed decision kinds. Never fail a recall because an API
  is down; never silently pretend quality is unchanged.
- **Timeout budget** per recall class (rerank cheaper than consolidation).

### B5. Persistent decision cache

- Storage: SQLite file at `gateway.cache_path` (alongside HelixDB; survives restarts).
- Key: `hash(kind, provider_id, model_version, canonical(state), canonical(questions))`.
- Value: answers + model version + timestamp + cost.
- Invalidation: TTL, plus explicit domain-scoped invalidation on ingest into that domain.
- Two uses: (1) dedupe identical/very frequent decisions, (2) audit trail for
  "why did this recall return X".

### B6. Standalone proxy

`engram decide-serve` exposes the same gateway at `POST /v1/decisions` (canonical
OpenAI shape) and optionally `POST /v1/systemone` (translated), so other tools share
one configured provider set. Disabled by default; enabled per config.

### B7. Privacy / trust

Because decisions are API-required, the following are mandatory:

- Per-provider `redact: bool` and a redaction hook run before send (strip configured
  regexes/PII fields).
- Per-provider `allow_private_data: bool`; EU-tier / zero-retention providers can be
  marked safe, peer-to-peer providers cannot.
- Decision cache is local and contains the same data that was sent; it obeys the same
  retention setting.
- Every API call logs provider, model version, decision kind, token count, cost, and a
  salted hash of the input — not the input itself (unless `telemetry.capture_inputs`).

---

## Part C — Decision registry

Named once in code as constants; reused by ingest, recall, consolidation.

| Name | Type | Called from | Replaces |
|---|---|---|---|
| `domain.route` | choice (domain registry + `shared`) | ingest, query | — (new) |
| `engram.type` | choice (episodic / semantic / procedural) | ingest | hardcoded `episodic` |
| `memory.importance` | score (4 levels: trivial…critical) | ingest | `mnemos-importance-scorer` |
| `memory.valence` | score (5 levels: very negative…very positive) | ingest | `mnemos-emotional-tagger` |
| `concept.link` | choice (candidate concepts in domain + `new` + `none`) | ingest | free-form extraction |
| `recall.relevance` | predicate ×N (one per candidate) | recall | **linear reranker** |
| `recall.answerable` | predicate (does any candidate answer the query?) | recall | constant relevance floor |
| `memory.contradicts` | predicate ×N pairs | consolidation | contradiction LLM verify |
| `memory.keep` | predicate | consolidation | decay rules alone |
| `concept.mitosis` | choice (merge / split / keep) | consolidation | mitosis rules |
| `concept.same_as` | choice (canonical entity candidates + `none`) | consolidation | — (new) |

Batching rules:

- Ingest = **one** gateway call with `domain.route`, `engram.type`,
  `memory.importance`, `memory.valence`, and up to N `concept.link`-style choices.
- Recall = **one** call with N `recall.relevance` predicates + `recall.answerable`.
- Consolidation = batched calls over pairs; latency budget is generous.
- The gateway enforces `max_questions` and `max_state_tokens`; over-budget state is
  trimmed by priority (query first, then nearest candidates, then most recent), and the
  trim is recorded in telemetry.

---

## Part D — Pipelines

### D1. Ingest

```
text ──► [optional domain override]
      ──► ONE decision call: {domain.route, engram.type, memory.importance, memory.valence}
      ──► embed (unchanged; needed for retrieval, not a decision)
      ──► concept.link decision(s) against existing (domain, name) concepts
      ──► write Engram(domain, type, importance, valence) + Concept links
      ──► invalidate decision cache for that domain
```

If routing confidence is below `τ_route_out`: write to `unsorted`, skip concept linking
until review. No partial writes: the engram is written after decisions resolve, or in
`unsorted` if degraded.

### D2. Recall (cascade)

```
query
 ├─ resolve domain (explicit > gateway domain.route > calibrated multi-domain)
 ├─ CRR + vector search  → top-N (N=20 default)   [local, cheap, always]
 ├─ confidence gate: if top-score margin > τ_margin → skip API, return
 ├─ ONE decision call: N× recall.relevance + recall.answerable
 ├─ rerank by relevance probability, apply per-domain τ_relevance
 ├─ if answerable.probability < τ_abstain[d] → "I don't know"
 └─ spreading activation within domain (unchanged), then return with:
       domain, domain_confidence, degraded flag, decision cache hit/miss
```

### D3. Consolidation ("sleep")

Unchanged structure, but decisions replace heuristics:

- `memory.keep` gates pruning (batched, local provider).
- `memory.contradicts` verifies candidate pairs within a domain.
- `concept.mitosis` chooses merge/split/keep.
- `concept.same_as` proposes cross-domain `CanonicalEntity` links.
- Per-domain sweeps; report counters per domain.

---

## Part E — Reward → thresholds + cache (no training)

Delete the trainer. `reward(recall_id, score)` now updates, per domain `d`:

1. **Threshold calibration** (`DomainPolicy` node):
   - `τ_relevance[d]`, `τ_abstain[d]`, `τ_route_in/out[d]`.
   - Update: EMA of precision at the accepted set, or a Wilson lower bound over a
     sliding window of rewarded/unrewarded recalls. Requires a minimum sample count
     before it deviates from defaults.
2. **Confirmed-hit cache**: `(d, engram_id)` marked as a confirmed relevant result with
   its context embedding; repeat queries can bypass the relevance decision (not the
   vector search).
3. **Eval labels**: appended to a per-domain golden set for offline evaluation.

No weights are trained anywhere. Adaptation is a control loop with 2–4 parameters per
domain.

---

## Part F — Evaluation

Harness: `crates/mnemos-eval` (new) + `tests/eval_*.rs`.

Per-domain golden set: `(query, expected_engram_ids | "none")`. Report:

| Metric | Target |
|---|---|
| precision@k per domain | > CRR-only baseline by a margin agreed per domain |
| recall@k per domain | no regression |
| abstention correctness | "I don't know" only when truly unanswerable |
| **cross-domain leakage rate** | **≈ 0** (hard gate) |
| p50/p95 recall latency | within budget (cascade keeps p50 API-free) |
| cost per recall | tracked; alert on regression |
| decision cache hit rate | > 60% on steady-state traffic |

Leakage rate is the headline number: fraction of returned engrams whose domain is not
the query's domain (excluding `shared` and explicit `cross_domain` searches).

---

## Part G — Removals and migration

Delete once Phases 1–2 land:

- `mnemos-reranker` trainer (weights, pairwise loss, `feedback.jsonl` training). Keep the
  `blend` shape only if the API rerank needs a smooth rollout; otherwise remove.
- `MNEMOS_RERANKER_*` env vars and `models/reranker-seed.json`.
- The LLM-backed internals of `mnemos-emotional-tagger`, `mnemos-importance-scorer`,
  `mnemos-concept-extractor` (their traits can remain, re-implemented over the gateway).

Keep:

- `mnemos-edge-weights` (edge/activation learning is separate from reranking and still
  useful for spreading activation).
- `reward` (repurposed, Part E).
- CRR and the vector index (the recall engine).

Docs to update: `README.md` (remove "no server required" as an absolute; state local
index + API decisions + pinned versions + cache + graceful degradation), `.env.example`,
`engramapi.txt` (domain params, degraded flag, decision metadata).

---

## Part H — Phases and acceptance criteria

### Phase 0 — Deterministic multi-domain core (no API)

- `Domain` node + `domain` fields + migration backfill to `shared`.
- `Concept` uniqueness `(domain, name)`; scoped lookups.
- Recall `domain` filter, default `shared` + requested; quarantine excluded.
- Hard domain gate on rewards.
- CLI: `engram domain add|list|review|promote`.

**Accept:** existing tests pass; a seeded two-domain fixture returns zero cross-domain
leakage; a concept named "Python" exists twice without merging.

### Phase 1 — Gateway crate

- `mnemos-decision-gateway`: `DecisionProvider` trait, `SystemOneProvider`,
  `OpenAiCompatProvider`, `MockProvider`.
- Config-driven provider registry (no hardcoded URLs), per-kind routing, retries,
  circuit breaker, SQLite cache, cost telemetry, `engram decide-serve`.
- Degraded mode wired into recall.

**Accept:** unit tests run fully offline against `MockProvider`; a config with two
providers of different formats serves identical canonical requests; killing the provider
mid-recall yields CRR-only results flagged `degraded: true`.

### Phase 2 — Replace reranker + ingest extraction

- `recall.relevance` + `recall.answerable` rerank; remove linear model.
- Ingest collapses to one decision call; concept linking via `concept.link`.
- `reward` → thresholds + confirmed-hit cache.

**Accept:** per-domain precision@k beats CRR-only on the golden set; p50 recall hits the
API-free fast path on confident queries; no training code remains.

### Phase 3 — Consolidation decisions

- `memory.keep`, `memory.contradicts`, `concept.mitosis`, `concept.same_as`.
- Per-domain sweeps and reporting.

**Accept:** contradiction links are domain-local; `SameAs` proposals are never applied
automatically at ingest; per-domain consolidation report matches expectations.

### Phase 4 — Evals + tuning

- `mnemos-eval`, golden sets, leakage/precision/latency/cost dashboard.
- Threshold defaults per domain derived from Phase 2–3 data.

**Accept:** published report in `docs/` with the Part F table, per domain.

---

## Part I — Open questions (resolve before Phase 1)

1. **Default `shared` semantics.** Does `shared` participate in every recall by default,
   or only on explicit opt-in? (Recommendation: participate, but with a smaller score
   weight and tagged in results.)
2. **Domain hierarchy.** Flat slugs only, or parent/child (`code` → `code.rust`)?
   (Recommendation: keep `parent` in the schema now, resolve inheritance later.)
3. **Decision cache retention vs privacy.** A cached decision contains the same text that
   was sent. Default TTL and whether values are encrypted at rest.
4. **Cost ceiling.** Hard budget per day; what happens on exceed (degrade vs fail)?
   (Recommendation: degrade recall rerank, keep ingest and consolidation, alert.)
5. **Model pinning policy.** Require an explicit pinned model id per provider; reject
   floating aliases in production config?
6. **`τ_route_*` bootstrap.** Start permissive (route more to `unsorted`) or permissive
   toward best-guess? (Recommendation: bias to `unsorted`; noise is worse than
   fragmentation, and review is cheap.)
