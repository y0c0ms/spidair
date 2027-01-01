#!/usr/bin/env bash
# spidair-engine quality gate. Copied to the engine repo as tools/gate.sh.
#   gate.sh quick    the checks that compile nothing (about 10 s): budgets, the test rules, the tools' own tests, the decisions; merge-lead runs
#                    them on a merged tree before it goes to the gate
#   gate.sh fast     every commit (pre-commit): fmt, clippy -D warnings, typos, size budgets (warn only unless
#                    GATE_BUDGETS=strict), unit tests of the
#                    changed crates and their reverse deps (tools/select_crates.py; the whole workspace when unsure)
#   gate.sh full     before merge to main: a CHANGELOG.md line when engine/ changed, then fast's checks on the whole
#                    workspace + all tests (one nextest run, with coverage), doc tests, deny, audit, machete, and the
#                    side tabs' performance (tools/tab-perf.py gate)
#   gate.sh nightly  full + cargo mutants on the core crates
#   gate.sh race     the race tests alone at SPIDAIR_RACE_SCHEDULES (default 20000; the nightly job) and the stress tests, with a new
#                    SPIDAIR_RACE_SEED each run (printed); every other level runs the same schedules each time
# The gemini browser code is behind the spidair-search `gemini` feature (off by default). fast builds, lints and tests
# the scope with `--features spidair/gemini`. The spidair-search build without gemini (clippy, check, test) runs in full
# only (merge runs full), so a non-gemini break in a commit's scope is caught before merge, not at pre-commit.
# Every step prints one line; the script fails on the first failing step and names it.
set -euo pipefail
# Tests must never see git's env (incident 2026-11-28 13:04: a hook-inherited GIT_DIR made a test set core.bare=true).
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_COMMON_DIR GIT_PREFIX
# git commit hands its author to the hook; a test that asks git who the author is must get its own repo's answer.
unset GIT_AUTHOR_NAME GIT_AUTHOR_EMAIL GIT_AUTHOR_DATE GIT_COMMITTER_NAME GIT_COMMITTER_EMAIL GIT_COMMITTER_DATE GIT_CONFIG_PARAMETERS
# Nor the engine's own runtime env: a worker runs the gate from inside a subagent child, whose depth/run/budget made
# the setup tests believe they were a child (2026-12-05: 12 false failures on a green main).
unset SPIDAIR_SUBAGENT_DEPTH SPIDAIR_SUBAGENT_RUN SPIDAIR_SUBAGENT_BUDGET SPIDAIR_RESTARTED SPIDAIR_RESTART_AGENT SPIDAIR_RESTART_REASON SPIDAIR_RESTART_TO SPIDAIR_RESTART_PREFLIGHT SPIDAIR_APPROVAL_MODE SPIDAIR_APPROVAL_GRANTS PI_CACHE_RETENTION
# GitHub's Linux runners (ci.yml and nightly.yml both run this script there) deny Chrome's sandbox to an unprivileged user
# (Ubuntu 24.04's AppArmor), so the gemini browser tests need it off. Set here, once, so no workflow can forget it (the
# nightly gate lacked it and failed 9 browser tests on 2026-12-12, 18:27 UTC). A user's machine keeps the sandbox.
if [ "${GITHUB_ACTIONS:-}" = true ] && [ "$(uname -s)" = Linux ]; then export SPIDAIR_BROWSER_NO_SANDBOX=1 SPIDAIR_REQUIRE_BROWSER=1; fi
export PATH="$HOME/.cargo/bin:$PATH"
cd "$(dirname "$0")/.."
LEVEL=${1:-fast}
case $LEVEL in quick|fast|full|nightly|race) ;; *) echo "gate.sh: unknown level '$LEVEL' (quick | fast | full | nightly | race)" >&2; exit 2;; esac
step() { local name=$1; shift; printf '%-12s ' "$name"; local t=$SECONDS
  if out=$("$@" 2>&1); then  # a step that skipped part of its check says so on its own line (SKIPPED: ...)
    skipped=$(printf '%s\n' "$out" | grep -o 'SKIPPED:.*' | head -1 || true)  # no match is not a failure (pipefail)
    echo "ok ($((SECONDS - t))s)${skipped:+ $skipped}"
    # full gate: the step's nextest PASS lines, one per test (merge-lead's proof check reads them from the CI log), and how long its
    # build and its tests took
    if [ "$LEVEL" = full ]; then printf '%s\n' "$out" | sed 's/\x1b\[[0-9;]*m//g' | grep -E '^ *(PASS|Summary) \[|^ +Finished `' || true
      # the unittest steps run with -v: each passing test is a PASS line too (merge-lead's proof check reads them as nextest's)
      printf '%s\n' "$out" | grep -oE '^test_[A-Za-z0-9_]* \(.*\) \.\.\. ok$' | sed -E 's/^(test_[A-Za-z0-9_]*) .*/PASS [python] tools \1/' || true; fi
  else echo "FAIL"; echo "$out" | tail -400; exit 1; fi; }

