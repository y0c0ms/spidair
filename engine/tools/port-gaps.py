#!/usr/bin/env python3
"""The Port gaps table of DECISIONS.md: where the Rust engine differs from Pi (the core of the removed Node harness).

  port-gaps.py           print the table
  port-gaps.py --write   replace the table between the markers in DECISIONS.md
  port-gaps.py --check   exit 1 when DECISIONS.md's table is not what a fresh scan gives (gate.sh fast)

Three kinds of row, sorted in this order:
- a feature of tools/port-gaps.toml: its Pi location (a regex over the Pi bundle) and its Rust status. A feature the
  engine has in code is ported and is not listed; a feature only named in a comment is "not ported"; one named nowhere is
  "absent";
- a Pi beta header (`...-YYYY-MM-DD` in pi-ai's api files) that no engine file contains;
- a marker comment in engine/crates: "Not ported", "not ported", "TODO(port", "unlike Pi" or "Pi does" (not "as Pi does",
  which states parity). A marker a feature row already cites is not repeated.

The Pi bundle is $PORT_GAPS_PI_ROOT, default the reference package of tools/pi-ref (`npm ci` there), else that of the
operator's checkout, else what the removed Node harness installed at the checkout's root. Without it, --check prints
SKIPPED and passes (gate.sh shows the line), unless CI=true or PORT_GAPS_REQUIRE=1 is set: then --check fails, because a
CI run has no bundle and must not skip the table. --write and the plain print fail.

A Rust comment is cited by its text, not its line, so an edit above a marker does not stale the table; a changed marker
does. The Pi locations (file:line in the Pi bundle) change only with a Pi upgrade, and the header names its version.
"""
import argparse
import difflib
import json
import os
import re
import sys
import tomllib
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parents[1]
DECISIONS = ROOT / "DECISIONS.md"
CATALOG = TOOLS / "port-gaps.toml"
PI_SCOPE = "node_modules/@earendil-works"
CHECKOUT = Path.home() / "projects/spidair-dev"
PI_PLACES = (TOOLS / "pi-ref" / PI_SCOPE, CHECKOUT / "engine/tools/pi-ref" / PI_SCOPE, CHECKOUT / PI_SCOPE)
DEFAULT_PI_ROOT = next((place for place in PI_PLACES if place.is_dir()), PI_PLACES[0])
BEGIN = "<!-- port-gaps:begin -->"
END = "<!-- port-gaps:end -->"
HEADER = "| feature | pi location | Rust status | engine file (marker text) | impact |"

MARKER = re.compile(r"Not ported|not ported|TODO\(port|unlike Pi|(?<!as )Pi does")
MARKER_STATUS = {
    "Not ported": "not ported (marker)",
    "not ported": "not ported (marker)",
    "TODO(port": "not ported (marker)",
    "unlike Pi": "differs (marker)",
    "Pi does": "differs (marker)",
}
BETA = re.compile(r'"([a-z][a-z0-9-]*-\d{4}-\d{2}-\d{2})"')


class PiRootMissing(Exception):
    pass


def pi_root():
    return Path(os.environ.get("PORT_GAPS_PI_ROOT") or DEFAULT_PI_ROOT)


def bundle_required():
    """CI=true (set by CI systems) or PORT_GAPS_REQUIRE=1: a missing Pi bundle fails --check."""
    return os.environ.get("CI") == "true" or os.environ.get("PORT_GAPS_REQUIRE") == "1"


CFG_TEST = re.compile(r"^(\s*)#\[cfg\(test\)\]\s*$")
TEST_MODULE = re.compile(r"^\s*(pub(\([^)]*\))?\s+)?mod \w+\s*\{")


