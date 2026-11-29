# WP-11b — Decision coverage: consolidation & retrieval

**Wave:** C · **Owns:** `mnemos-contradiction`, `mnemos-mitosis`, `mnemos-consolidation`, `mnemos-retrieval`, `mnemos-cli` · **Depends on:** WP-11a, WP-07

**Produces:** contradiction, mitosis, consolidation and reranking become typed decisions

**Split from WP-11.** Everything on the read/background path. Assumes WP-11a landed the
gateway wiring and the ingest call.

---

## C. Contradiction — decision first, prose second

`mnemos-contradiction`.

**Remove** the emotional-sign gate (`:44,46,132-149`). It is arbitrary: two statements with
opposite emotional tone are not thereby contradictory.

```rust
Predicate { name: "contradicts_candidate",
            instructions: "Could these two statements conflict about the same specific topic?",
            criteria: { true: "they address the same question",
                        false: "they address different aspects" } }
```

- **Keep** the embedding prefilter — a similarity cutoff is not an organisational decision,
  it is arithmetic, and it is free.
- The verified pair replaces `verify_pair`'s prompt with `Predicate { name: "contradicts" }`.
- The **explanation** stays LLM but runs **only** when `contradicts > 0.7`. That is the
  "decision decides, LLM writes" pattern applied, and it removes prose generation from the
  common case.
- `MAX_VERIFY_PAIRS_PER_SCAN = 10` (`:256`) stays as a **cost guard**, not a decision — but
  it must report how many were deferred (`contradiction.deferred`), so the number is visible
  rather than silently hidden.

## D. Mitosis — decision on clusters, LLM only for names

`mnemos-mitosis`.

- **Keep HDBSCAN.** Clustering 50 embeddings is genuinely better as math. Do not replace it.
- Replace the size/rank heuristic (`:197-209`):

```rust
Choice { name: "concept_split", instructions: "How should `parent` be organised?",
         options: { "split": "the clusters are genuinely different concepts",
                    "merge": "the clusters are one concept with noise",
                    "keep": "leave as-is for now" } }
```

The state supplies each cluster's size and 2–3 snippet previews, so the decision sees
meaning rather than counts.

- Child **names** stay LLM (`name_cluster`, `:369-405`), called only for accepted children.
  `MIN_CHILD_CONFIDENCE` becomes a fallback-only constant.

## E. Consolidation policy

`mnemos-consolidation`. Replace the six fixed thresholds (`core/config.rs:304-327`) with a
per-domain `DomainPolicy`:

```rust
Predicate { name: "memory_keep", instructions: "Is `engram` still worth keeping?" }
```

Apply it **only to the ambiguous middle** — retention between the prune and compress
thresholds. Applying it to every engram makes consolidation one API call per row. The
deterministic Ebbinghaus retention (`:29-31`) stays for clear cases.

Review the two honest defects found while writing this plan; either fix or remove them, do
not leave a flag that implies work nobody does:

- **BUG-001** — `compress_engram` only sets `compression_level = 1`; `episode_raw` is never
  rewritten (`:66-76`). Implement real summarisation behind `memory.compress`, or rename the
  field to what it does.
- **BUG-002** — `contradictions_linked` is hardcoded `0` on the non-aggressive path
  (`:133-136`). Report the real count or drop the field.

## F. Identity crystallisation

`mnemos-cli:602-617` invents `value = 0.5 + conf*0.5` and `stability = 0.6`.

```rust
Predicate { name: "identity_emit",
            instructions: "Does `concept` represent a stable trait worth codifying?" }
Score { name: "identity_stability", levels: ["weak","moderate","strong"] }
```

Only for concepts above the existing `source_count` guard — that cheap filter stays.

## G. Reranking: replace the linear model

`mnemos-retrieval`. `mnemos-reranker`'s 9-feature model (`:27-40`) is replaced by
`recall.relevance` predicates.

**Do not delete the crate in this WP.** Remove the *call*; keep the crate until WP-15 proves
the replacement on a fixture.

```rust
// in recall(), replacing self.apply_reranker(&mut results)
let qs: Vec<Question> = results.iter().enumerate().map(|(i, _)| Question::Predicate {
    name: format!("relevant_{i}"),
    instructions: format!("Does `candidate_{i}` help answer `query`?"),
    criteria: None,
}).collect();
```

Plus one `recall.answerable` predicate so abstention is a decision rather than the `0.70`
constant at `:525-531`.

Rules:

- **One call with N predicates**, never N calls.
- Keep the confidence gate first: a large top-score margin skips the API entirely (the
  API-free p50 path).
- On `Degraded`, fall back to CRR-only and set `degraded: true`. **Never fail a recall.**

## DO NOT

- Replace HDBSCAN with a decision.
- Call the gateway per row in consolidation.
- Remove the embedding prefilter in contradiction detection.
- Delete `mnemos-reranker` yet.
- Fail a recall because a provider is down.

## Tests

1. **Contradiction:** a positive/positive pair can be flagged (the sign gate is gone).
2. **Mitosis:** a 2-blob concept + `split` → 2 children; names requested **only** for
   accepted children (count LLM calls).
3. **Consolidation:** `memory.keep` is consulted only for engrams in the ambiguous band
   (count calls against a fixture with clear-cut rows).
4. **Deferred pairs** are counted and surfaced, not silently dropped.
5. **Recall:** degraded path ordering is byte-identical to today's CRR output on a fixture.
6. **Batching:** a 20-candidate recall performs exactly one gateway call.

## Acceptance

- [ ] no prompt-and-parse loop in contradiction, mitosis, consolidation
- [ ] BUG-001 and BUG-002 resolved or the fields removed
- [ ] one gateway call per recall
- [ ] degraded recall matches today's CRR ordering exactly

## Handoff note

_Not started._