changelog() {  # a merge that changes engine/ adds its line to engine/CHANGELOG.md (the rule is at the file's head)
  local base=${GATE_BASE:-origin/main}
  [ -z "$(git diff --no-renames --name-only "$base" -- . ':(exclude)CHANGELOG.md')" ] && return 0
  git diff --quiet "$base" -- CHANGELOG.md || return 0
  echo "engine/ changed since $base but engine/CHANGELOG.md did not: add a line under today's date (see the file's head)"
  return 1
}

knowledge() {  # the OKF bundle (knowledge/): format and links, then one Crate concept per crate (fails)
  [ -d ../knowledge ] || return 0  # not in the public copy (public-export ships engine/, config/ and .github/)
  python3 ../knowledge/tools/okf_lint.py && python3 ../knowledge/tools/coverage_check.py
}
decisions() {  # DECISIONS.md (repo root): the Port gaps table is current (SKIPPED without the Pi bundle; a failure under CI=true or PORT_GAPS_REQUIRE=1), the Design index lints
  [ -f ../DECISIONS.md ] || return 0  # not in the public copy
  python3 tools/port-gaps.py --check && python3 tools/design-index.py lint
}
specs() {  # docs/engine/specs: every file a Source or Test line names exists (fails); lines and tests that moved are warnings
  [ -d ../docs/engine/specs ] || return 0  # not in the public copy
  python3 tools/spec-refs.py
}
coverage_tools() {  # tools/coverage: the review coverage, the ledger of findings and the specs made from them
  [ -d ../tools/coverage ] || return 0  # not in the public copy
  python3 -m unittest discover -v -s ../tools/coverage -p test_coverage.py
}
knowledge_stale() {  # crate concepts whose public surface changed after their verified: date (warnings only)
  [ -d ../knowledge ] || return 0
  python3 ../knowledge/tools/coverage_check.py | sed -n 's/^WARN /  knowledge warn: /p'
}

