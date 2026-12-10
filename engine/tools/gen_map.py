#!/usr/bin/env python3
"""Generate docs/engine/MAP.md: one section per engine crate with its doc summary, source lines, public items,
direct workspace dependencies, reverse dependencies and its most-referenced items.

Inputs: `cargo metadata` (dependencies), the crate sources (line and `pub` counts) and a SCIP index from
`rust-analyzer scip` (reference counts). The index is built into a temp dir unless --scip PATH is given. SCIP is
decoded with a minimal protobuf reader; the field numbers come from the vendored tools/scip/scip.proto (Apache-2.0,
github.com/sourcegraph/scip). Stdlib only.

  EB_OVERFLOW=0 ~/scr/eb python3 tools/gen_map.py          # from engine/ (indexes the workspace, ~minutes)
  python3 tools/gen_map.py --scip /tmp/index.scip          # reuse an index

Counts: `pub items` = lines starting with `pub` + fn/struct/enum/trait/type/const/static/mod/union, before the first
`#[cfg(test)]` of each file. `references` = SCIP occurrences without the Definition role, of symbols defined in the
crate (tests included). Symbols are named by their last identifier, so same-named items in one crate are separate rows.
"""
import argparse, collections, json, os, pathlib, re, shutil, subprocess, sys, tempfile

ENGINE = pathlib.Path(__file__).resolve().parent.parent
OUT = ENGINE / "docs" / "engine" / "MAP.md"
TOP_N = 10
PUB_RE = re.compile(r"^\s*pub(\([^)]*\))?\s+(async\s+|unsafe\s+|const\s+)?(fn|struct|enum|trait|type|const|static|mod|union)\b")
DEFINITION = 0x1


# ---- protobuf (wire format) reader for the SCIP fields used here
def _varint(buf, i):
    shift = res = 0
    while True:
        b = buf[i]
        i += 1
        res |= (b & 0x7F) << shift
        if b < 0x80:
            return res, i
        shift += 7


def _fields(buf):
    i = 0
    while i < len(buf):
        key, i = _varint(buf, i)
        num, wire = key >> 3, key & 7
        if wire == 0:
            val, i = _varint(buf, i)
        elif wire == 2:
            ln, i = _varint(buf, i)
            val, i = buf[i:i + ln], i + ln
        elif wire == 1:
            val, i = buf[i:i + 8], i + 8
        elif wire == 5:
            val, i = buf[i:i + 4], i + 4
        else:
            raise ValueError(f"unsupported protobuf wire type {wire}")
        yield num, val


def read_scip_occurrences(data):
    """Yields (relative_path, symbol, symbol_roles) for every occurrence. Index.documents=2; Document.relative_path=1,
    Document.occurrences=2; Occurrence.symbol=2, Occurrence.symbol_roles=3."""
    for num, doc in _fields(data):
        if num != 2:
            continue
        path, occs = "", []
        for dn, dv in _fields(doc):
            if dn == 1:
                path = dv.decode()
            elif dn == 2:
                sym, roles = "", 0
                for on, ov in _fields(dv):
                    if on == 2:
                        sym = ov.decode()
                    elif on == 3:
                        roles = ov
                occs.append((sym, roles))
        for sym, roles in occs:
            yield path, sym, roles


# ---- crates
def workspace():
    meta = json.loads(subprocess.check_output(["cargo", "metadata", "--no-deps", "--format-version", "1"],
                                              cwd=ENGINE, text=True))
    members = {p["name"]: p for p in meta["packages"] if p["id"] in set(meta["workspace_members"])}
    return members


def crate_dir(pkg):
    return pathlib.Path(pkg["manifest_path"]).parent


def doc_summary(root):
    for name in ("lib.rs", "main.rs"):
        f = root / "src" / name
        if not f.exists():
            continue
        block, started = [], False
        for line in f.read_text(encoding="utf-8").splitlines():
            s = line.strip()
            if s.startswith("//!"):
                block.append(s[3:].strip())
                started = True
            elif started or (s and not s.startswith(("#!", "//"))):
                break
        text = " ".join(b for b in block if b)
        if text:
            first = re.split(r"(?<=[.!?])\s", text, maxsplit=1)[0]
            return first if len(first) <= 220 else first[:217].rsplit(" ", 1)[0] + "..."
    return "(no crate doc)"


