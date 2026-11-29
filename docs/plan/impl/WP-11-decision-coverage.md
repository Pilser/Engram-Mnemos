# WP-11 — Decision Coverage

**Wave:** C · **Owns:** tagger, scorer, extractor, contradiction, mitosis, retrieval, consolidation, ingestion · **Depends on:** WP-10, WP-07

**Produces:** Typed decisions replace five prompts and ten magic numbers

---

## The five LLM call sites (verified)

All of them do `prompt → parse → retry with repair hint`. That loop exists only because the
output is untyped; a typed decision removes both the loop and the parser.

| Crate | Prompt | Lines | Becomes |
|---|---|---|---|
| `emotional-tagger` | "return only a number −1..+1" | `:33-70` | `memory.valence` (score, 5 levels) |
| `importance-scorer` | "return ONLY a float 0..1" | `:36-65` | `memory.importance` (score, 4 levels) |
| `concept-extractor` | JSON `[{name, confidence}]` | `:91-110` | `concept.link` (choice) + LLM only for new names |
| `contradiction` | JSON `{contradicts, explanation}` | `:174-205` | `memory.contradicts` (predicate) |
| `mitosis` | "2-6 word name" JSON | `:376-405` | `concept.split` (choice) + LLM only for names |

## The invariant: decisions decide, LLMs write

A decision model selects/ranks/classifies among options you supply. It **cannot invent
text**. So:

- **Decision:** valence score, importance score, type, domain, which concept to link,
  contradicts yes/no, split/merge/keep.
- **LLM:** a new concept's *name*, a new child concept's *name*, a summary's *text*, an
  explanation's *text*.

If a feature needs both, run the decision first and call the LLM only for the chosen,
narrow case.

---

## A. Ingest — one call, six decisions

### `mnemos-ingestion`

`ingest_inner` (`:207-258`) currently does 4 concurrent provider calls. Replace with:

```text
1. ONE gateway call: {domain.route, memory.tier, memory.importance,
                      memory.valence, memory.dedupe, concept.link × N}
2. embed (unchanged — a vector, not a decision)
3. write the engram + links
```

Question shapes (`mnemos-decision-gateway`):

```rust
// domain.route — choice over registered, non-quarantined domains + shared
Choice { name: "domain_route", instructions: "Which domain does `text` belong to?",
         options: /* slug => description, built from the domain registry */ }

// memory.tier — choice
Choice { name: "memory_tier", instructions: "What kind of memory is `text`?",
         options: { "episodic": "an event that happened",
                    "semantic": "a fact or definition",
                    "procedural": "how to do something" } }

// memory.importance — score, 4 levels (matches the doc's trivial..critical)
Score { name: "memory_importance", instructions: "How important is `text` long-term?",
        levels: vec!["trivial","minor","important","critical"] }

// memory.valence — score, 5 levels
Score { name: "memory_valence", instructions: "What is the emotional tone of `text`?",
        levels: vec!["very negative","negative","neutral","positive","very positive"] }

// memory.dedupe — predicate per candidate (see §B)
// concept.link — choice over existing (domain,name) concepts + explicit new/none
```

**Mapping back to today's fields** (so CRR is unchanged):

- `valence_score 0..3` → `emotional_charge = -1.0 + (2.0 * score / 3.0)`, clamped.
  This preserves the `[-1,1]` range `compute_resonance` multiplies by
  (`retrieval:312`).
- `importance_score 0..3` → `importance = score / 3.0`, clamped to `[0,1]`.
- `tier` → `engram_type`.

Store the raw decision in telemetry so a threshold change can be replayed later.

### Degraded defaults (gateway unreachable)

| Decision | Default | Why |
|---|---|---|
| `domain.route` | `unsorted` | noise is worse than fragmentation |
| `memory.tier` | `episodic` | today's behaviour |
| `memory.importance` | `0.5` | neutral, matches the CLI's `medium` |
| `memory.valence` | `0.0` | neutral |
| `memory.dedupe` | `new` | never merge on a guess |
| `concept.link` | skip linking | defer to consolidation |

Record `ingest.degraded` with the failed kinds. Never fail the write.

## B. NEW: engram dedupe (highest-value addition)

**Nothing exists today** — ingest writes unconditionally (`:231-246`), so the same fact
stored 5× becomes 5 nodes.

```text
1. embed first (needed anyway)
2. vector-search Engram for the top K=5 nearest *within the resolved domain*
3. ONE call: memory.dedupe as K+1 questions:
     "same_memory_0".."same_memory_4"  (noul, one per candidate)
     plus `memory_scope` (choice: new | duplicate | update) when any noul > 0.7
4. code decides:
     max_prob > τ_dup (default 0.92) → duplicate: bump activation, link
                                       Reinforces, do NOT write a new episode
     0.7 <= p <= 0.92 → write, but link Reinforces + flag for review
     else → write new
```

Threshold rationale: the skill doc recommends 0.7/0.3 for nouls generally; dedupe is
higher-stakes (a wrong merge loses data) so a stricter upper band is justified. Keep both
values in `DomainPolicy`, not hardcoded.

> Never auto-delete on dedupe. A "duplicate" is a `Reinforces` edge plus an activation
> bump — reversible. Nothing in this path destroys text.

## C. Contradiction — decision first, prose second

`mnemos-contradiction`:

- **Remove** the emotional-sign gate (`:44,46,132-149`). It is arbitrary.

```rust
// candidate gate
Predicate { name: "contradicts_candidate",
            instructions: "Could these two statements conflict about the same specific topic?",
            criteria: { true: "they address the same question",
                        false: "they address different aspects" } }
```

- **Keep** the embedding prefilter (cheap, local, free) — it is not an organisational
  decision, it is a similarity cutoff.
