#!/usr/bin/env python3
"""mutants.py: the steps of the mutation-test workflow (.github/workflows/mutants.yml), run from engine/.

  plan      the shard matrix (MATRIX, COUNT and STALE to $GITHUB_OUTPUT) and the mutant counts
  run       one shard: cargo mutants on the shard's share, its log in a file, its exit code judged
  status    status.txt of one shard: `complete`, or `partial: <why>`
  lost      the planned shards without a complete status, as the matrix of the second attempt
  summary   one summary of all shards: summary.md, scores.json, missed.txt
  compare   each crate's score against its stored baseline; a rotted exclusion or a lost shard fails too

What is mutated. A crate is in the runs when it has a file .github/mutants-baseline/<crate>.json. Its `files` (optional)
limits the crate to those globs: the pure logic of a crate whose drawing code is not worth a mutant each. Its `score` is
the baseline. Two kinds of run:
  full      each crate of CRATES (default: all of them)
  changed   CHANGED=true: only the lines the head commit changes (`cargo mutants --in-diff`), in every crate of the
            workspace. The merge step pushes the base tree and the branch's tree as two commits and starts this run.
Each crate has shards of its own, sized by the time its mutants take (COST), so that a run is as long as its longest shard.
Code that Linux does not build (`#[cfg(windows)]`, `if cfg!(windows)`) is left out, and the plan says how much: no test of
these runs can see it, so each of its mutants would survive.

Exclusions. Each pattern of .cargo/mutants.toml ends with `# <n>`: the mutants it hides. `plan` counts them in the tree as it
is. Another number means that the code moved (the pattern hides nothing, so an endless mutant runs again and takes its
runner down: run 50601869531, provider shard 0/10) or that the pattern hides a mutant nobody judged.
"""
import collections
import json
import math
import os
import pathlib
import re
import subprocess
import sys

ENGINE = pathlib.Path(__file__).resolve().parent.parent
BASELINES = ENGINE.parent / ".github" / "mutants-baseline"
CONFIG = ENGINE / ".cargo" / "mutants.toml"
# Seconds that one mutant takes in place on a runner, build and tests: means of the runs of 24 Dec 2026. A survivor runs every test of its
# crate: 240 s in spidair, where a caught one takes 50.
COST = {"spidair": 100, "spidair-tui": 40, "spidair-voice-io": 37, "spidair-guard": 24, "spidair-agent": 16, "spidair-provider": 12,
        "spidair-subagents": 12, "spidair-session": 6, "spidair-types": 4, "spidair-compact": 4, "spidair-approve": 2, "spidair-checkpoint": 2}
COST_DEFAULT = 10
# The mutants of a shard take about this long; its start (checkout, build, one test run without a mutant) adds 3 to 6 min.
FULL_SECONDS, CHANGED_SECONDS = 1500, 540
# A run has at most this many shards. The merge gate uses the same 40 runners and needs 18: the workflow runs 10 shards of a full run at a
# time, and merge-mutants keeps two runs of changed lines under way at most.
MAX_SHARDS, MAX_CHANGED_SHARDS = 256, 12
# A shard is stopped after this long, inside the job's limit, so that its outcomes are still uploaded.
RUN_SECONDS = 3000
# Below the baseline by more than this many points is a drop. One mutant of a crate of 200 is half a point.
TOLERANCE = 0.5
OUTCOMES = ("CaughtMutant", "MissedMutant", "Timeout", "Unviable")


# ---- what is mutated

def load_baselines(directory=BASELINES):
    """crate -> the content of its baseline file."""
    return {p.stem: json.loads(p.read_text()) for p in sorted(pathlib.Path(directory).glob("*.json"))}


def crate_args(crates, baselines):
    """The -p and --file arguments that select `crates`, each within its `files`."""
    args = []
    for crate in crates:
        args += ["-p", crate]
        for glob in baselines.get(crate, {}).get("files", []):
            args += ["--file", glob]
    return args


