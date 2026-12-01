#!/usr/bin/env python3
"""Is the compressed importance scale the *prompt* or the model?

Holds the model and the questions fixed and varies only how the score rubric is
worded, then measures the spread over the same labelled texts. If the spread
widens, the prompt was the cause.

The vendor spec says `criteria` is "ordered descriptions of the score levels.
Each description's position determines its score, starting at zero" — i.e. the
entries are supposed to be *descriptions*, and ours are bare single words.
"""

from __future__ import annotations

import json
import os
import statistics
import sys
import time
import urllib.request

INSTRUCTIONS = "How important is `text` long-term?"

# The same texts at every variant, with the level each *should* land on
# (0 trivial .. 3 critical) so spread and ordering can both be scored.
TEXTS: tuple[tuple[str, int], ...] = (
    ("The quick brown fox jumps over the lazy dog.", 0),
    ("Water boils at 100 degrees Celsius at sea level.", 0),
    ("A hectare is ten thousand square metres.", 1),
    ("PostgreSQL uses MVCC to avoid read locks.", 1),
    ("The API key is rotated every ninety days.", 1),
    ("Our team meeting moved to Thursday.", 1),
    ("If the disk is full, delete the oldest telemetry files first.", 2),
    ("To deploy: run cargo build, then push to main and wait for CI.", 2),
    ("Do not run the migration during business hours.", 3),
    ("I am furious that the migration dropped the production table.", 3),
)

VARIANTS: dict[str, list[str]] = {
    # What we ship today: bare level names.
    "bare words": ["trivial", "minor", "important", "critical"],
    # Descriptions, as the spec asks for.
    "descriptions": [
        "forgotten without loss: filler or noise",
        "useful background but interchangeable",
        "should be consulted when making decisions about this work",
        "must not be lost: outages, destructive actions, hard rules",
    ],
    # Consequences: what happens if the memory is missing.
    "consequences": [
        "no consequence if forgotten",
        "minor rework if forgotten",
        "wrong decision or wasted hours if forgotten",
        "data loss, outage or security incident if forgotten",
    ],
    # Anchored with explicit examples, so "critical" has a referent.
    "anchored examples": [
        "a definition or trivia, e.g. a hectare is ten thousand square metres",
        "a routine fact, e.g. the build takes four minutes",
        "an operational fact that changes decisions, e.g. the api key rotates every 90 days",
        "a production incident or destructive action, e.g. the migration dropped the table",
    ],
}


def ask(endpoint: str, key: str, model: str, text: str, criteria: list[str]) -> float | None:
    body = {
        "model": model,
        "state": {"text": text},
        "questions": {
            "memory_importance": {
                "type": "score",
                "instructions": INSTRUCTIONS,
                "criteria": criteria,
            }
        },
    }
    for attempt in range(4):
        try:
            request = urllib.request.Request(
                endpoint,
                data=json.dumps(body).encode(),
                headers={
                    "Content-Type": "application/json",
                    "Authorization": f"Bearer {key}",
                },
            )
            with urllib.request.urlopen(request, timeout=120) as response:
                return json.load(response)["answers"]["memory_importance"]["score"]
        except Exception:  # noqa: BLE001 - the endpoint resets under load
            if attempt == 3:
                return None
            time.sleep(2 * (attempt + 1))
    return None


def main() -> int:
    endpoint = os.environ.get("DECISION_ENDPOINT", "https://api.inceptionlabs.ai/v1/decisions")
    model = os.environ.get("MNEMOS_DECISION_MODEL", "mercury-decide")
    key = os.environ.get("MNEMOS_DECISION_API_KEY", "")
    if not key:
        print("MNEMOS_DECISION_API_KEY is required", file=sys.stderr)
        return 2

    results: dict[str, list[tuple[int, float | None]]] = {}
    for name, criteria in VARIANTS.items():
        rows = []
        for text, expected_level in TEXTS:
            rows.append((expected_level, ask(endpoint, key, model, text, criteria)))
        results[name] = rows
        got = [score for _, score in rows if score is not None]
        spread = max(got) - min(got) if got else 0.0
        mean = statistics.mean(got) if got else 0.0
        print(f"{name:20} n={len(got):2}  range={min(got):.2f}..{max(got):.2f}  "
              f"spread={spread:.2f}  mean={mean:.2f}  max={max(got):.2f}")

    # The property that matters in production: does a critical memory outrank a
    # trivial one? Spearman-free check -- count of correctly ordered pairs.
    print("\nordering (does a higher-stakes memory always score higher?):")
    for name, rows in results.items():
        pairs = total = 0
        for i, (level_i, score_i) in enumerate(rows):
            for level_j, score_j in rows[i + 1:]:
                if score_i is None or score_j is None:
                    continue
                if level_i == level_j:
                    continue
                total += 1
                if (level_i > level_j) == (score_i > score_j):
                    pairs += 1
        pct = 100.0 * pairs / total if total else 0.0
        print(f"  {name:20} {pairs}/{total} ordered correctly ({pct:.0f}%)")

    print("\nper-text (0..3 expected -> score per variant):")
    header = "  ".join(f"{name[:14]:>14}" for name in VARIANTS)
    print(f"  {'text':46} {header}")
    for index, (text, expected) in enumerate(TEXTS):
        cells = "  ".join(
            f"{('%.2f' % results[name][index][1]) if results[name][index][1] is not None else 'fail':>14}"
            for name in VARIANTS
        )
        print(f"  {text[:44]:46} {cells}   expected {expected}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
