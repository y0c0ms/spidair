#!/usr/bin/env python3
"""Refuses a session check that matches an entry by an unquoted substring.

`session_text(..).contains("engine_restart")` also matches `engine_restart_state`, which a hand-over writes before the new
engine exists: a wait for the new engine's marker ended early (the 2026-12-19 Windows CI failure, see
docs/engine/changes/2026-12-19-away-restart-stale.md). An entry is matched by its JSON form instead:
`support::session::holds_entry(&text, "engine_restart")`. The check covers the statement that reads the session text
through `session_text(` or `session_files_text(` and goes on to `.contains("<name>")` with no quote in the literal.
"""
import pathlib
import re
import sys

READER = re.compile(r"\bsession_(?:files_)?text\s*\(")
UNQUOTED = re.compile(r'\.contains\(\s*"(?!\\")')
FIX = 'fix: use support::session::holds_entry(&text, "<kind>") (a line whose type or customType is the kind)'


def violations(text):
    """Line numbers of the session reads whose statement checks an unquoted name."""
    lines = []
    for match in READER.finditer(text):
        end = min((i for i in (text.find(c, match.end()) for c in ";{}") if i >= 0), default=len(text))
        if UNQUOTED.search(text[match.end() : end]):
            lines.append(text.count("\n", 0, match.start()) + 1)
    return lines


def main(root):
    bad = []
    for path in sorted(pathlib.Path(root).rglob("*.rs")):
        text = path.read_text(encoding="utf-8")
        bad.extend(f"{path}:{line}" for line in violations(text))
    if bad:
        print("a session entry is matched by a bare substring (it also matches a longer name, e.g. engine_restart_state)")
        print(FIX)
        print("\n".join(bad))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1] if len(sys.argv) > 1 else "crates"))