def selection(crate, baselines, changed_diff=None, regex=""):
    """The cargo mutants arguments of one crate; None: of the whole workspace."""
    if changed_diff is None:
        args = crate_args([crate], baselines)
    else:
        args = ["-p", crate] if crate else ["--workspace"]
        args += ["--in-diff", str(changed_diff)]
    # A fake server is a binary of a test suite, and the test kit is test code: their mutants are not the product's.
    args += ["--exclude", "**/tests/**", "--exclude", "crates/spidair-testkit/**"]
    # Off by default, on in gate.sh and the release: without it neither the browser code nor its tests are compiled,
    # and every mutant there survives.
    if crate in ("spidair", "spidair-search"):
        args += ["--features", f"{crate}/gemini"]
    for line in regex.splitlines():
        if line.strip():
            args += ["--re", line.strip()]
    return args


def with_linux_code_only(args, engine=ENGINE):
    """(args that also leave out the code Linux does not build, the mutants in the run, the ones left out)."""
    names = list_mutants(args)
    kept, skipped = split_unbuilt(names, engine)
    places = sorted({":".join(name.split(":")[:3]) for name in skipped})
    for place in places:
        args = [*args, "--exclude-re", "^" + place.replace(".", "[.]") + ": "]
    return args, kept, skipped


def shards_for(counts, seconds, most):
    """crate -> shards, for crate -> mutants: about `seconds` of mutants in each, and longer ones when that needs more than `most`."""
    while True:
        shards = {crate: math.ceil(n * COST.get(crate, COST_DEFAULT) / seconds) for crate, n in counts.items()}
        if sum(shards.values()) <= max(most, sum(1 for n in counts.values() if n)):
            return shards
        seconds *= 1.1


def by_crate(names, packages):
    """crate -> its mutants, for names that start with a file. `packages`: the crate's folder -> its name."""
    groups = collections.defaultdict(list)
    for name in names:
        groups[packages[name.split("/src/")[0]]].append(name)
    return dict(sorted(groups.items()))


def workspace_packages():
    out = subprocess.run(["cargo", "metadata", "--no-deps", "--format-version", "1"], check=True, capture_output=True, text=True, cwd=ENGINE).stdout
    return {str(pathlib.Path(p["manifest_path"]).parent.relative_to(ENGINE)): p["name"] for p in json.loads(out)["packages"]}


def write_changed_diff(path):
    """The diff of the head commit, with paths relative to engine/ (as cargo mutants names them)."""
    diff = subprocess.run(["git", "diff", "--relative", "--no-ext-diff", "HEAD~1", "HEAD", "--", "*.rs"], check=True,
                          capture_output=True, cwd=ENGINE).stdout
    pathlib.Path(path).write_bytes(diff)
    return bool(diff.strip())


def list_mutants(args):
    # Without colour: dtolnay/rust-toolchain sets CARGO_TERM_COLOR=always, and a coloured name matches no exclusion (run 52085080554
    # called 16 of them stale).
    out = subprocess.run(["cargo", "mutants", "--list", *args], check=True, capture_output=True, text=True, cwd=ENGINE,
                         env={**os.environ, "CARGO_TERM_COLOR": "never"}).stdout
    return [line for line in out.splitlines() if line.strip()]


# ---- the code Linux does not build

TOKEN = re.compile(r"""//[^\n]*|/\*.*?\*/|b?r(?P<h>#*)".*?"(?P=h)|b?"(?:\\.|[^"\\])*"|b?'(?:\\.[^']*|[^'\\])'""", re.S)
CFG = re.compile(r"#(?P<inner>!?)\[cfg\(|\bif cfg!\(")


def blanked(source):
    """The source with comments and literals blanked, so that brackets can be counted. Positions and lines are kept."""
    return TOKEN.sub(lambda m: re.sub(r"[^\n]", " ", m[0]), source)


def closing(text, start):
    """The index of the bracket that closes the one at `start`."""
    depth = 0
    for i in range(start, len(text)):
        depth += {"(": 1, "[": 1, "{": 1, ")": -1, "]": -1, "}": -1}.get(text[i], 0)
        if depth == 0:
            return i
    return len(text) - 1


