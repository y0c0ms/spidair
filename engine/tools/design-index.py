#!/usr/bin/env python3
"""The Design index of DECISIONS.md: one row per feature, the operator's intent and the design doc that defines it.

  design-index.py lint                      every row has its six cells, its design doc exists, and each code path exists
  design-index.py check-record RECORD FILE...
                                            a change record for the changed FILEs (repo-relative): each feature the files
                                            touch must have its design doc cited in the record, and a record that says
                                            `Contradicts: <feature>` needs an entry under "### Approvals" that names the
                                            record's file name (the operator's approval)

The row's code column lists path prefixes (files or directories, comma-separated, backticked): a changed file that starts
with one of them touches that feature.
"""
import argparse
import re
import sys
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parents[1]
DECISIONS = ROOT / "DECISIONS.md"
SECTION = "## Design index"
COLUMNS = ["feature", "what we want", "design doc", "code", "status", "must not change without operator approval"]
CONTRADICTS = re.compile(r"^Contradicts:\s*(.+?)\s*$", re.MULTILINE)


class Row:
    def __init__(self, cells):
        self.feature, self.want, self.doc, self.code, self.status, self.frozen = cells
        self.doc = self.doc.strip("`")
        self.code = [part.strip().strip("`") for part in self.code.split(",") if part.strip().strip("`")]


def section_lines(text, heading):
    """The lines under a `## ` heading up to the next `## ` heading."""
    lines = text.splitlines()
    if heading not in lines:
        raise SystemExit(f"design-index: {DECISIONS.name} has no '{heading}' section")
    start = lines.index(heading) + 1
    end = next((i for i in range(start, len(lines)) if lines[i].startswith("## ")), len(lines))
    return lines[start:end]


def sub_lines(lines, heading):
    """The lines under a `### ` heading in `lines`, up to the next `### ` heading."""
    if heading not in lines:
        return []
    start = lines.index(heading) + 1
    end = next((i for i in range(start, len(lines)) if lines[i].startswith("### ")), len(lines))
    return lines[start:end]


def rows(text):
    """The Design index rows: the table block right after the Design index's first table line (its header)."""
    lines = section_lines(text, SECTION)
    first = next((i for i, line in enumerate(lines) if line.startswith("|")), len(lines))
    table = []
    for line in lines[first:]:
        if not line.startswith("|"):
            break
        table.append(line)
    out, problems = [], []
    if not table or [c.strip() for c in table[0].strip().strip("|").split("|")] != COLUMNS:
        return [], [f"the Design index table must start with the header: | {' | '.join(COLUMNS)} |"]
    for line in table[2:]:
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if len(cells) != len(COLUMNS):
            problems.append(f"row has {len(cells)} cells, expected {len(COLUMNS)}: {line[:80]}")
            continue
        out.append(Row(cells))
    return out, problems


def approvals(text):
    """The approval lines under `### Approvals` of the Design index."""
    return [line for line in sub_lines(section_lines(text, SECTION), "### Approvals") if line.startswith("- ")]


def lint(text, root=ROOT):
    index, problems = rows(text)
    if not index:
        problems.append("the Design index has no rows")
    for row in index:
        if not (root / row.doc).is_file():
            problems.append(f"{row.feature}: design doc {row.doc} does not exist")
        for path in row.code:
            if not (root / path).exists():
                problems.append(f"{row.feature}: code path {path} does not exist")
    return problems


def check_record(text, record_name, record_text, changed, root=ROOT):
    index, problems = rows(text)
    touched = [row for row in index if any(path.startswith(prefix) for path in changed for prefix in row.code)]
    for row in touched:
        if row.doc not in record_text:
            problems.append(f"{row.feature} is touched: the change record must cite its design doc {row.doc}")
    for match in CONTRADICTS.finditer(record_text):
        for name in (part.strip().strip("`") for part in match.group(1).split(",")):
            approved = [line for line in approvals(text) if line.startswith(f"- {name}:") and record_name in line]
            if not approved:
                problems.append(
                    f"the record contradicts {name}: the operator's approval must be recorded under 'Approvals' "
                    f"in the Design index, as '- {name}: {record_name} ... approved by the operator'"
                )
    return problems, [row.feature for row in touched]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("lint")
    record = sub.add_parser("check-record")
    record.add_argument("record", type=Path)
    record.add_argument("files", nargs="*")
    args = parser.parse_args(argv)
    text = DECISIONS.read_text(encoding="utf-8")
    if args.command == "lint":
        problems = lint(text)
        for problem in problems:
            print(f"design-index: {problem}")
        if not problems:
            print(f"design-index: {len(rows(text)[0])} rows, design docs and code paths present")
        return 1 if problems else 0
    problems, touched = check_record(
        text, args.record.name, args.record.read_text(encoding="utf-8"), args.files
    )
    for problem in problems:
        print(f"REFUSED: {problem}")
    if touched and not problems:
        print(f"design index: the change touches {', '.join(touched)}; their design docs are cited")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