budgets() {  # production lines per crate vs tools/budgets.toml (tokei counts code only; tests/ and #[cfg(test)] excluded)
  python3 - <<'EOF'
import json, re, subprocess, sys, tomllib, pathlib
b = tomllib.load(open("tools/budgets.toml", "rb"))
def test_only(line):
    """Whether `line` is a cfg attribute that requires `test`: `#[cfg(test)]`, or `all(...)` naming `test` (e.g.
    `all(test, unix)`). `any(windows, test)` is not: that code is built for Windows outside tests, so it counts."""
    m = re.match(r'#\[cfg\((.*)\)\]$', line.strip())
    if not m: return False
    pred = m.group(1).replace(" ", "")
    return pred == "test" or (pred.startswith("all(") and re.search(r'\btest\b', pred) is not None and "not(" not in pred)
def test_mod_files(path):
    """Files declared as test-only modules in `path`: `#[cfg(test)]` then `mod x;` (optionally with #[path = "..."])."""
    out = set(); lines = open(path, encoding="utf-8").read().splitlines()
    for i, line in enumerate(lines):
        if not test_only(line): continue
        alt = None
        for nxt in lines[i + 1:i + 4]:
            t = nxt.strip()
            m = re.match(r'#\[path\s*=\s*"([^"]+)"\]', t)
            if m: alt = m.group(1); continue
            m = re.match(r'(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;', t)
            if m:
                base = path.parent if path.name in ("lib.rs", "main.rs", "mod.rs") else path.parent / path.stem
                out.add(((path.parent / alt) if alt else (base / f"{m.group(1)}.rs")).resolve())
                out.add((base / m.group(1) / "mod.rs").resolve())
            break
    return out
def prod_lines(path):
    n = 0; skip = False; depth = 0
    for line in open(path, encoding="utf-8"):
        s = line.strip()
        if not skip and test_only(s): skip = True; depth = 0; continue
        if skip:
            depth += line.count("{") - line.count("}")
            if depth <= 0 and ("}" in line or (s.endswith(";") and "{" not in line)): skip = False
            continue
        if s and not s.startswith("//"): n += 1
    return n
fails = []; total = 0
for crate in sorted([*pathlib.Path("crates").iterdir(), *pathlib.Path("crates/ext").iterdir()]):  # crates/ext/* = gated layout
    if not (crate / "Cargo.toml").exists(): continue
    name = tomllib.load(open(crate / "Cargo.toml", "rb"))["package"]["name"]  # budgets are keyed by package name
    n = 0
    files = sorted((crate / "src").rglob("*.rs"))
    tests_only = set().union(*(test_mod_files(f) for f in files)) if files else set()
    for f in files:
        if f.resolve() in tests_only: continue
        k = prod_lines(f); n += k
        if k > b["max_file_lines"]: fails.append(f"{f}: {k} lines > {b['max_file_lines']}")
    total += n
    lim = b["crates"].get(name)
    if lim is None: fails.append(f"{name}: no budget in tools/budgets.toml")
    elif n > lim: fails.append(f"{name}: {n} > {lim}")
    print(f"{name} {n}/{lim}", file=sys.stderr)
if total > b["total"]: fails.append(f"total {total} > {b['total']}")
meta = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version", "1"]))
ws = set(meta["workspace_members"])
direct = {d["name"] for p in meta["packages"] if p["id"] in ws for d in p["dependencies"] if d.get("path") is None}
# Line limits (crate, file, total) warn by default (operator 2026-11-29: they blocked too many commits while porting);
# GATE_BUDGETS=strict makes them fail again. The dependency cap always fails.
import os
strict = os.environ.get("GATE_BUDGETS") == "strict"
if len(direct) > b["max_dependencies_direct"]:
    print(f"direct deps {len(direct)} > {b['max_dependencies_direct']}"); sys.exit(1)
if fails and strict: print("\n".join(fails)); sys.exit(1)
if fails: open(os.environ.get("GATE_BUDGET_WARN", "/dev/null"), "w").write("\n".join(fails) + "\n")
EOF
}

git_env() {  # test code spawning git must drop GIT_DIR/GIT_WORK_TREE/GIT_INDEX_FILE (or env_clear) in the same chain
  python3 - <<'EOF'
import pathlib, re, sys
spawn = re.compile(r'Command::new\(\s*(?:"git(?:\.exe)?"|\w*(?i:git)\w*)\s*\)')
need = ['.env_remove("GIT_DIR")', '.env_remove("GIT_WORK_TREE")', '.env_remove("GIT_INDEX_FILE")']
def test_spans(path, text):  # (start, end) offsets of test code in this file
    if path.parts[3 if path.parts[1] == "ext" else 2] in ("tests", "benches") or path.name == "tests.rs" or path.name.endswith("_tests.rs"):
        return [(0, len(text))]
    spans = []
    for m in re.finditer(r'#\[cfg\(test\)\]', text):
        i = text.find("{", m.end()); semi = text.find(";", m.end())
        if i < 0 or 0 <= semi < i: continue          # `#[cfg(test)] use ...;` or similar
        depth = 0
        for j in range(i, len(text)):
            depth += {"{": 1, "}": -1}.get(text[j], 0)
            if depth == 0: spans.append((m.start(), j)); break
    return spans
bad = []
for f in sorted(pathlib.Path("crates").glob("*/**/*.rs")):
    text = f.read_text(encoding="utf-8"); spans = test_spans(f, text)
    for m in spawn.finditer(text):
        if not any(a <= m.start() < b for a, b in spans): continue
        chain = re.sub(r'\s+', '', text[m.start():text.find(";", m.end())])
        if ".env_clear()" not in chain and not all(n in chain for n in need):
            bad.append(f"{f}:{text.count(chr(10), 0, m.start()) + 1}")
if bad:
    print("test code spawns git without dropping git's env (incident 13:04: hook GIT_DIR made a test write the live repo)")
    print("fix: chain " + "".join(need) + " (or .env_clear()) onto the Command, e.g. in the crate's git test helper")
    print("\n".join(bad)); sys.exit(1)
EOF
}