def holds_on_linux(predicate):
    """Whether a cfg predicate can hold in these runs. A name it does not know (a feature) counts as holding: its code stays in."""
    predicate = predicate.strip()
    if m := re.fullmatch(r"(all|any|not)\s*\((.*)\)", predicate, re.S):
        parts, depth, part = [], 0, ""
        for ch in m[2]:
            depth += {"(": 1, ")": -1}.get(ch, 0)
            if ch == "," and depth == 0:
                parts.append(part)
                part = ""
            else:
                part += ch
        parts = [p for p in [*parts, part] if p.strip()]
        if m[1] == "not":
            # not(feature) can hold too: only a platform's answer is certain.
            return True if "feature" in parts[0] else not holds_on_linux(parts[0])
        return (all if m[1] == "all" else any)(holds_on_linux(p) for p in parts)
    if predicate in ("windows", "test"):
        return False
    if m := re.fullmatch(r'target_(os|family|env)\s*=\s*"(\w+)"', predicate):
        return m[2] in ("linux", "unix", "gnu")
    return True


def unbuilt_lines(source):
    """The line numbers of `source` that Linux does not build, and the names of the module files it does not read."""
    text, lines, modules = blanked(source), set(), set()
    for m in CFG.finditer(text):
        opened = m.end() - 1
        end = closing(text, opened)
        if holds_on_linux(source[opened + 1:end]):
            continue
        if m["inner"]:
            return set(range(1, source.count("\n") + 2)), modules
        # The item, statement, field or arm the attribute is on: up to its body's end, its `;` or its `,`.
        i = end + 1 if text.startswith("if", m.start()) else end + 2
        start = i
        while i < len(text):
            if text[i] in "([":
                i = closing(text, i)
            elif text[i] == "{":
                i = closing(text, i)
                break
            elif text[i] in ";,}":
                break
            i += 1
        if name := re.search(r"\bmod\s+(\w+)\s*;", text[start:i + 1]):
            modules.add(name[1])
        lines.update(range(source.count("\n", 0, m.start()) + 1, source.count("\n", 0, i) + 2))
    return lines, modules


def split_unbuilt(names, engine=ENGINE):
    """(the mutants in code Linux builds, the others), from the names cargo mutants lists."""
    cache, unbuilt_files = {}, set()
    crates = {name.split("/src/")[0] for name in names if "/src/" in name}
    for crate in crates:
        for path in sorted((engine / crate / "src").rglob("*.rs")):
            lines, modules = unbuilt_lines(path.read_text())
            cache[path] = lines
            home = path.parent if path.name in ("lib.rs", "main.rs", "mod.rs") else path.with_suffix("")
            for module in modules:
                unbuilt_files.add(home / f"{module}.rs")
                unbuilt_files.add(home / module)
    kept, skipped = [], []
    for name in names:
        file, line = name.split(":")[:2]
        path = engine / file
        out = int(line) in cache.get(path, ()) or any(p == path or p in path.parents for p in unbuilt_files)
        (skipped if out else kept).append(name)
    return kept, skipped


# ---- the exclusions

ENTRY = re.compile(r"^\s*'(?P<pattern>.*)',\s*(?:#\s*(?P<count>\d+)\s*)?$")


def exclusions(text):
    """(pattern, the number of mutants it says it hides or None) of each exclude_re entry."""
    inside, found = False, []
    for line in text.splitlines():
        if re.match(r"^\s*exclude_re\s*=\s*\[", line):
            inside = True
        elif inside and line.strip() == "]":
            inside = False
        elif inside and (m := ENTRY.match(line)):
            found.append((m["pattern"], int(m["count"]) if m["count"] else None))
    return found


def stale_exclusions(entries, mutants):
    """A sentence for each exclusion that does not hide the number of mutants it names."""
    problems = []
    for pattern, expected in entries:
        hidden = sum(1 for name in mutants if re.search(pattern, name))
        if expected is None:
            problems.append(f"`{pattern}` does not say how many mutants it hides (it hides {hidden})")
        elif hidden != expected:
            problems.append(f"`{pattern}` hides {hidden} mutants, not {expected}")
    return problems