def without_test_modules(text):
    """The file's lines with each `#[cfg(test)] mod name { ... }` blanked. The line count is kept, so line numbers hold."""
    lines = text.splitlines()
    out = list(lines)
    i = 0
    while i < len(lines):
        match = CFG_TEST.match(lines[i])
        if not match:
            i += 1
            continue
        j = i + 1
        while j < len(lines) and lines[j].lstrip().startswith("#["):
            j += 1
        if j == len(lines) or not TEST_MODULE.match(lines[j]):
            i += 1
            continue
        close = match.group(1) + "}"
        end = next((k for k in range(j, len(lines)) if lines[k] == close), len(lines) - 1)
        out[i : end + 1] = [""] * (end + 1 - i)
        i = end + 1
    return "\n".join(out)


def rust_files(root):
    """(repo-relative path, text) of the engine's Rust outside test code: test files and `#[cfg(test)]` modules."""
    for path in sorted((root / "engine" / "crates").rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        if "/tests/" in rel or path.name == "tests.rs" or "/target/" in rel:
            continue
        yield rel, without_test_modules(path.read_text(encoding="utf-8"))


def comment_of(line):
    """The comment part of a code line (from its first `//`), or None. A line that starts with a quote is a string."""
    if line.lstrip().startswith('"'):
        return None
    at = line.find("//")
    return line[at:] if at >= 0 else None


def comment_text(comment):
    """A comment's words, without its `//`, `///` or `//!` marker."""
    return re.sub(r"^//[/!]?\s*", "", comment).strip()


def markers(root):
    """(file:line, status, comment text) for each marker comment. A marker in backticks names the convention, not a gap, and
    `TODO(port` counts only at the start of a comment (`// TODO(port): ...`), not in a doc that mentions it."""
    for rel, text in rust_files(root):
        for no, line in enumerate(text.splitlines(), 1):
            comment = comment_of(line)
            match = MARKER.search(comment) if comment else None
            if not match or comment[match.start() - 1 : match.start()] == "`":
                continue
            clean = comment_text(comment)
            if match.group(0) == "TODO(port" and not clean.startswith("TODO(port"):
                continue
            yield f"{rel}:{no}", MARKER_STATUS[match.group(0)], clean


def rust_hits(root, pattern):
    """(code locations, comment hits) of a regex in the engine's non-test Rust. A comment hit is (file:line, comment text)."""
    rx = re.compile(pattern)
    code, comment = [], []
    for rel, text in rust_files(root):
        for no, line in enumerate(text.splitlines(), 1):
            match = rx.search(line)
            if not match:
                continue
            at = line.find("//")
            if 0 <= at <= match.start():
                comment.append((f"{rel}:{no}", comment_text(line[at:])))
            else:
                code.append(f"{rel}:{no}")
    return code, comment


def pi_files(pi):
    """The Pi files the catalog and the beta scan read: pi-ai's dist and pi-coding-agent's dist (not its bundle copy)."""
    for path in sorted((pi / "pi-ai" / "dist").rglob("*.js")) + sorted((pi / "pi-coding-agent" / "dist").rglob("*.js")):
        if "/bundle/" in path.as_posix():
            continue
        yield path.relative_to(pi).as_posix(), path.read_text(encoding="utf-8")


def pi_hits(pi, pattern):
    rx = re.compile(pattern)
    found = []
    for rel, text in pi_files(pi):
        for no, line in enumerate(text.splitlines(), 1):
            if rx.search(line):
                found.append(f"{rel}:{no}")
    return found


def pi_versions(pi):
    return ", ".join(
        f"{name} {json.loads((pi / name / 'package.json').read_text(encoding='utf-8'))['version']}"
        for name in ("pi-ai", "pi-coding-agent")
    )


def cell(text):
    return " ".join(str(text).split()).replace("|", "\\|")


def rows(root, pi, catalog):
    """The table rows, as (feature, pi location, Rust status, engine file (marker text), impact)."""
    out, cited = [], set()
    for feature in catalog["feature"]:
        found = pi_hits(pi, feature["pi"])
        pi_loc = (found[0] + (f" (+{len(found) - 1})" if len(found) > 1 else "")) if found else "not in the Pi bundle"
        code, comment = rust_hits(root, feature["rust"])
        if code:
            continue
        if comment:
            where, text = comment[0]
            cited.add(where)
            engine = f'{where.split(":")[0]} (marker: "{text}")'
        else:
            engine = "-"
        status = "not ported" if comment else "absent"
        out.append((feature["name"], pi_loc, status, engine, feature.get("impact", "")))
    engine_text = "\n".join(text for _, text in rust_files(root))
    betas = {}
    for rel, text in pi_files(pi):
        if "/api/" not in rel:
            continue
        for no, line in enumerate(text.splitlines(), 1):
            for name in BETA.findall(line):
                betas.setdefault(name, f"{rel}:{no}")
    for name in sorted(betas):
        if name not in engine_text:
            out.append((f"Pi beta header `{name}`", betas[name], "absent", "-", "(no catalog entry; confirm)"))
    for loc, status, text in markers(root):
        if loc in cited:
            continue
        parts = loc.split("/")
        crate = parts[3] if parts[2:3] == ["ext"] else parts[2]  # crates/ext/<name> is the extension's name
        feature = f"{crate}: {Path(loc).name.split(':')[0]}"
        out.append((feature, "-", status, loc.split(":")[0], text))
    return out


def table(root, pi, catalog):
    lines = [
        "Generated by `engine/tools/port-gaps.py --write` from the Pi bundle (" + pi_versions(pi) + ") and the engine's",
        "comments; a hand edit is overwritten.",
        "",
        HEADER,
        "|---|---|---|---|---|",
    ]
    lines += [f"| {' | '.join(cell(c) for c in row)} |" for row in rows(root, pi, catalog)]
    return "\n".join(lines) + "\n"


def generated(root, pi, catalog):
    return f"{BEGIN}\n{table(root, pi, catalog)}{END}"


def load_catalog(path=CATALOG):
    return tomllib.loads(path.read_text(encoding="utf-8"))


def current_block(text):
    if BEGIN not in text or END not in text:
        raise SystemExit(f"port-gaps: {DECISIONS.name} has no '{BEGIN}' ... '{END}' markers")
    start = text.index(BEGIN)
    return text[start : text.index(END) + len(END)]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--write", action="store_true", help="replace the table in DECISIONS.md")
    mode.add_argument("--check", action="store_true", help="fail when the table in DECISIONS.md is stale")
    args = parser.parse_args(argv)
    pi = pi_root()
    if not (pi / "pi-ai" / "dist").is_dir():
        if args.check and bundle_required():
            print(f"port-gaps: no Pi bundle at {pi}, and CI or PORT_GAPS_REQUIRE=1 needs it: the table was not checked", file=sys.stderr)
            return 1
        if args.check:
            print(f"SKIPPED: no Pi bundle at {pi} (PORT_GAPS_PI_ROOT); the Port gaps table was not checked")
            return 0
        print(f"port-gaps: no Pi bundle at {pi} (set PORT_GAPS_PI_ROOT)", file=sys.stderr)
        return 2
    catalog = load_catalog()
    if not args.write and not args.check:
        print(table(ROOT, pi, catalog), end="")
        return 0
    text = DECISIONS.read_text(encoding="utf-8")
    fresh = generated(ROOT, pi, catalog)
    if args.write:
        DECISIONS.write_text(text.replace(current_block(text), fresh, 1), encoding="utf-8")
        print(f"port-gaps: wrote the table to {DECISIONS.name}")
        return 0
    stored = current_block(text)
    if stored == fresh:
        print("port-gaps: the Port gaps table is current")
        return 0
    diff = list(difflib.unified_diff(stored.splitlines(), fresh.splitlines(), "DECISIONS.md", "scan", lineterm="", n=0))
    print("port-gaps: the Port gaps table in DECISIONS.md is stale. Run engine/tools/port-gaps.py --write and commit it.")
    print("\n".join(diff[:40]))
    return 1


if __name__ == "__main__":
    sys.exit(main())