pq_tls() {  # crypto policy: TLS must offer hybrid X25519+ML-KEM-768 -> rustls with the aws-lc-rs provider, never ring-only
  # The versions come from cargo metadata, each is checked: `cargo tree -i rustls` also fails for two versions, a broken manifest or no
  # network, and that counted as "no TLS in the build".
  local versions version tree
  versions=$(cargo metadata --format-version 1 --locked |
    python3 -c 'import json, sys; print(*(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "rustls"))') ||
    { echo "cargo metadata failed: the TLS of the build was not checked"; return 1; }
  for version in $versions; do  # none: no TLS in the build
    tree=$(cargo tree -i "rustls@$version" --workspace --locked --target all -e features) || { echo "cargo tree failed: rustls $version was not checked"; return 1; }
    grep -qE '(^|[^-])rustls feature "aws[_-]lc[_-]rs"' <<<"$tree" ||
      { echo "rustls $version is built without aws-lc-rs: no post-quantum key exchange (see crypto-policy)"; return 1; }
  done
}

profiles() {  # $1: merges the profiles of every test process into this one file, the raw files are removed
  # A test child killed mid-exit leaves a profraw with a corrupt header, and llvm-profdata then refuses the whole merge
  # though every test passed (merge gates 2026-12-06 and 12-07). --failure-mode=all leaves such files out with a warning (a loaded
  # machine kills a few); more than 20 fail the step. ~8500 files: merged in 8 lists at a time, which is the check too (a pass of its own
  # over every file, then one merge of all, took 70 s of the merge gate).
  local dir="$TARGET/llvm-cov-target" lists pd bad total
  pd=$(ls "$(rustc --print sysroot)"/lib/rustlib/*/bin/llvm-profdata | head -1)
  lists=$(mktemp -d)
  find "$dir" -maxdepth 1 -name '*.profraw' > "$lists/all"; total=$(wc -l < "$lists/all")
  [ "$total" -gt 0 ] || { echo "coverage: the test run left no profiles" >&2; return 1; }
  split -n r/8 -e "$lists/all" "$lists/part."
  find "$lists" -name 'part.*' | xargs -P 8 -I{} sh -c '"$0" merge -sparse --failure-mode=all -f "$1" -o "$1.profdata" 2> "$1.err" || echo "$1" >> "$2/failed"' "$pd" {} "$lists"
  bad=$(cat "$lists"/part.*.err | grep -c '^warning: ' || true)
  if [ "$bad" -gt 0 ]; then cat "$lists"/part.*.err | grep '^warning: ' | sed 's|^warning: .*/|coverage: dropped corrupt |' >&2; fi
  if [ "$bad" -gt 20 ] || [ -e "$lists/failed" ]; then echo "coverage: $bad of $total profraw files corrupt" >&2; return 1; fi
  "$pd" merge -sparse -o "$1" "$lists"/part.*.profdata || return 1
  xargs -d '\n' rm -f < "$lists/all"; rm -rf "$lists"
}

coverage() {
  # COV_PART=n/m (ci.yml): this machine runs the n-th of m shares of the tests. Shares 2 to m leave their profile in $COV_DIR/share-n; share 1
  # waits for those files (COV_FETCH, a command that puts share $1 there), and its report over all of them is the budget check: the same
  # numbers as one run of all tests (the same build on every share).
  local of=${COV_PART:-} share shares partition=()
  share=${of%%/*}; shares=${of##*/}
  [ -z "$of" ] || partition=(--partition "count:$of")
  # No sccache here: its worktree-independent keys (eb's SCCACHE_BASEDIRS) would restore instrumented rlibs whose
  # coverage maps name another worktree's files, and those count as uncovered (2026-11-29: 161 files mapped elsewhere).
  # The nextest output is kept: a failing test used to be invisible here (stdout went to /dev/null, and set -e does not
  # stop a function called in an `||` context), nextest stopped at the first failure, and the report of half a run showed
  # as 39 crates "below 80%" (merge gates under load, 2026-12-08). --no-fail-fast completes the run; a test failure is
  # reported by name and fails the step.
  local nlog="$TARGET/cov-nextest.log"
  mkdir -p "$TARGET"   # on GitHub it comes with the build cache; without the cache the log has no folder and no test runs
  # Only this run counts: a report or a profile of an earlier run in this folder made the check pass on old numbers (bash ignores set -e in a
  # step, so each command below that can fail says so itself).
  rm -f "$TARGET/cov.json"
  if [ -d "$TARGET/llvm-cov-target" ]; then find "$TARGET/llvm-cov-target" -maxdepth 1 -name '*.profraw' -delete || return 1; fi
  if ! SPIDAIR_COVERAGE_RUN=1 RUSTC_WRAPPER= cargo llvm-cov nextest --workspace --locked --features spidair/gemini --no-tests=warn --no-fail-fast --failure-output final --status-level pass --hide-progress-bar --no-report ${partition[@]+"${partition[@]}"} >"$nlog" 2>&1; then
    echo "coverage: the test run failed:" >&2
    # CI sets CARGO_TERM_COLOR=always: nextest's lines then start with ANSI codes, so strip them before matching.
    # A test that is retried fails as `TRY 3 FAIL`; a build that breaks says error[...] and the file (both were missing here, so
    # the merge gate could not say which test or file it was, 2026-12-20 to 23).
    local failed='^\s+(TRY [0-9]+ )?(FAIL|SIGKILL|SIGABRT|TIMEOUT|LEAK)|Summary|error: test run failed'
    sed 's/\x1b\[[0-9;]*m//g' "$nlog" | grep -A12 -E '^error(\[E[0-9]+\])?: ' | grep -v 'test run failed' | head -60 >&2 || true
    sed 's/\x1b\[[0-9;]*m//g' "$nlog" | grep -E "$failed" | sort -u | head -20 >&2
    # --failure-output final puts each failed test's output after the run: its last 30 lines, under its own header.
    sed 's/\x1b\[[0-9;]*m//g' "$nlog" | awk '
      function flush() {
        if (head == "") return
        print head
        for (i = (n > 30 ? n - 29 : 1); i <= n; i++) print buf[i]
        head = ""; n = 0
      }
      /^ +(TRY [0-9]+ )?(FAIL|SIGKILL|SIGABRT|TIMEOUT|LEAK) \[/ { flush(); name = $0; sub(/^ +/, "", name); next }
      /^  (stdout|stderr) ─/ { flush(); head = "--- " name " " $1; next }
      /^error: test run failed/ { flush(); next }
      head != "" { buf[++n] = $0 }
      END { flush() }' >&2
    return 1
  fi
  # the PASS lines of the run (step prints them in the full gate; the proof check of merge-lead reads them)
  sed 's/\x1b\[[0-9;]*m//g' "$nlog" | grep -E '^ *(PASS|Summary) \[|^ +Finished `' || true
  profiles "$TARGET/share.profdata" || return 1
  if [ -n "$share" ] && [ "$share" != 1 ]; then
    { mkdir -p "$COV_DIR/share-$share" && mv "$TARGET/share.profdata" "$COV_DIR/share-$share/share.profdata"; } || return 1
    echo "coverage: share $of done; share 1 checks the budget"; return 0
  fi
  local n
  for n in $(seq 2 "${shares:-1}"); do
    "$COV_FETCH" "$n" || { echo "coverage: no profile of share $n/$shares" >&2; return 1; }
    cp "$COV_DIR/share-$n/share.profdata" "$TARGET/llvm-cov-target/share-$n.profraw" || return 1
  done
  mv "$TARGET/share.profdata" "$TARGET/llvm-cov-target/share-1.profraw" || return 1   # `cargo llvm-cov report` merges every *.profraw there, whatever its format
  RUSTC_WRAPPER= cargo llvm-cov report --locked --json --summary-only --output-path "$TARGET/cov.json" >/dev/null || return 1
  python3 - <<'EOF'
import json, os, tomllib, collections, sys
b = tomllib.load(open("tools/budgets.toml", "rb"))["coverage"]
files = json.load(open(os.environ["TARGET"] + "/cov.json"))["data"][0]["files"]
per = collections.defaultdict(lambda: [0, 0])
for f in files:
    parts = f["filename"].split("/crates/")
    if len(parts) < 2: continue
    c = parts[1].split("/"); c = "ext-" + c[1] if c[0] == "ext" else c[0]  # crates/ext/<x> = package ext-<x>
    l = f["summary"]["lines"]
    per[c][0] += l["covered"]; per[c][1] += l["count"]
bad = [f"{c}: {100*cv/max(n,1):.1f}% < {b.get(c, b['default'])}%" for c, (cv, n) in per.items()
       if n and 100 * cv / n < b.get(c, b["default"])]
if bad: print("\n".join(bad)); sys.exit(1)
EOF
}

mutants() {  # one output dir per crate (a shared mutants.out keeps only the last crate); score = sum over crates
  rm -rf "$TARGET/mutants"; mkdir -p "$TARGET/mutants"
  python3 -c 'import tomllib;print(" ".join(tomllib.load(open("tools/budgets.toml","rb"))["mutants"]["crates"]))' |
    tr ' ' '\n' | while read -r c; do [ -d "crates/$c" ] || continue    # budgeted crate not written yet
      cargo mutants -p "$c" --no-shuffle -j 2 --test-tool nextest --output "$TARGET/mutants/$c" >/dev/null || true; done
  python3 - <<'EOF'
import json, os, pathlib, tomllib, sys
b = tomllib.load(open("tools/budgets.toml", "rb"))["mutants"]
caught = missed = 0; per = []; bad = []
for c in b["crates"]:
    if not pathlib.Path("crates", c).is_dir(): continue
    f = pathlib.Path(os.environ["TARGET"], "mutants", c, "mutants.out/outcomes.json")
    if not f.exists(): bad.append(f"{c}: no outcomes (baseline failed?)"); continue
    o = json.load(open(f)); k, n = o.get("caught", 0), o.get("missed", 0)
    caught += k; missed += n
    per.append(f"{c} {100 * k / (k + n):.1f}% ({n}/{k + n} missed)" if k + n else f"{c} n/a (0 mutants)")
score = 100 * caught / (caught + missed) if caught + missed else 100.0
print(f"mutation score {score:.1f}% ({missed} missed): " + ", ".join(per + bad))
sys.exit(0 if score >= b["min_score"] and not bad else 1)
EOF
}

# GATE_LIST=1 prints the names of the steps this call would run, one per line, and runs none (tools/test_gate_parts.py).
if [ "${GATE_LIST:-0}" = 1 ]; then step() { echo "$1"; }; knowledge_stale() { :; }; fi

# Build outputs (cov.json, mutants) go under the cargo target dir: eb sets a per-slot CARGO_TARGET_DIR.
TARGET=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
export TARGET

scope() {  # -p args of the crates this change touches plus their reverse deps; --workspace when unsure (select_crates.py)
  # changes = working tree vs GATE_BASE (default origin/main; set GATE_BASE=HEAD to scope to uncommitted edits only)
  local changed meta sel
  changed=$({ git diff --no-renames --name-only "${GATE_BASE:-origin/main}" && git ls-files --full-name --others --exclude-standard; }) ||
    { echo --workspace; return; }
  meta=$(cargo metadata --format-version 1 --all-features) || { echo --workspace; return; }
  sel=$(printf '%s\n' "$changed" | python3 tools/select_crates.py <(printf '%s' "$meta")) || sel=workspace
  [ "$sel" = workspace ] && sel=--workspace
  echo "$sel"
}
gemini() {  # gemini-on features for a scope: spidair/gemini whenever spidair is in it, else spidair-search's own
  case " $1 " in *" -p spidair "*|*" --workspace "*) echo "--features spidair/gemini" ;; *" -p spidair-search "*) echo "--features spidair-search/gemini" ;; esac
}
SCOPE=--workspace
if [ "$LEVEL" = fast ]; then SCOPE=$(scope); fi
GEM=$(gemini "$SCOPE")
printf '%-12s %s\n' scope "$SCOPE"