def not_counted(names, engine=ENGINE, config=CONFIG):
    """The names that an exclusion hides or that Linux does not build. cargo mutants 27.1 tests a mutant of the kind `delete field ...` whatever
    its --exclude-re and exclude_re say, so the results are filtered by the same rules once more."""
    patterns = [re.compile(pattern) for pattern, _ in exclusions(pathlib.Path(config).read_text())]
    return {name for name in names if any(p.search(name) for p in patterns)} | set(split_unbuilt(names, engine)[1])


# ---- plan

def matrix_of(counts, seconds, most):
    """counts: crate -> mutants. The matrix include list and the table rows."""
    include, rows = [], []
    for crate, shards in shards_for(counts, seconds, most).items():
        minutes = math.ceil(counts[crate] * COST.get(crate, COST_DEFAULT) / shards / 60) if shards else 0
        rows.append(f"| {crate} | {counts[crate]} | {shards} | {f'about {minutes} min' if shards else '-'} |")
        include += [{"crate": crate, "shard": k, "shards": shards} for k in range(shards)]
    return include, rows


def plan():
    baselines = load_baselines()
    changed = os.environ.get("CHANGED") == "true"
    regex = os.environ.get("REGEX", "")
    crates = os.environ.get("CRATES", "").split() or sorted(baselines)
    if not all(re.fullmatch(r"[a-z0-9-]+", c) for c in crates):
        sys.exit("crates: package names, space-separated")
    counts, skipped = {}, 0
    if changed:
        diff = pathlib.Path(os.environ["RUNNER_TEMP"]) / "changed.diff"
        # An empty diff is an error to cargo mutants, not zero mutants.
        if write_changed_diff(diff):
            _, kept, unbuilt = with_linux_code_only(selection(None, baselines, diff, regex))
            counts = {crate: len(names) for crate, names in by_crate(kept, workspace_packages()).items()}
            skipped = len(unbuilt)
    else:
        for crate in crates:
            _, kept, unbuilt = with_linux_code_only(selection(crate, baselines, None, regex))
            counts[crate] = len(kept)
            skipped += len(unbuilt)
    include, rows = matrix_of(counts, *((CHANGED_SECONDS, MAX_CHANGED_SHARDS) if changed else (FULL_SECONDS, MAX_SHARDS)))
    stale = stale_exclusions(exclusions(CONFIG.read_text()), list_mutants(["--no-config", "--workspace"]))
    output("matrix", json.dumps({"include": include}))
    output("count", str(sum(counts.values())))
    output("stale", json.dumps(stale))
    lines = ["## mutants: plan", "", "| crate | mutants | shards | mutants of a shard |", "|---|---|---|---|", *rows]
    if skipped:
        lines += ["", f"Left out: {skipped} mutants in code that Linux does not build (`cfg(windows)`)."]
    lines += [f"- exclusion: {s}" for s in stale]
    step_summary(lines)


# ---- one shard

def shard_command(args, shard, shards, out):
    """The cargo mutants command of one shard. In place: tests know their tree. In cargo mutants' copy (/tmp/cargo-mutants-engine-*.tmp)
    those of spidair-guard fail, because a command may delete under /tmp, and those of spidair, because the folder is not called engine and
    the repository around it is missing. Round-robin: the default cuts the list into slices of ceil(n / shards), which can leave the last
    shard empty, and an empty shard writes no outcomes.json and reads as lost (runs 51872272655 and 51677415968)."""
    return ["timeout", "--kill-after=60", str(RUN_SECONDS), "cargo", "mutants", *args, "--shard", f"{shard}/{shards}", "--sharding", "round-robin",
            "--no-shuffle", "--in-place", "--test-tool", "nextest", "--timeout-multiplier", "3", "--output", str(out)]


# Programs the workspace build makes beside the engine and that tests of a crate start. A build of that crate alone does not make them: the
# test of the PDF tab then fails the baseline of every shard (runs 52011664178 and 52023857986), and those of the fake MCP server skip, so
# that their mutants survive.
HELPERS = {"spidair": ("spidair-pdf", "spidair-mcp")}


def helper_command(crate, engine=None):
    """The cargo command that builds the helpers of `crate`'s tests, or None. A tree from before a helper existed has no such package."""
    packages = [p for p in HELPERS.get(crate, ()) if ((engine or ENGINE) / "crates" / p / "Cargo.toml").is_file()]
    return ["cargo", "build", "--locked", "--bins", *(a for p in packages for a in ("-p", p))] if packages else None