def source_stats(root):
    lines = pub = 0
    for f in sorted((root / "src").rglob("*.rs")):
        in_tests = False
        for line in f.read_text(encoding="utf-8").splitlines():
            lines += 1
            if line.strip() == "#[cfg(test)]":
                in_tests = True
            if not in_tests and PUB_RE.match(line):
                pub += 1
    return lines, pub


def build_index(scip_arg):
    if scip_arg:
        return pathlib.Path(scip_arg).read_bytes()
    tmp = pathlib.Path(tempfile.mkdtemp(prefix="gen-map-"))
    # rust-analyzer writes index.scip into its working directory and needs the workspace root there (a temp dir outside
    # git fails), so it runs in ENGINE and the index is moved into the temp dir.
    subprocess.run(["rust-analyzer", "scip", "."], cwd=ENGINE, check=True, stdout=subprocess.DEVNULL)
    shutil.move(str(ENGINE / "index.scip"), tmp / "index.scip")
    data = (tmp / "index.scip").read_bytes()
    shutil.rmtree(tmp, ignore_errors=True)
    return data


def top_references(data, crates):
    """Per crate name: [(references, name)] for symbols defined in that crate's sources."""
    owner, refs = {}, collections.Counter()
    prefix_to_crate = [(str(crate_dir(p).relative_to(ENGINE)) + "/", n) for n, p in crates.items()]
    for path, sym, roles in read_scip_occurrences(data):
        if not sym or sym.startswith("local "):
            continue
        if roles & DEFINITION:
            if sym not in owner:
                owner[sym] = next((n for pre, n in prefix_to_crate if path.startswith(pre)), None)
        else:
            refs[sym] += 1
    per = collections.defaultdict(list)
    for sym, count in refs.items():
        crate = owner.get(sym)
        if crate is None:
            continue
        names = re.findall(r"[A-Za-z_][A-Za-z0-9_]*", sym.split(" ", 4)[-1])  # descriptors after the package
        if names and re.search(r"(#|\(\)\.|\.)$", sym):  # types, fns, terms; modules end in '/'
            per[crate].append((count, names[-1]))
    return {c: sorted(v, key=lambda t: (-t[0], t[1]))[:TOP_N] for c, v in per.items()}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--scip", help="reuse an index built by `rust-analyzer scip`")
    args = ap.parse_args()
    crates = workspace()
    top = top_references(build_index(args.scip), crates)

    rows = {}
    for name, pkg in crates.items():
        root = crate_dir(pkg)
        lines, pub = source_stats(root)
        deps = sorted(d["name"] for d in pkg["dependencies"] if d.get("kind") is None and d["name"] in crates)
        rows[name] = {"lines": lines, "pub": pub, "deps": deps, "summary": doc_summary(root), "top": top.get(name, [])}
    used_by = collections.defaultdict(list)
    for name, r in rows.items():
        for d in r["deps"]:
            used_by[d].append(name)

    total_lines = sum(r["lines"] for r in rows.values())
    out = [
        "# Engine map (generated)",
        "",
        "Generated by `engine/tools/gen_map.py` from `cargo metadata`, the crate sources and a rust-analyzer SCIP index.",
        "Regenerate after crate changes: `EB_OVERFLOW=0 ~/scr/eb python3 tools/gen_map.py` from `engine/`.",
        "",
        f"{len(rows)} crates, {total_lines:,} source lines. Per crate: `lines` = all `src/**/*.rs` lines; `pub items` as "
        "defined in the script; `uses` = direct workspace dependencies (normal deps); `used by` = their reverse. "
        "`top refs` = most referenced items defined in the crate (SCIP occurrences, tests included).",
        "",
    ]
    for name in sorted(rows):
        r = rows[name]
        out += [
            f"## {name}",
            f"{r['summary']}",
            f"- {r['lines']:,} lines, {r['pub']} pub items; uses: {', '.join(r['deps']) or '-'}; "
            f"used by: {', '.join(sorted(used_by[name])) or '-'}",
            f"- top refs: " + (", ".join(f"{n} ({c})" for c, n in r["top"]) or "-"),
            "",
        ]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text("\n".join(out).rstrip() + "\n", encoding="utf-8")
    print(f"wrote {OUT.relative_to(ENGINE)}: {len(out)} lines, {len(rows)} crates")


if __name__ == "__main__":
    sys.exit(main())
