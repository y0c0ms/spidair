#!/usr/bin/env python3
"""spec-refs.py: the files that the specs (docs/engine/specs/**/*.md) name on their `Source:` and `Test:` lines exist.

  spec-refs.py           every named file exists (exit 1 and the list when not); lines past a file's end and tests that are gone are warnings
  spec-refs.py --fix     follows files that were renamed since origin/main (or $SPEC_BASE) and takes out what named a file that was deleted since then: the
                         reference, or the whole requirement when none of its code is left; then checks
Not in the public copy of the repo: without docs/engine/specs there is nothing to check."""
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPECS = "docs/engine/specs"
REF = re.compile(r"(?:`(?P<test>[^`]+)` \()?(?P<path>[\w.@{}-]+(?:/[\w.@{}-]+)+\.\w+)(?::(?P<line>\d+)(?:-(?P<end>\d+))?)?")


def references(text):
    """(line number, path, last line named or 0, test name or None) of each file on a Source or Test line."""
    for number, row in enumerate(text.splitlines(), 1):
        label = re.match(r"(Source|Test): ", row)
        if not label or row.startswith("Test: as the reader put it"):
            continue
        for m in REF.finditer(row):
            yield number, m["path"], int(m["end"] or m["line"] or 0), m["test"]


def check(root=ROOT):
    """(errors, warnings) of all specs under `root`."""
    errors, warnings, texts = [], [], {}
    for spec in sorted((root / SPECS).glob("**/*.md")):
        where = spec.relative_to(root / SPECS)
        for number, path, last, test in references(spec.read_text()):
            if path not in texts:
                file = root / path
                texts[path] = file.read_text(errors="replace") if file.is_file() else None
            text = texts[path]
            if text is None:
                errors.append(f"{where}:{number}: {path} does not exist")
            elif last > text.count("\n") + 1:
                warnings.append(f"{where}:{number}: {path} has no line {last}")
            elif test and test not in text:
                warnings.append(f"{where}:{number}: no test `{test}` in {path}")
    return errors, warnings


def moves(root, base):
    """(old name -> new name, deleted names) since `base`."""
    out = subprocess.run(["git", "-C", str(root), "diff", "--name-status", "-M", "--diff-filter=RD", base], capture_output=True, text=True, check=True).stdout
    rows = [row.split("\t") for row in out.splitlines()]
    return {r[1]: r[2] for r in rows if r[0].startswith("R")}, {r[1] for r in rows if r[0] == "D"}


def without(row, gone):
    """A Source or Test line without the references to the files in `gone`; None when nothing is left of it."""
    label, rest = row.split(": ", 1)
    keep = [part for part in re.split(r"[,;] (?=`|[\w.@{}-]+/)", rest) if not ((m := REF.search(part)) and m["path"] in gone)]
    return f"{label}: {', '.join(keep)}" if keep else None


def fix(root, moved, gone=frozenset()):
    """Follows the moves in all specs; returns how many specs changed."""
    changed = 0
    for spec in (root / SPECS).glob("**/*.md"):
        text = spec.read_text()
        out = []
        for part in re.split(r"(?m)^(?=### Requirement: |## )", text):
            rows, dead = [], False
            for row in part.split("\n"):
                if re.match(r"(Source|Test): ", row):
                    row = REF.sub(lambda m: m[0].replace(m["path"], moved.get(m["path"], m["path"])), row)
                    if any(path in gone for _, path, _, _ in references(row)):
                        left = without(row, gone)
                        dead |= left is None and row.startswith("Source")
                        row = left or "Test: no test (it was deleted)"
                rows.append(row)
            if not dead:
                out.append("\n".join(rows))
        new = "".join(out)
        if new != text:
            spec.write_text(new)
            changed += 1
    return changed


def main(argv):
    if not (ROOT / SPECS).is_dir():
        return 0
    if "--fix" in argv:
        print(f"{fix(ROOT, *moves(ROOT, os.environ.get('SPEC_BASE', 'origin/main')))} specs changed")
    errors, warnings = check()
    if warnings:
        print(f"specs: {len(warnings)} references are out of date (a line past the end, or a test that is gone), for example:")
        print("\n".join("  " + w for w in warnings[:5]))
    if errors:
        print(f"specs: {len(errors)} references to files that do not exist:")
        print("\n".join("  " + e for e in errors[:40]))
        print("`python3 engine/tools/spec-refs.py --fix` follows renamed files and takes out what named a deleted one.")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