# The tests of these crates run in a PID namespace of their own: a mutant of code that kills process trees can signal every process of the
# user, the runner's agent among them (run 51976541766: the runner of spidair-proctree was lost twice, and nothing of it was measured).
OWN_PIDS = ("spidair-proctree",)
# The target runner of those tests (cargo splits the variable at spaces and knows no quoting, hence a script). `sh` stays process 1 of the
# namespace, which takes no signal, and the test is its child with the usual handling of signals.
OWN_PIDS_RUNNER = """#!/bin/sh
exec unshare --user --map-current-user --pid --fork --mount-proc --kill-child sh -c '"$@"; exit $?' sh "$@"
"""


def shard_environment(crate, scratch):
    """The environment of a shard's tests. A failed test is tried once more: a flaky one would fail the run without a mutant, or count as
    having caught a mutant."""
    env = {**os.environ, "NEXTEST_RETRIES": "1"}
    if crate in OWN_PIDS and sys.platform == "linux":
        runner = pathlib.Path(scratch) / "own-pids.sh"
        runner.write_text(OWN_PIDS_RUNNER)
        runner.chmod(0o755)
        env["CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER"] = str(runner)
    return env


def contained(argv, on_runner, memory="11G"):
    """argv in a scope with a memory limit, on a GitHub runner (16 GB). A mutant that makes a loop push without end fills the machine within a
    test's time limit, and the runner is lost with all results of its shard. In the scope the kernel kills the largest process of the
    scope instead: that test fails, and the mutant is caught."""
    if not on_runner:
        return argv
    keep = [f"{name}={os.environ[name]}" for name in ("PATH", "HOME") if name in os.environ]
    return ["sudo", "-E", "env", *keep, "systemd-run", "--scope", "--quiet", "--collect", f"--uid={os.getuid()}", f"--gid={os.getgid()}",
            "-p", f"MemoryMax={memory}", "-p", "MemorySwapMax=0", "-p", "OOMPolicy=continue", *argv]


def run():
    label, shard, shards = os.environ["CRATE"], os.environ["SHARD"], os.environ["SHARDS"]
    out, log = pathlib.Path(os.environ["OUT"]), pathlib.Path(os.environ["RUNNER_TEMP"]) / "mutants-run.log"
    out.mkdir(parents=True, exist_ok=True)
    diff = None
    if os.environ.get("CHANGED") == "true":
        diff = pathlib.Path(os.environ["RUNNER_TEMP"]) / "changed.diff"
        write_changed_diff(diff)
    args, _, _ = with_linux_code_only(selection(label, load_baselines(), diff, os.environ.get("REGEX", "")))
    if helpers := helper_command(label):
        print(" ".join(helpers), flush=True)
        subprocess.run(helpers, cwd=ENGINE, check=True)
    # `timeout` and a log file, not a pipe: a test child that keeps an output pipe open would hold a pipe's reader past every
    # limit (subagents 0/5, run 49112537926).
    argv = shard_command(args, shard, shards, out)
    argv = contained(argv, os.environ.get("GITHUB_ACTIONS") == "true")
    print(" ".join(argv), flush=True)
    with log.open("wb") as sink:
        code = subprocess.run(argv, cwd=ENGINE, stdout=sink, stderr=subprocess.STDOUT, check=False,
                              env=shard_environment(label, os.environ["RUNNER_TEMP"])).returncode
    print("\n".join(log.read_text(errors="replace").splitlines()[-300:]), flush=True)
    # 2: a mutant was missed, 3: one timed out. Those are results. Anything else is a failure of the run itself.
    sys.exit(0 if code in (0, 2, 3) else code)


def status_of(outcomes, step):
    """`complete` when every mutant of the shard has an outcome. `outcomes`: the parsed outcomes.json or None."""
    if outcomes is None:
        return f"partial: the mutants step {step} and wrote no outcomes.json"
    done = sum(outcomes.get(k, 0) for k in ("caught", "missed", "timeout", "unviable"))
    total = outcomes.get("total_mutants")
    if step != "success":
        return f"partial: the mutants step {step} ({done} of {total} mutants have an outcome)"
    if not total:
        return "partial: no mutants were tested (the unmutated baseline failed)"
    return "complete" if done == total else f"partial: {done} of {total} mutants have an outcome"