# GATE_CI=1 (ci.yml's test-linux job, full only): fmt, clippy (every variant), typos, deny and machete run as required
# jobs of ci.yml in parallel with this job (lint, clippy-linux, clippy-windows-gnu, deny-docs-machete: the same commands),
# so they are skipped here. Local runs and the nightly gate run every step.
# GATE_PART (full with GATE_CI=1 only): one part of the full gate, so ci.yml runs the parts at the same time on runners of their own:
#   tests  the changelog, budget and tool checks, and the coverage run (every test)
#   docs   the build and tests without gemini, the doc tests, the TLS and audit checks
#   render the side tabs' render bench (a release build of the TUI)
#   idle   the side tabs' idle check on the release binary: ci.yml runs it where that binary is built (e2e-smoke-linux)
# Unset: all of them. Every step belongs to exactly one part (tools/test_gate_parts.py), so the parts together are the whole gate.
PART=${GATE_PART:-all}
case $PART in all|tests|docs|render|idle) ;; *) echo "gate.sh: unknown GATE_PART '$PART' (tests | docs | render | idle)" >&2; exit 2;; esac
if [ "$PART" != all ] && { [ "$LEVEL" != full ] || [ "${GATE_CI:-0}" != 1 ]; }; then echo "gate.sh: GATE_PART is for 'full' with GATE_CI=1" >&2; exit 2; fi
part() { [ "$PART" = all ] || [ "$PART" = "$1" ]; }
ci_jobs=0; if { [ "$LEVEL" = full ] && [ "${GATE_CI:-0}" = 1 ]; } || [ "$LEVEL" = quick ]; then ci_jobs=1; fi
[ "$ci_jobs" = 0 ] || [ "$LEVEL" = quick ] || echo "ci-jobs     fmt, clippy, typos, deny, machete: run by ci.yml's own required jobs (GATE_CI=1)"