- The verified pair decision replaces `verify_pair`'s prompt:
  `Predicate { name: "contradicts" }`.
- The **explanation** stays LLM, but runs only when `contradicts > 0.7`. That is the
  "decision decides, LLM writes" pattern, and it removes prose generation from the common
  case.
- `MAX_VERIFY_PAIRS_PER_SCAN = 10` (`:256`) stays as a **cost guard**, not a decision —
  but it must report how many were deferred (`contradiction.deferred`), so the number is
  visible rather than silently hidden.

## D. Mitosis — decision on clusters, LLM only for names

`mnemos-mitosis`:

- **Keep HDBSCAN.** Clustering 50 embeddings is genuinely better as math. Do not replace
  it.
- Replace the size/rank heuristic (`:197-209`) with:

```rust
Choice { name: "concept_split", instructions: "How should `parent` be organised?",
         options: { "split": "the clusters are genuinely different concepts",
                    "merge": "the clusters are one concept with noise",
                    "keep": "leave as-is for now" } }
```

The state supplies the clusters (size + 2-3 snippet previews each), so the decision sees
meaning, not just counts.

- Child **names** stay LLM (`name_cluster`, `:369-405`), called only for accepted
  children. `MIN_CHILD_CONFIDENCE` becomes a fallback-only constant.

## E. Consolidation policy

`mnemos-consolidation` — replace the 6 fixed thresholds (`core/config.rs:304-327`) with a
per-domain `DomainPolicy`:

```rust
Predicate { name: "memory_keep", instructions: "Is `engram` still worth keeping?" }
```

Applied only to the **ambiguous middle** (retention between prune and compress thresholds),
not to every engram — otherwise consolidation becomes one API call per row, which is
absurd. The deterministic Ebbinghaus retention (`:29-31`) stays for clear cases.

Also fix the two honest defects:

- **Fake compression** (`:66-76`): either implement real summarisation behind
  `memory.compress` (predicate + LLM summary, writing `episode_raw`) or rename the field to
  what it does (`compression_level` as a review marker) and stop calling it compression.
  Do not leave a flag that implies work nobody does.
- **`contradictions_linked` always `0`** (`:133-136`): report the real count or drop the
  field from the report. A metric that is always zero is worse than no metric.

## F. Identity crystallisation

`mnemos-cli:602-617` currently invents `value = 0.5 + conf*0.5` and `stability = 0.6`.

```rust
Predicate { name: "identity_emit",
            instructions: "Does `concept` represent a stable trait worth codifying?" }
Score { name: "identity_stability", levels: ["weak","moderate","strong"] }
```

Only run for concepts above the `source_count` guard (the existing cheap filter stays).

## G. Why the reranker goes away

`mnemos-reranker`'s 9-feature linear model (`:27-40`) is replaced by
`recall.relevance` predicates in `mnemos-retrieval`. Do not delete the crate in this work
order — remove the *call* first (below), keep the crate until 15 proves the replacement.

### `mnemos-retrieval`

```rust
// in recall(), replace self.apply_reranker(&mut results)
let keep = if gateway_enabled {
    let qs: Vec<Question> = results.iter().enumerate().map(|(i, r)| Question::Predicate {
        name: format!("relevant_{i}"),
        instructions: format!("Does `candidate_{i}` help answer `query`?"),
        criteria: None,
    }).collect();
    gateway.decide(DecisionRequest { kind: RecallRelevance, state, questions: qs, .. }).await
} else { /* today's path */ };
```

Plus one `recall.answerable` predicate so abstention is a decision, not a `0.70` constant
(`:525-531`).

Rules:

- **One call with N predicates**, never N calls.
- The confidence gate stays first: if the top-score margin is large, skip the API entirely
  (the API-free p50 path).
- On `Degraded`, fall back to CRR-only and set `degraded: true`. Never fail a recall.

## DO NOT

- **Do not** let a decision generate text (names, summaries, explanations).
- **Do not** make dedupe destructive.
- **Do not** replace HDBSCAN with a decision.
- **Do not** call the gateway per row in consolidation.
- **Do not** remove the embedding prefilter in contradiction detection — it is free and
  local.
- **Do not** keep an untyped prompt anywhere as a "fallback". Removing the parse-and-retry
  loops is the point.

## Tests

1. **Batching:** ingest with 3 candidate concepts performs exactly **1** gateway call
   (counting mock), carrying 6+ questions.
2. **Degraded:** gateway down → ingest succeeds with the documented defaults; recall
   returns `degraded: true` and CRR ordering.
3. **Dedupe:** the same text twice → second call creates no new Engram node and adds a
   `Reinforces` edge; a near-duplicate below threshold creates a node but is flagged.
4. **Valence mapping:** score level 0/2/4 maps to `-1.0 / 0.0 / +1.0` in `emotional_charge`.
5. **Contradiction:** sign-based gate is gone — a positive/positive pair can still be
   flagged when the predicate says so.
6. **Mitosis:** a 2-blob concept + `split` decision → 2 children, names requested **only**
   for accepted children (count LLM calls).
7. **No untyped prompts remain:** `grep -r "Return ONLY a float"` and
   `grep -r "Reply with only the number"` return nothing (CI gate).
8. **Recall:** degraded path ordering is byte-identical to today's CRR output on a fixture.

## Acceptance

- [ ] one gateway call per ingest
- [ ] no prompt-and-parse loop remains in the five crates
- [ ] dedupe is reversible (no text destroyed)
- [ ] degraded behaviour documented and asserted
- [ ] the two consolidation defects (fake compression, zero counter) are resolved or removed

## Handoff note

_Not started. Filled by the implementing agent on completion; append, do not replace._

**Landed:**
**Tests:**
**Deviations from this doc:**
**Opened:** (CR-nnn / BUG-nnn, or none)
