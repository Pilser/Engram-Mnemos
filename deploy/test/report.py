"""Tiny assertion reporter.

One line per check, a count at the end, and an exit code. Deliberately not a
test framework: this runs against a live daemon and the operator reads the
output, so a failed assertion must say what was expected and what arrived.
"""

from __future__ import annotations

import json
from typing import Any


class Report:
    """Collects pass/fail lines and prints them as they happen."""

    def __init__(self) -> None:
        self.failures = 0
        self.checks = 0

    def section(self, title: str) -> None:
        print(f"\n{title}")

    def ok(self, label: str, detail: str = "") -> None:
        self.checks += 1
        suffix = f"  {detail}" if detail else ""
        print(f"  [ok  ] {label}{suffix}")

    def fail(self, label: str, detail: str = "") -> None:
        self.checks += 1
        self.failures += 1
        suffix = f"  {detail}" if detail else ""
        print(f"  [FAIL] {label}{suffix}")

    def info(self, label: str, detail: str = "") -> None:
        suffix = f"  {detail}" if detail else ""
        print(f"  [info] {label}{suffix}")

    def skip(self, label: str, reason: str) -> None:
        print(f"  [skip] {label}  {reason}")

    def check(self, label: str, condition: bool, detail: str = "") -> bool:
        if condition:
            self.ok(label, detail)
        else:
            self.fail(label, detail)
        return condition

    def response(self, label: str, status: int, body: Any) -> bool:
        """Pass when the HTTP status is not an error and `ok` is not false."""
        ok = status < 400 and not (isinstance(body, dict) and body.get("ok") is False)
        detail = f"HTTP {status} {clip(body)}"
        if ok:
            self.ok(label, detail)
        else:
            self.fail(label, detail)
        return ok

    def summary(self) -> int:
        print()
        if self.failures:
            print(f"{self.failures} of {self.checks} checks failed")
            return 1
        print(f"all {self.checks} checks passed")
        return 0


def clip(value: Any, limit: int = 200) -> str:
    """One line, bounded, so a huge payload cannot flood the terminal."""
    if isinstance(value, str):
        text = value
    else:
        try:
            text = json.dumps(value)
        except (TypeError, ValueError):
            text = repr(value)
    text = text.replace("\n", " ")
    return text if len(text) <= limit else text[:limit] + "…"


def pick_engram_id(body: Any) -> int | None:
    """Pull an engram id from an ingest reply regardless of nesting shape."""
    if not isinstance(body, dict):
        return None
    data = body.get("data", body)
    if isinstance(data, dict):
        for key in ("engram_id", "$id", "id"):
            value = data.get(key)
            if isinstance(value, int):
                return value
        # `$id` may arrive as a string on some routes.
        for key in ("engram_id", "$id", "id"):
            value = data.get(key)
            if isinstance(value, str) and value.isdigit():
                return int(value)
    if isinstance(data, int):
        return data
    return None


def unwrap(body: Any) -> Any:
    """`/cli` wraps payloads as `{ok, data}`; `/status` and friends do not."""
    if isinstance(body, dict) and "data" in body:
        return body["data"]
    return body