def status():
    out = pathlib.Path(os.environ["OUT"])
    out.mkdir(parents=True, exist_ok=True)
    path = out / "mutants.out" / "outcomes.json"
    text = status_of(json.loads(path.read_text()) if path.exists() else None, os.environ["STEP"])
    (out / "status.txt").write_text(text + "\n")
    print(text)


# ---- all shards

def shard_key(directory):
    """(crate, shard, attempt) of an artifact directory `mutants-<crate>-<shard>-a<attempt>`, or None."""
    m = re.fullmatch(r"mutants-(.+)-(\d+)-a(\d+)", directory.name)
    return (m[1], int(m[2]), int(m[3])) if m else None


def lost_shards(planned, root):
    complete = set()
    for path in pathlib.Path(root).glob("mutants-*/status.txt"):
        key = shard_key(path.parent)
        if key and path.read_text().startswith("complete"):
            complete.add(key[:2])
    return [s for s in planned if (s["crate"], s["shard"]) not in complete]


def lost():
    retry = lost_shards(json.loads(os.environ["PLANNED"])["include"], os.environ["SHARDS_DIR"])
    print("shards without a complete status:", retry or "none")
    output("retry_matrix", json.dumps({"include": retry}))
    output("retry_needed", "true" if retry else "false")


def best_attempts(root):
    """(crate, shard) -> (complete?, attempt, directory): the last complete attempt, else the last one with outcomes."""
    best = {}
    for directory in sorted(pathlib.Path(root).glob("mutants-*")):
        key = shard_key(directory)
        if not key or not (directory / "mutants.out" / "outcomes.json").exists():
            continue
        path = directory / "status.txt"
        rank = (path.exists() and path.read_text().startswith("complete"), key[2])
        if key[:2] not in best or rank > best[key[:2]][:2]:
            best[key[:2]] = (*rank, directory)
    return best


def score(counts):
    decided = counts["CaughtMutant"] + counts["MissedMutant"]
    return round(100 * counts["CaughtMutant"] / decided, 1) if decided else None


def summarize(planned, root, run_id="", hidden=lambda names: set()):
    """(summary lines, scores, missed.txt lines) of the shards under `root`. `hidden` names the mutants that do not count."""
    best = best_attempts(root)
    totals, per_file = collections.defaultdict(collections.Counter), collections.defaultdict(collections.Counter)
    missed = collections.defaultdict(list)
    outcomes = []
    for (_, _), (_, _, directory) in sorted(best.items()):
        for entry in json.loads((directory / "mutants.out" / "outcomes.json").read_text())["outcomes"]:
            if isinstance(entry["scenario"], dict) and "Mutant" in entry["scenario"]:   # else the baseline
                outcomes.append((entry["scenario"]["Mutant"], entry["summary"]))
    skipped = hidden([mutant["name"] for mutant, _ in outcomes])
    for mutant, outcome in outcomes:
        if mutant["name"] in skipped:
            continue
        totals[mutant["package"]][outcome] += 1
        per_file[(mutant["package"], mutant["file"])][outcome] += 1
        if outcome == "MissedMutant":
            missed[(mutant["package"], mutant["file"])].append(mutant["name"])
    unfinished = [s for s in planned if not best.get((s["crate"], s["shard"]), (False,))[0]]

    def row(counts):
        shown = score(counts)
        cells = [str(counts[k]) for k in OUTCOMES] + [f"{shown}%" if shown is not None else "n/a"]
        return " | ".join(cells) + " |"

    head = "caught | missed | timeout | unviable | score (caught / (caught + missed)) |"
    lines = ["## mutants: results", "", "### per crate", "", f"| crate | {head}", "|---|---|---|---|---|---|"]
    lines += [f"| {crate} | {row(totals[crate])}" for crate in sorted(totals)]
    lines += ["", "### per file", "", f"| crate | file | {head}", "|---|---|---|---|---|---|---|"]
    lines += [f"| {crate} | {file} | {row(per_file[(crate, file)])}" for crate, file in sorted(per_file)]
    if unfinished:
        names = "; ".join(f"{s['crate']} {s['shard']}/{s['shards']}" for s in unfinished)
        lines += ["", f"Shards with no complete status after both attempts (their crate's score is not a measurement): {names}."]
    scores = []
    for crate in sorted(set(totals) | {s["crate"] for s in planned}):
        c = totals[crate]
        scores.append({
            "crate": crate, "caught": c["CaughtMutant"], "missed": c["MissedMutant"], "timeout": c["Timeout"],
            "unviable": c["Unviable"], "score": score(c),
            "shards_incomplete": [f"{s['shard']}/{s['shards']}" for s in unfinished if s["crate"] == crate],
            "run": run_id,
        })
    grouped = []
    for (crate, file), names in sorted(missed.items()):
        grouped.append(f"# {crate}: {file} ({len(names)} missed)")
        grouped += [f"  {name}" for name in names]
    return lines, scores, grouped


