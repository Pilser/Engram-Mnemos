# WP-07 — Decision Gateway

**Wave:** B · **Owns:** `crates/mnemos-decision-gateway/**` (new) · **Depends on:** WP-02

**Produces:** `DecisionProvider` trait, System One adapter, cache, degradation

---

## Read this first: the wire format is System One only

`docs/multi-domain-and-decision-architecture.md` §B1 was corrected. Summary of what is
actually verified (`__vendors/typesafe-docs/openapi.json`):

```text
POST https://api.typesafe.ai/v1/systemone
Authorization: Bearer <key>

{"model":"jev-latest",
 "state": <string | object | array>,
 "questions": {"<name>": {"type":"noul|choice|score|box", "instructions": ..., "criteria": ...}},
 "assets": {"<placeholder>": {"type":"image","format":"png","data_base64":"..."}}}   // optional

→ {"model":"jev-1.14.0", "answers": {"<name>": {...}}, "usage":{"input_tokens":N,"output_tokens":M}}
```

Hard limits that change request shape:

| Limit | Value | Consequence |
|---|---|---|
| `choice.criteria` max | **255** options | `concept.link` over >255 candidates must pre-filter |
| `score.criteria` max | **10** levels | any score rubric is capped at 10 |
| `questions` | map, min 1 | names are your ids; the response echoes them |

`noul` answers **have no `confidence`** field — only `noul` (0-1). Do not invent one.

`state` truncation is ours to manage: there is no documented per-request token cap in the
spec, so the gateway enforces its own budget (§Batching).

---

## ADD — workspace crate

```toml
    "crates/mnemos-decision-gateway",
```
```toml
mnemos-decision-gateway = { path = "crates/mnemos-decision-gateway" }
```

Dependencies: `mnemos-core`, `mnemos-telemetry`, `serde`, `serde_json`, `tokio`,
`async-trait`, `reqwest` (TCP transport), `hyper` (Unix transport, added in 13),
`chrono`, `thiserror`.

> **`toml` is not a direct dependency anywhere** (verified: it appears in `Cargo.lock` at
> line 4807 only transitively). Adding it for the provider registry is a legitimate new
> direct dependency — say so in the PR. If you want zero new deps, accept JSON-only config
> (`serde_json` is already direct) and document that, rather than silently shipping a
> half-working TOML path.

## ADD — canonical types

```rust
/// Wire-agnostic question. Never contains a provider field name.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Question {
    Predicate { name: String, instructions: String, criteria: Option<CriteriaText> },
    Choice    { name: String, instructions: String, options: BTreeMap<String, String> },
    Score     { name: String, instructions: String, levels: Vec<String> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CriteriaText { pub r#true: Option<String>, pub r#false: Option<String> }

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AnswerValue {
    Predicate { probability: f64 },
    Choice { choice: String, confidence: f64, probabilities: BTreeMap<String, f64> },
    Score  { score: f64, confidence: f64, probabilities: BTreeMap<String, f64> },
}

pub struct Answer {
    pub name: String,
    pub value: AnswerValue,
    /// The model that actually answered (response `model`, not the request alias).
    pub model_version: String,
}

pub enum DecisionKind { DomainRoute, EngramType, MemoryImportance, /* … see 09 */ }

pub struct DecisionRequest {
    pub kind: DecisionKind,
    pub state: serde_json::Value,
    pub questions: Vec<Question>,
    pub provider_override: Option<String>,
}
```

**Validation belongs in the constructor, not the adapter.** A `Question` that violates a
limit should fail before any network call:

```rust
impl Question {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Choice { options, .. } if options.len() > 255 =>
                Err(GatewayError::Invalid("choice has >255 options; pre-filter")),
            Self::Score { levels, .. } if levels.is_empty() || levels.len() > 10 =>
                Err(GatewayError::Invalid("score needs 1..=10 levels")),
            Self::Predicate { name, .. } | Self::Choice { name, .. } | Self::Score { name, .. }
                if name.trim().is_empty() =>
                Err(GatewayError::Invalid("question name is required")),
            _ => Ok(()),
        }
    }
}
```

## ADD — adapter trait

```rust
#[async_trait]
pub trait DecisionProvider: Send + Sync {
    fn id(&self) -> &str;
    fn wire(&self) -> WireFormat;          // SystemOne | OpenAiCompat
    async fn decide(&self, req: &DecisionRequest) -> Result<Vec<Answer>>;
}
```

`SystemOneProvider::decide`:

