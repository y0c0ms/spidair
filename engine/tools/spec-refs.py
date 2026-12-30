#!/usr/bin/env python3
"""spec-refs.py: the files that the specs (docs/engine/specs/**/*.md) name on their `Source:` and `Test:` lines exist.

  spec-refs.py           every named file exists (exit 1 and the list when not); lines past a file's end and tests that are gone are warnings
  spec-refs.py --fix     follows files that were renamed since origin/main (or $SPEC_BASE), and tests that moved to another file. What named a deleted file
                         loses the reference; a requirement with no code left stays, is marked `Source: gone` and is printed: a file that was split is a
                         deleted one to git, and its behaviour is still there. Then checks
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
        if not label or row.startswith(("Test: as the reader put it", "Source: gone")):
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


def find_test(root, name):
    """`file:line` of a test that is now in one other file; None when it is in none or in several."""
    pattern = rf"(fn|def) {re.escape(name)}\b|\b(it|test)\([\"'`]{re.escape(name)}[\"'`]"
    found = subprocess.run(["git", "-C", str(root), "grep", "-nE", pattern, "--", "*.rs", "*.py", "*.mjs", "*.ts"], capture_output=True, text=True).stdout.splitlines()
    return ":".join(found[0].split(":")[:2]) if len(found) == 1 else None


def fix(root, moved, gone=frozenset()):
    """Follows the moves in all specs; returns (how many specs changed, the requirements whose code is gone)."""
    changed, lost = 0, []
    for spec in sorted((root / SPECS).glob("**/*.md")):
        text, title, rows = spec.read_text(), "", []
        for row in text.split("\n"):
            title = row.removeprefix("### Requirement: ") if row.startswith("### Requirement: ") else title
            if re.match(r"(Source|Test): ", row):
                row = REF.sub(lambda m: m[0].replace(m["path"], moved.get(m["path"], m["path"])), row)
                named = [(path, test) for _, path, _, test in references(row) if path in gone]
                if named:
                    left = without(row, gone)
                    if row.startswith("Source"):
                        if left is None:
                            lost.append(f"{spec.parent.name}: {title}")
                        row = left or f"Source: gone (was {row.removeprefix('Source: ')})"
                    else:
                        found = [f"`{test}` ({at})" for _, test in named if test and (at := find_test(root, test))]
                        row = ", ".join([left or "Test:"] + found).replace("Test:, ", "Test: ") if left or found else "Test: no test (it was deleted)"
            rows.append(row)
        new = "\n".join(rows)
        if new != text:
            spec.write_text(new)
            changed += 1
    return changed, lost


def main(argv):
    if not (ROOT / SPECS).is_dir():
        return 0
    if "--fix" in argv:
        changed, lost = fix(ROOT, *moves(ROOT, os.environ.get("SPEC_BASE", "origin/main")))
        print(f"{changed} specs changed")
        for requirement in lost:
            print(f"  its code is gone, name the new place or take it out: {requirement}")
    errors, warnings = check()
    if warnings:
        print(f"specs: {len(warnings)} references are out of date (a line past the end, or a test that is gone), for example:")
        print("\n".join("  " + w for w in warnings[:5]))
    if errors:
        print(f"specs: {len(errors)} references to files that do not exist:")
        print("\n".join("  " + e for e in errors[:40]))
        print("`python3 engine/tools/spec-refs.py --fix` follows renamed files and marks what lost its code.")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