def summary():
    out = pathlib.Path(os.environ["SUMMARY_DIR"])
    out.mkdir(parents=True, exist_ok=True)
    planned = json.loads(os.environ["PLANNED"])["include"]
    lines, scores, missed = summarize(planned, os.environ["SHARDS_DIR"], os.environ.get("RUN_ID", ""), not_counted)
    (out / "summary.md").write_text("\n".join(lines) + "\n")
    (out / "scores.json").write_text(json.dumps(scores, indent=2) + "\n")
    (out / "missed.txt").write_text("\n".join(missed) + "\n")
    step_summary(lines)
    step_summary(["", "Survivors:", "", "```", *missed, "```"] if missed else ["", "No mutant survived."])


# ---- compare

def verdicts(scores, baselines):
    """(table rows, failures): each crate's score against its stored baseline."""
    rows, failures = [], []
    for s in scores:
        base, now = baselines.get(s["crate"], {}).get("score"), s["score"]
        change = f"{now - base:+.1f}" if now is not None and base is not None else "n/a"
        if s["shards_incomplete"]:
            verdict = f"FAIL: planned shards without a complete status: {', '.join(s['shards_incomplete'])}"
        elif now is None:
            verdict = "FAIL: no mutant was decided"
        elif base is None:
            verdict = f"no baseline yet: store {now} in .github/mutants-baseline/{s['crate']}.json"
        elif round(base - now, 1) > TOLERANCE:
            verdict = f"FAIL: dropped more than {TOLERANCE} points"
        elif now > base:
            verdict = "ok: raise the baseline"
        else:
            verdict = "ok"
        if verdict.startswith("FAIL"):
            failures.append(f"{s['crate']}: {verdict} (baseline {base}, now {now}, {s['missed']} survivors)")
        rows.append(f"| {s['crate']} | {base if base is not None else 'n/a'} | {now if now is not None else 'n/a'} | {change} | {verdict} |")
    return rows, failures


def compare():
    scores = json.loads(pathlib.Path(os.environ["SCORES"]).read_text())
    rows, failures = verdicts(scores, load_baselines())
    failures += [f"exclusion in engine/.cargo/mutants.toml: {s}" for s in json.loads(os.environ.get("STALE") or "[]")]
    step_summary(["## mutants: scores against the stored baselines", "", "| crate | baseline | now | change | verdict |",
                  "|---|---|---|---|---|", *rows, *(f"- {f}" for f in failures)])
    for failure in failures:
        print(f"::error::{failure}")
    sys.exit(1 if failures else 0)


# ---- GitHub's files

def output(name, value):
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as f:
        f.write(f"{name}={value}\n")


def step_summary(lines):
    text = "\n".join(lines) + "\n"
    if path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(path, "a", encoding="utf-8") as f:
            f.write(text)
    print(text)


COMMANDS = {"plan": plan, "run": run, "status": status, "lost": lost, "summary": summary, "compare": compare}

if __name__ == "__main__":
    if len(sys.argv) != 2 or sys.argv[1] not in COMMANDS:
        sys.exit(__doc__)
    COMMANDS[sys.argv[1]]()
