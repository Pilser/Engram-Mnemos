# WP-11a — Decision coverage: ingest side

**Wave:** C · **Owns:** `mnemos-emotional-tagger`, `mnemos-importance-scorer`, `mnemos-concept-extractor`, `mnemos-ingestion` · **Depends on:** WP-10, WP-07

**Produces:** ingest becomes one decision call; dedupe lands; the three prompt-and-parse
loops disappear

**Split from WP-11.** WP-11 covered all eight crates and is the largest behavioural change in
the plan. This half is everything on the write path. WP-11b is consolidation and retrieval.

---

## The five LLM call sites (verified)

All do `prompt → parse → retry with a repair hint`. That loop exists only because the output
is untyped.

| Crate | Prompt | Lines | Becomes |
|---|---|---|---|
| `emotional-tagger` | "return only a number −1..+1" | `:33-70` | `memory.valence` (score) |
| `importance-scorer` | "return ONLY a float 0..1" | `:36-65` | `memory.importance` (score) |
| `concept-extractor` | JSON `[{name, confidence}]` | `:91-110` | `concept.link` (choice) |

The other two (`contradiction`, `mitosis`) are WP-11b.

## The invariant: decisions decide, LLMs write

A decision model selects/ranks/classifies among options you supply. It **cannot invent
text**. So a new concept *name* still comes from an LLM; *which* concept to link does not.

## A. Ingest — one call, five decisions

`ingest_inner` (`:207-258`) currently does four concurrent provider calls. Replace with:

```text
1. ONE gateway call: {domain.route, memory.tier, memory.importance,
                      memory.valence, memory.dedupe, concept.link × N}
2. embed (unchanged — a vector, not a decision)
3. write the engram + links
```

Question shapes:

```rust
Choice { name: "domain_route", instructions: "Which domain does `text` belong to?",
         options: /* slug => description, from the domain registry */ }

Choice { name: "memory_tier", instructions: "What kind of memory is `text`?",
         options: { "episodic": "an event that happened",
                    "semantic": "a fact or definition",
                    "procedural": "how to do something" } }

Score  { name: "memory_importance", instructions: "How important is `text` long-term?",
         levels: vec!["trivial","minor","important","critical"] }

Score  { name: "memory_valence", instructions: "What is the emotional tone of `text`?",
         levels: vec!["very negative","negative","neutral","positive","very positive"] }
```

**Mapping back to today's fields** so CRR is unchanged:

- valence `0..3` → `emotional_charge = -1.0 + (2.0 * score / 3.0)`, clamped to `[-1,1]`
  (this is the range `compute_resonance` multiplies by, `retrieval:312`).
- importance `0..3` → `importance = score / 3.0` in `[0,1]`.
- `tier` → `engram_type`.

### Degraded defaults (gateway unreachable)

| Decision | Default | Why |
|---|---|---|
| `domain.route` | `unsorted` | noise is worse than fragmentation |
| `memory.tier` | `episodic` | today's behaviour |
| `memory.importance` | `0.5` | neutral, matches the CLI's `medium` |
| `memory.valence` | `0.0` | neutral |
| `memory.dedupe` | `new` | never merge on a guess |
| `concept.link` | skip | defer to consolidation |

Record `ingest.degraded` with the failed kinds. **Never fail the write.**

## B. NEW: engram dedupe (the highest-value addition)

**Nothing exists today** — ingest writes unconditionally (`:231-246`), so the same fact
stored five times becomes five nodes.

```text
1. embed first (needed anyway)
2. vector-search Engram for the top K=5 nearest WITHIN the resolved domain
3. ONE call: memory.dedupe as K noul questions (one per candidate)
4. code decides:
     max_prob > 0.92            -> duplicate: bump activation, write Reinforces,
                                   do NOT create a new episode
     0.7 <= p <= 0.92           -> write, link Reinforces, flag for review
     else                       -> write new
```

Thresholds live in `DomainPolicy`, not in code. 0.92 is stricter than the skill doc's generic
0.7 guidance because a wrong merge loses data; a wrong "new" merely duplicates.

**Never auto-delete on dedupe.** A duplicate is a `Reinforces` edge plus an activation bump.
Nothing in this path destroys text.

## C. Remove the prompt loops

Delete the retry-with-repair blocks in the three crates. Their traits stay (they are the
seam); the implementations call the gateway.

`MAX_CONCEPTS_PER_MEMORY = 10` stays as a cost cap, but note the gateway's hard limit:
`choice.criteria` allows at most **255** options, so `concept.link` needs pre-filtering if a
domain has more candidate concepts than that. Pre-filter by embedding similarity, not by
truncation.

## DO NOT

- Let a decision generate text (a concept *name*).
- Make dedupe destructive.
- Call the gateway once per concept — it is one call with N questions.
- Keep an untyped prompt "as a fallback". Removing those loops is the point.
- Touch consolidation or retrieval — that is WP-11b.

## Tests

1. **Batching:** ingest with 3 candidate concepts → exactly **1** gateway call carrying ≥6
   questions (counting mock).
2. **Degraded:** gateway down → ingest succeeds with the documented defaults.
3. **Dedupe:** same text twice → no new Engram node, one `Reinforces` edge, original
   `episode_raw` unchanged.
4. **Near-duplicate below threshold** → node created and flagged.
5. **Valence mapping:** levels 0/2/4 → `-1.0 / 0.0 / +1.0` in `emotional_charge`.
6. **No untyped prompts remain:** `grep -r "Return ONLY a float"` and
   `grep -r "Reply with only the number"` over `crates/` return nothing.

## Acceptance

- [ ] one gateway call per ingest
- [ ] no prompt-and-parse loop in the three crates
- [ ] dedupe reversible (no text destroyed)
- [ ] degraded behaviour documented and asserted

## Handoff note

_Not started._
