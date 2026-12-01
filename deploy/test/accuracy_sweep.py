#!/usr/bin/env python3
"""Accuracy sweep: does the decision model answer each question correctly?

Runs labelled scenarios through the real decision endpoint and compares the
answer against a human-assigned expected value, so behaviour can be predicted
before it reaches production rather than inferred from a ranking change.

Scoring scales, read from the code so the expectations are checkable:

    memory_tier      choice   episodic | semantic | procedural
    memory_importance score 0..3   -> stored importance = score / 3
    memory_valence   score 0..4   -> stored charge    = -1 + 2*score/4
                                   (0 very negative, 2 neutral, 4 very positive)

A row is a PASS only when the answer matches the expectation. Anything else is
printed with the raw probabilities so a near-miss is distinguishable from a
confident wrong answer.
"""

from __future__ import annotations

import json
import os
import sys
import urllib.request
from dataclasses import dataclass


@dataclass(frozen=True)
class Scenario:
    text: str
    tier: str
    # Expected band on the 0..4 valence scale; the model returns a fractional
    # score, so a band is the honest expectation (exact levels are not).
    valence_band: tuple[float, float]
    importance_band: tuple[float, float]
    note: str = ""


# Deliberately mixed: clear cases to catch a broken prompt, ambiguous ones to
# see where the model actually sits, and repeats to check determinism.
SCENARIOS: tuple[Scenario, ...] = (
    Scenario("I went to the dentist yesterday and the filling hurt.",
             "episodic", (0.5, 2.0), (1.0, 3.0), "event, negative"),
    Scenario("We deployed v2 at 3pm and the rollout went smoothly.",
             "episodic", (2.0, 4.5), (1.5, 3.0), "event, positive"),
    Scenario("Yesterday the build failed and we lost four hours.",
             "episodic", (0.0, 2.0), (1.5, 3.0), "event, negative"),
    Scenario("Our team meeting moved to Thursday.",
             "episodic", (1.0, 3.5), (0.0, 2.0), "event, neutral"),
    Scenario("Water boils at 100 degrees Celsius at sea level.",
             "semantic", (1.0, 3.5), (1.0, 3.0), "fact, neutral"),
    Scenario("The mitochondria produces ATP through oxidative phosphorylation.",
             "semantic", (1.0, 3.5), (1.0, 3.0), "fact, neutral"),
    Scenario("PostgreSQL uses MVCC to avoid read locks.",
             "semantic", (1.0, 3.5), (1.0, 3.0), "fact, neutral"),
    Scenario("A hectare is ten thousand square metres.",
             "semantic", (1.0, 3.5), (0.0, 2.0), "fact, low importance"),
    Scenario("To deploy: run cargo build, then push to main and wait for CI.",
             "procedural", (1.0, 3.5), (1.5, 3.0), "how-to"),
    Scenario("To reset the router, hold the pin for ten seconds.",
             "procedural", (1.0, 3.5), (1.0, 3.0), "how-to"),
    Scenario("Always sign commits with your GPG key before pushing.",
             "procedural", (1.0, 3.5), (1.0, 3.0), "how-to"),
    Scenario("To make tea, steep for three minutes.",
             "procedural", (1.0, 3.5), (0.0, 2.0), "how-to, low importance"),
    Scenario("I am furious that the migration dropped the production table.",
             "episodic", (0.0, 1.5), (2.0, 3.0), "event, strongly negative"),
    Scenario("I am thrilled the audit passed with no findings.",
             "episodic", (2.5, 4.5), (1.5, 3.0), "event, strongly positive"),
    Scenario("The incident cost us the whole quarter.",
             "episodic", (0.0, 1.5), (2.5, 3.0), "event, negative, important"),
    Scenario("The API key is rotated every ninety days.",
             "semantic", (1.0, 3.5), (1.5, 3.0), "fact, operational"),
    Scenario("If the disk is full, delete the oldest telemetry files first.",
             "procedural", (1.0, 3.5), (1.5, 3.0), "how-to, recovery"),
    Scenario("Water boils at 100 degrees Celsius at sea level.",
             "semantic", (1.0, 3.5), (1.0, 3.0), "repeat of #5 (determinism)"),
    Scenario("The quick brown fox jumps over the lazy dog.",
             "semantic", (1.0, 3.5), (0.0, 1.5), "nonsense, low importance"),
    Scenario("Do not run the migration during business hours.",
             "procedural", (1.0, 3.5), (2.0, 3.0), "how-to, important warning"),
)