```text
1. convert Vec<Question> → {"name": {...}} map   (reject duplicate names)
2. build body {model, state, questions, assets?}
3. POST base_url + "/v1/systemone"
4. parse {"model", "answers", "usage"}
5. map each answer by type, return Vec<Answer> in the SAME order as requested
6. record usage + model_version in telemetry
```

`OpenAiCompatProvider` is a **normaliser only** — it exists for self-hosted envelopes that
differ in field names. It is *not* the phantom "OpenAI /v1/decisions" API. If a provider
needs a genuinely different envelope, that is a new adapter and the doc must say so.

## ADD — provider registry (config)

`DecisionsConfig` from WP-02 is the env-only path. When `MNEMOS_DECISION_CONFIG` is set, parse
TOML:

```toml
[gateway]
default_provider = "primary"
timeout_ms = 8000
max_retries = 2
circuit_failures = 5
circuit_reset_ms = 30000
cache_path = "./data/helix/decision-cache.jsonl"
cache_ttl_secs = 86400
cache_max_entries = 200000

[[provider]]
id = "primary"
kind = "systemone"
base_url = "${TYPESAFE_BASE_URL:-https://api.typesafe.ai}"
model = "${TYPESAFE_MODEL:-jev-latest}"
auth = { type = "bearer", token_env = "TYPESAFE_API_KEY" }

[route]
domain_route = ["primary"]
recall_relevance = ["primary"]
```

Requirements:

- **No default base URL in code.** The `${VAR:-default}` form keeps defaults *in config*,
  not in Rust. If a required var is missing and has no config default, fail at load.
- `auth.type`: `none | bearer | header { name, token_env }`.
- `base_url` may be `http+unix://…` (13 adds the transport; 08 can reject it with a clear
  "transport not available" error until then).

## ADD — resilience

```text
per provider:
  retry on 429/5xx/timeout, exponential backoff, bounded by max_retries
  circuit breaker: circuit_failures consecutive failures → open for circuit_reset_ms
  NO retry on 400/401/403 (config/key problem; retrying burns budget and hides the bug)
```

Fallback chain per `DecisionKind` from `[route]`. If every provider fails:

```rust
Err(GatewayError::Degraded { kinds: Vec<DecisionKind> })
```

…and every caller converts that into the documented default, never into a user-visible
failure. That conversion lives in **09**, not here — the gateway must not silently invent
answers.

## ADD — cache

Append-only JSONL is enough for the first version (no SQLite dependency):

```text
$data_root/decision-cache.jsonl
{"k":"<hash>","kind":"domain_route","model":"jev-1.14.0","a":{...},"ts":"...","cost":0.0}
```

`k = sha256(kind ‖ provider_id ‖ model ‖ canonical(state) ‖ canonical(questions))`.
Canonical = sorted object keys, stable floats. TTL + `cache_max_entries` with a periodic
compaction (rewrite the file dropping expired/oldest).

Two uses, and only two: dedupe identical decisions, and "why did this recall return X".

## ADD — `MockProvider`

```rust
pub struct MockProvider { scripted: Mutex<HashMap<String, Vec<Answer>>>, calls: AtomicUsize }
```

Tests must run fully offline. This is the acceptance gate: **no test in this workspace
touches a real provider.**

## DO NOT

- **Do not** hardcode any URL, model id, or header name in Rust.
- **Do not** read `noul` answers' `confidence` — it does not exist.
- **Do not** send more than 255 choice options or 10 score levels. Validate, do not truncate.
- **Do not** treat a provider failure as a negative answer ("no"). It is an error, surfaced
      as degraded.
- **Do not** put provider-specific field names in `Question`/`Answer`.
- **Do not** retry 4xx.

## Tests

1. `Question::validate` rejects 256 options, 11 levels, empty name, empty levels.
2. `SystemOneProvider` against a wiremock/`hyper` test server returning a fixture response
   → `Vec<Answer>` ordered like the request, `model_version` taken from the response.
3. Duplicate question names rejected before the call.
4. 429 → retried `max_retries` times then `Degraded`; 401 → **not** retried.
5. Circuit opens after `circuit_failures`, closes after `circuit_reset_ms` (time-injected
   clock, not `sleep`).
6. Cache: identical request twice → one provider call (counter assertion); different `state`
   → two.
7. Cache key is stable under object key reordering (`{a,b}` vs `{b,a}`).
8. `MockProvider` lets every downstream test run with no network.

## Acceptance

- [ ] zero network in the test suite
- [ ] zero hardcoded endpoints/models in `src/`
- [ ] `validate` catches every documented limit
- [ ] identical request = one call; every answer carries the real `model_version`

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
