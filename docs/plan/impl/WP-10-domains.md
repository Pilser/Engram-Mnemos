# WP-10 — Domains

**Wave:** C · **Owns:** `mnemos-core`, `mnemos-ingestion`, `mnemos-retrieval`, `mnemos-consolidation`, `mnemos-cli` · **Depends on:** WP-07

**Produces:** `(domain, name)` concept identity; scoped recall; reward isolation

---

## Why after WP-07

Domain routing *is* a decision (`domain.route`). Building this with a hardcoded rule means
writing the routing twice. If 08 is not ready, ship the **schema and recall isolation**
(§A, §C) and leave `route` as an explicit `--domain`-or-`shared` stub, clearly marked — but
do not invent a heuristic router that 08 will replace.

---

## A. Schema and uniqueness

### `mnemos-ingestion`

`get_concept_by_name` (`:424-434`) becomes domain-scoped. The predicate must include the
domain or two domains collapse into one concept — the exact bug this work order exists to
fix.

```rust
#[query]
fn get_concept_by_domain_and_name(domain: String, name: String) {
    read_batch()
        .var_as(
            "concept",
            g().n_with_label_where(
                    "Concept",
                    Predicate::and(vec![
                        Predicate::eq("domain", domain),
                        Predicate::eq("name", name),
                    ]),
                )
                .limit(1_i64)
                .value_map(Some(vec!["$id", "name", "domain", "source_count"])),
        )
        .returning(["concept"])
}
```

`create_concept` (`:393-414`) gains `domain`. `get_or_create_concept` (`:266-299`) takes
the resolved domain and calls the scoped lookup.

> **There is no global concept namespace anymore.** Any code path that looks a concept up
> by name alone is a bug after this change. Grep for `get_concept_by_name` and audit each
> call site before merging — this is the highest-risk mechanical change in the whole plan.

## B. Reserved domains

```rust
// mnemos-core (already added in WP-01)
pub const DOMAIN_SHARED: &str = "shared";
pub const DOMAIN_UNSORTED: &str = "unsorted";
```

- `shared` — genuinely cross-domain content. Participates in recall by default (with a
  reduced weight, per the open question's recommendation).
- `unsorted` — quarantine. **Excluded** from default recall and `find`.

## C. Recall isolation

### `mnemos-retrieval`

`recall` (`:916`) gains a scope:

```rust
pub struct RecallScope {
    /// Empty = no explicit request (calibrated multi-domain path).
    pub domains: Vec<String>,
    pub cross_domain: bool,
    /// Include reserved `shared` (default true).
    pub include_shared: bool,
}

pub async fn recall_scoped(&mut self, query: &str, limit: usize, scope: &RecallScope)
    -> Result<Vec<ResonanceResult>>;
```

Enforcement point — **before scoring, not after truncation**:

```rust
fn in_scope(candidate_domain: Option<&str>, scope: &RecallScope) -> bool {
    let d = candidate_domain.unwrap_or(mnemos_core::DOMAIN_SHARED);
    if scope.cross_domain { return true; }                 // explicit bridge
    if scope.domains.iter().any(|s| s == d) { return true; }
    if scope.include_shared && d == mnemos_core::DOMAIN_SHARED { return true; }
    false
}
```

Applied to the candidate set returned by `search_engrams_full` **before**
`compute_resonance_with_alignment`. Filtering after truncation would silently return fewer
than `limit` results whenever a foreign domain dominated the top-k — a bug that looks like
"no results" and is very hard to diagnose.

> Better long term: push the filter into the query with a `source` predicate. Do that in 10
> when `Engram.domain` has an equality index. Until then, over-fetch (`limit * 4`) and
> filter, and record `recall.oversample` telemetry so the cost is visible.

## D. Reward isolation

`compute_resonance_with_alignment` (`:290-356`) currently gates reward on
`reward_context` cosine only. Add the domain hard stop:

```rust
// Neutral factor when the reward was learned in a different domain.
let same_domain = match (c.domain.as_deref(), recall_domain) {
    (Some(cd), Some(rd)) => cd == rd || cd == mnemos_core::DOMAIN_SHARED || rd == mnemos_core::DOMAIN_SHARED,
    _ => true,   // legacy rows: keep today's behaviour
};
let gate = if same_domain { reward_context_gate(query_embedding, &c.reward_context) } else { 0.0 };
```

A negative reward in `medicine` then cannot bury a memory in `cooking`.

## E. CLI

```sh
engram domain add <slug> --description "..." [--parent slug]
engram domain list [--quarantined]
engram domain review [--limit N]
engram domain promote <engram_id> --to <slug>
engram ingest "..." --domain <slug>
engram recall "..." --domain <slug>[,<slug>...] [--cross-domain]
```

`domain review` prints `{engram_id, best_guess, confidence, preview}` for everything in
`unsorted`. Promotion moves the node **and its edges** atomically — a node in `medicine`
with edges still tagged `unsorted` recreates the leakage this work order removes.

## F. Consolidation scoping

`mnemos-consolidation` sweeps per domain: `run_decay(domain)`, contradiction detection
**within one domain only**. Cross-domain differences are different frames, not
contradictions.

## DO NOT

- **Do not** keep a name-only concept lookup anywhere.
- **Do not** filter domains after truncation.
- **Do not** auto-merge concepts across domains. `SameAs` is a consolidation decision.
- **Do not** include `unsorted` in default recall.
- **Do not** block ingest when routing is uncertain — write to `unsorted`.

## Tests

1. Two domains, a concept named `Python` in each → **two** nodes, not one.
2. Seeded two-domain fixture → **zero** cross-domain leakage at any `limit`
   (this is the headline metric; assert on every returned row).
3. `cross_domain: true` returns both and tags each result's domain.
4. Negative reward in domain A leaves domain B's ranking **byte-identical**.
5. `unsorted` excluded by default; included with an explicit `--domain unsorted`.
6. Promotion moves node + all incident edges (assert edge count before/after).
7. `shared` participates by default and is tagged in results.
8. Legacy rows with no `domain` behave exactly as before this work order.

## Acceptance

- [ ] leakage rate 0 on the fixture
- [ ] `Python` twice, no merge
- [ ] reward isolation proven by a ranking diff
- [ ] no name-only concept lookup remains (`grep` gate in CI)

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