if [ "$LEVEL" = race ]; then  # the race tests alone, at the nightly count: shuttle schedules (SPIDAIR_RACE_SCHEDULES, default 20000 here) and the real-thread stress tests of the same protocols (docs/engine/design/race-testing.md)
  export SPIDAIR_RACE_SCHEDULES=${SPIDAIR_RACE_SCHEDULES:-20000} SPIDAIR_RACE_SEED=${SPIDAIR_RACE_SEED:-$(date +%s)}
  # A schedule that fails is saved here, by test, with the seed that finds it again. On GitHub each is an error of the job: the
  # maintainer's watch sends those to the operator.
  export SPIDAIR_RACE_FINDINGS=${SPIDAIR_RACE_FINDINGS:-$TARGET/race-findings}
  rm -rf "$SPIDAIR_RACE_FINDINGS"
  race_findings() {
    local schedule test
    for schedule in "$SPIDAIR_RACE_FINDINGS"/*/schedule*.txt; do
      [ -e "$schedule" ] || continue
      test=$(dirname "$schedule")
      echo "::error title=race finding::$(basename "$test") fails ($(cat "$test/again.txt" 2>/dev/null)); schedule: $schedule"
    done
  }
  trap race_findings EXIT
  echo "race seed   $SPIDAIR_RACE_SEED, $SPIDAIR_RACE_SCHEDULES schedules"
  # --profile race: 20,000 schedules of one test take longer than the minute the default profile gives it (.config/nextest.toml)
  step race cargo nextest run --profile race --workspace --locked --no-tests=fail -E 'test(/(^|::)race(::|_)/) | test(/concurrent_/) | test(/a_hold_of_this_process/) | test(/first_writes_of_one/)'
  # Each schedule twice: what a race test does may depend on its seed only, or the gate's fixed seed fixes nothing
  step race-twice env SPIDAIR_RACE_TWICE=1 SPIDAIR_RACE_SCHEDULES=2000 cargo nextest run --profile race --workspace --locked --no-tests=fail -E 'test(/(^|::)race(::|_)/)'
  # The loom models (the recorded exception in docs/engine/design/race-coverage.md) need a feature or a cfg, so no other step builds them
  step loom-voice cargo test --locked -p spidair-voice --features loom --test loom_question
  step loom-ext-voice cargo test --locked -p ext-voice --features loom --test loom
  step loom-playback env RUSTFLAGS="--cfg loom" CARGO_TARGET_DIR="$TARGET/loom" cargo test --locked -p spidair-voice-io --lib loom_tests
  exit 0
fi
if [ "$LEVEL" != fast ] && [ "$LEVEL" != quick ] && part tests; then step changelog changelog; fi  # first, so a missing line fails in seconds, not after the build
if [ "$ci_jobs" = 0 ]; then
  step fmt      cargo fmt --all --check
  step clippy   cargo clippy $SCOPE --all-targets --locked $GEM -- -D warnings
fi
if [ "$LEVEL" = full ]; then  # spidair-search without gemini: full only (fast skips it)
  if [ "$ci_jobs" = 0 ]; then step clippy-nogemini cargo clippy -p spidair-search --all-targets --locked -- -D warnings; fi
  if part docs; then step check-nogemini cargo check -p spidair-search -p spidair --lib --bins --locked; fi  # no dev-deps: they hide missing features
  if [ "$ci_jobs" = 0 ]; then
    step clippy-tab-bench cargo clippy -p spidair-tui --all-targets --locked --features tab-bench -- -D warnings  # the render bench is behind this feature
    # Windows: a unix-only import (nix, std::os::fd) once broke the Windows build and no step compiled for Windows.
    # Off Windows the step needs the x86_64-pc-windows-gnu target (rustup target add) and mingw-w64 gcc.
    if [ "$(uname -s)" = Linux ]; then
      step windows cargo clippy --workspace --all-targets --locked --target x86_64-pc-windows-gnu $GEM -- -D warnings
    fi
  fi
fi
if [ "$ci_jobs" = 0 ]; then step typos    typos; fi
if part tests; then
  export GATE_BUDGET_WARN; GATE_BUDGET_WARN=$(mktemp)
  step budgets  budgets
  if [ -s "$GATE_BUDGET_WARN" ]; then sed 's/^/  budget warn: /' "$GATE_BUDGET_WARN"; fi; rm -f "$GATE_BUDGET_WARN"
  step git-env  git_env
  step session-waits python3 tools/check_session_waits.py crates  # a session entry is matched by its JSON form (support::session)
  step perf-scripts-unit python3 -m unittest discover -v -s tools -p test_perf_scripts.py
  step session-waits-unit python3 -m unittest discover -s tools -p test_check_session_waits.py
  step select-tests python3 -m unittest discover -s tools -p test_select_crates.py
  step tab-perf-unit python3 -m unittest discover -v -s tools -p test_tab_perf.py
  step load-times-unit python3 -m unittest discover -v -s tools -p test_load_times.py
  step install-test bash tools/test_install.sh
  step workflows-unit python3 -m unittest discover -v -s tools -p test_workflows.py
  step knowledge knowledge
  step port-gaps-unit python3 -m unittest discover -v -s tools -p test_port_gaps.py
  step ext-port-unit python3 -m unittest discover -v -s tools -p test_ext_port.py
  step term-shot-unit python3 -m unittest discover -v -s tools -p test_term_shot.py
  step design-index-unit python3 -m unittest discover -v -s tools -p test_design_index.py
  step dep-update-unit python3 -m unittest discover -v -s tools -p test_dep_update.py
  step mutants-unit python3 -m unittest discover -v -s tools -p test_mutants.py
  step gate-steps-unit python3 -m unittest discover -v -s tools -p test_gate_steps.py
  step gate-parts-unit python3 -m unittest discover -v -s tools -p test_gate_parts.py
  step decisions decisions
  step install-sources-unit python3 -m unittest discover -v -s tools -p test_install_sources.py
  step spec-refs-unit python3 -m unittest discover -v -s tools -p test_spec_refs.py
  step specs specs
  step coverage-tools coverage_tools
  step browser-agent-unit python3 -m unittest discover -v -s tools -p test_browser_agent.py
  if [ "$LEVEL" != quick ]; then knowledge_stale; fi
fi
[ "$LEVEL" != quick ] || exit 0
if [ "$LEVEL" = fast ]; then
  step test     cargo nextest run $SCOPE --lib --locked --no-tests=warn $GEM
  # Release stop-ship gates: the request prefix stays byte-identical across a session (bundle loads, away mode on and
  # off, a subagent load, a model switch and a compaction as the only allowed busts). A bust here is a stop-ship.
  step cache_prefix_stability cargo nextest run -p spidair --features gemini --test it cache_prefix_stability --locked
  step cache_gate cargo nextest run -p spidair-agent --test it cache_gate --locked
  step cache_replay cargo nextest run -p spidair-agent --test it cache_replay:: --locked
  step lazy-idle python3 tools/tab-perf.py lazy --fast  # the idle rail: wakeups and redraws (docs/engine/design/lazy-quiet.md)
  exit 0
fi
# Full: the coverage step is the one all-tests run (gemini on). spidair-search still runs once without the feature: the
# gemini-on run never compiles spidair-search's non-gemini code paths, so this pass adds coverage it lacks.
if part docs; then step tests-nogemini cargo nextest run -p spidair-search --locked --no-tests=warn --status-level pass --hide-progress-bar; fi
if part docs; then step doctest  cargo test --workspace --doc --locked --features spidair/gemini; fi
if part tests; then step coverage coverage; fi
if [ "$ci_jobs" = 0 ]; then step deny     cargo deny check; fi
if part docs; then step pq-tls   pq_tls; fi
if part docs; then step audit    cargo audit --deny warnings; fi
if [ "$ci_jobs" = 0 ]; then step machete  cargo machete; fi
# Side tabs: the render bench (best of 3, release) and the idle pty check; budgets in tools/budgets.toml [perf].
if part render; then step tab-render python3 tools/tab-perf.py gate --only render; fi
if part idle; then step tab-idle python3 tools/tab-perf.py gate --only idle; fi
[ "$LEVEL" = full ] && exit 0
step lazy python3 tools/tab-perf.py lazy  # nightly: the idle RSS and the hidden-while-working windows
step mutants  mutants
