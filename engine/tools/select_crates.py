#!/usr/bin/env python3
"""Which packages a fast gate run checks: the crates changed under engine/crates/ plus their reverse dependencies.

Usage: select_crates.py METADATA_JSON < changed-paths
  METADATA_JSON  `cargo metadata --format-version 1 --all-features` output (resolve graph, workspace members)
  stdin          changed paths relative to the repo root, one per line (git diff --no-renames --name-only, untracked)
Prints `-p a -p b ...` (sorted package names) or `workspace` (run the whole workspace). Any error prints `workspace`.

Usage: select_crates.py --nogemini METADATA_JSON SELECTION
  SELECTION      what the scope step printed (`-p a -p b ...` or `--workspace`)
Prints `yes` when the spidair-search non-gemini passes must run: spidair-search or a crate that depends on it
(transitively) is selected, or the scope is the whole workspace. Any error prints `yes` (run the passes).

Falls back to `workspace` when: nothing changed; a path is outside engine/ or outside engine/crates/ (except the
test file of this tool, which is ignored); a path is Cargo.toml, Cargo.lock, rust-toolchain*, under .cargo/ or under
tools/ (except tools/test_select_crates.py); a crates/ path maps to no workspace member (e.g. a deleted crate).
"""
import json
import os
import sys

TEST_FILE = "tools/test_select_crates.py"


def engine_relative(path):
    """Repo-root path -> engine-relative path, or None when the path is outside engine/."""
    return path[len("engine/"):] if path.startswith("engine/") else None


def member_dirs(meta):
    """{package id: engine-relative crate dir} for the workspace members."""
    root = meta["workspace_root"]
    members = set(meta["workspace_members"])
    return {p["id"]: os.path.relpath(os.path.dirname(p["manifest_path"]), root).replace(os.sep, "/")
            for p in meta["packages"] if p["id"] in members}


def owner(rel, dirs):
    """Workspace member whose crate dir is the longest prefix of the engine-relative path `rel`, or None."""
    best = None
    for pid, d in dirs.items():
        if rel.startswith(d + "/") and (best is None or len(d) > len(dirs[best])):
            best = pid
    return best


def reverse_closure(seeds, meta, members):
    """Seeds plus every workspace member that depends on one of them, transitively (resolve graph, all dep kinds)."""
    rdeps = {}
    for node in meta["resolve"]["nodes"]:
        if node["id"] not in members:
            continue
        for dep in node["deps"]:
            if dep["pkg"] in members:
                rdeps.setdefault(dep["pkg"], set()).add(node["id"])
    out, todo = set(seeds), list(seeds)
    while todo:
        for user in rdeps.get(todo.pop(), ()):
            if user not in out:
                out.add(user)
                todo.append(user)
    return out


def select(changed, meta):
    """The -p args for the changed crates and their reverse deps, or 'workspace'."""
    dirs = member_dirs(meta)
    members = set(meta["workspace_members"])
    names = {p["id"]: p["name"] for p in meta["packages"]}
    seeds = set()
    for path in changed:
        rel = engine_relative(path.strip())
        if rel is None:
            return "workspace"                                   # outside engine/
        if rel == TEST_FILE:
            continue                                             # this tool's own tests affect no crate
        if rel in ("Cargo.toml", "Cargo.lock") or rel.startswith(".cargo/") or rel.startswith("tools/"):
            return "workspace"
        if "/" not in rel and rel.startswith("rust-toolchain"):
            return "workspace"
        if not rel.startswith("crates/"):
            return "workspace"                                   # any other engine/ file: not crate-scoped
        pid = owner(rel, dirs)
        if pid is None:
            return "workspace"
        seeds.add(pid)
    if not seeds:
        return "workspace"                                       # empty change set (or only the test file)
    return " ".join(f"-p {names[pid]}" for pid in sorted(reverse_closure(seeds, meta, members), key=names.get))


SEARCH = "spidair-search"


def needs_nogemini(selection, meta):
    """True when the spidair-search non-gemini passes apply to `selection` (see the module docstring)."""
    tokens = selection.split()
    if not tokens or tokens == ["--workspace"] or tokens == ["workspace"]:
        return True
    selected = {tokens[i + 1] for i, t in enumerate(tokens[:-1]) if t == "-p"}
    if not selected <= {p["name"] for p in meta["packages"]}:
        return True                                              # unknown package: run the passes to be safe
    by_name = {p["name"]: p["id"] for p in meta["packages"] if p["id"] in set(meta["workspace_members"])}
    if SEARCH not in by_name:
        return True
    affected = reverse_closure({by_name[SEARCH]}, meta, set(meta["workspace_members"]))  # search + its dependents
    return any(by_name.get(name) in affected for name in selected)


def main(argv, stdin, stdout, stderr):
    if len(argv) == 4 and argv[1] == "--nogemini":
        try:
            with open(argv[2], encoding="utf-8") as f:
                meta = json.load(f)
            print("yes" if needs_nogemini(argv[3], meta) else "no", file=stdout)
        except Exception as e:  # any failure means: run the passes
            print("yes", file=stdout)
            print(f"select_crates: {e!r}; running the spidair-search non-gemini passes", file=stderr)
        return 0
    try:
        with open(argv[1], encoding="utf-8") as f:
            meta = json.load(f)
        print(select([line for line in stdin.read().splitlines() if line.strip()], meta), file=stdout)
    except Exception as e:  # any failure means: run the whole workspace
        print("workspace", file=stdout)
        print(f"select_crates: {e!r}; running the whole workspace", file=stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv, sys.stdin, sys.stdout, sys.stderr))