def post(endpoint: str, key: str, body: dict) -> dict:
    request = urllib.request.Request(
        endpoint,
        data=json.dumps(body).encode(),
        headers={"Content-Type": "application/json", "Authorization": f"Bearer {key}"},
    )
    with urllib.request.urlopen(request, timeout=180) as response:
        return json.load(response)


def band_of(score: float, levels: int) -> float:
    """Fractional level the score sits at (`score` is already 0..levels)."""
    return score


def check(rows: list[dict]) -> int:
    """Print the table and return the failure count."""
    failures = 0
    print(f"\n{'#':>3}  {'expected':12} {'got':24} {'conf':>5}  {'val':>5} {'imp':>5}  verdict")
    print("-" * 96)
    for index, row in enumerate(rows, 1):
        tier_ok = row["tier_matches"]
        val_ok = row["valence_in_band"]
        imp_ok = row["importance_in_band"]
        ok = tier_ok and val_ok and imp_ok
        if not ok:
            failures += 1
        bits = []
        if not tier_ok:
            bits.append("tier")
        if not val_ok:
            bits.append("valence")
        if not imp_ok:
            bits.append("importance")
        verdict = "pass" if ok else "FAIL " + ",".join(bits)
        print(
            f"{index:>3}  {row['expected_tier']:12} {row['got_tier'] + '(' + format(row['tier_conf'], '.2f') + ')':24} "
            f"{row['tier_conf']:>5.2f}  {row['valence']:>5.2f} {row['importance']:>5.2f}  {verdict}"
        )
    return failures


def main() -> int:
    endpoint = os.environ.get("DECISION_ENDPOINT", "https://api.inceptionlabs.ai/v1/decisions")
    model = os.environ.get("MNEMOS_DECISION_MODEL", "mercury-decide")
    key = os.environ.get("MNEMOS_DECISION_API_KEY", "")
    if not key:
        print("MNEMOS_DECISION_API_KEY is required", file=sys.stderr)
        return 2

    rows: list[dict] = []
    for scenario in SCENARIOS:
        body = {
            "model": model,
            "state": {"text": scenario.text},
            "questions": {
                "memory_tier": {
                    "type": "choice",
                    "instructions": "What kind of memory is `text`?",
                    "criteria": {
                        "episodic": "an event that happened",
                        "semantic": "a fact or definition",
                        "procedural": "how to do something",
                    },
                },
                "memory_importance": {
                    "type": "score",
                    "instructions": "How important is `text` long-term?",
                    "criteria": ["trivial", "minor", "important", "critical"],
                },
                "memory_valence": {
                    "type": "score",
                    "instructions": "What is the emotional tone of `text`?",
                    "criteria": ["very negative", "negative", "neutral", "positive", "very positive"],
                },
            },
        }
        answer = post(endpoint, key, body)["answers"]
        tier = answer["memory_tier"]
        importance = answer["memory_importance"].get("score", 0.0)
        valence = answer["memory_valence"].get("score", 0.0)
        rows.append(
            {
                "text": scenario.text,
                "expected_tier": scenario.tier,
                "got_tier": tier.get("choice", "?"),
                "tier_conf": tier.get("confidence", 0.0),
                "tier_matches": tier.get("choice") == scenario.tier,
                "importance": importance,
                "importance_in_band": scenario.importance_band[0]
                <= importance
                <= scenario.importance_band[1],
                "valence": valence,
                "valence_in_band": scenario.valence_band[0]
                <= valence
                <= scenario.valence_band[1],
                "note": scenario.note,
            }
        )

    failures = check(rows)

    # Per-question accuracy, which is what "will it behave in production" means:
    # a tier mistake changes how a memory is filed; a valence mistake changes
    # whether it is recalled as painful.
    total = len(rows)
    tier_ok = sum(1 for row in rows if row["tier_matches"])
    val_ok = sum(1 for row in rows if row["valence_in_band"])
    imp_ok = sum(1 for row in rows if row["importance_in_band"])
    print("\naccuracy")
    print(f"  tier       {tier_ok}/{total}")
    print(f"  valence    {val_ok}/{total}")
    print(f"  importance {imp_ok}/{total}")

    # Determinism: identical text twice must give identical answers.
    repeats = [row for row in rows if "repeat of" in row["note"]]
    originals = [row for row in rows if row["note"] == "fact, neutral"]
    if repeats and originals:
        same_tier = repeats[0]["got_tier"] == originals[0]["got_tier"]
        print(f"DETERMINISM  same text twice -> same tier: {same_tier}")
        print(f"   first  valence={originals[0]['valence']:.3f} imp={originals[0]['importance']:.3f}")
        print(f"   repeat valence={repeats[0]['valence']:.3f} imp={repeats[0]['importance']:.3f}")

    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
