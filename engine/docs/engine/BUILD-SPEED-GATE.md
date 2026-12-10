# Gate split: the no-gemini build moved out of `gate.sh fast`

Round 3 build-speed, item 1. Pre-commit (`gate.sh fast`) no longer builds, lints or tests `spidair-search` without its
`gemini` feature. Those checks run in `gate.sh full`, which merge runs (`~/scr/merge-lead`).

## What moved

- Removed from fast: `clippy-nogemini`, `check-nogemini`, `test-nogemini`, and the `nogemini()` scope helper with its
  `NOGEM` computation and print line.
- Added to full: `clippy-nogemini` and `check-nogemini` (same commands), right after `clippy`, guarded by `LEVEL=full`.
  `tests-nogemini` was already in full and stays.
- Unchanged: `tools/select_crates.py` (its `--nogemini` mode is now unused by `gate.sh`).

## Step lists

| level | steps |
|---|---|
| fast | fmt, clippy (scope, `spidair/gemini`), typos, budgets, git-env, select-tests, test (scope, `spidair/gemini`) |
| full | fmt, clippy (workspace, `spidair/gemini`), clippy-nogemini, check-nogemini, typos, budgets, git-env, select-tests, tests-nogemini, doctest, coverage, deny, pq-tls, audit, machete |
| nightly | full + mutants |

## Before / after (gate.sh fast, one-crate change)

Change: one comment line in `engine/crates/spidair-types/src/lib.rs` (uncommitted, reverted afterwards). Scope is
the reverse-dep closure of spidair-types: 21 crates, so this is not a leaf-crate case. Step seconds are the gate's own
`(Ns)` output; wall is from `/usr/bin/time`.

| run | state | fmt | clippy | nogemini (3 steps) | typos..select | test | test-nogemini | steps sum | wall | load start / end |
|---|---|---|---|---|---|---|---|---|---|---|
| before, pair 1 | recompile, original gate.sh | 2 | 27 | 4+13 | 2 | 70 | 7 | 125 | 126 | 25.6 / 32.5 |
| after, pair 1 | recompile, new gate.sh | 2 | 17 | - | 1 | 51 | - | 71 | 71 | 31.1 / 27.2 |
| before, pair 2 | recompile, original gate.sh | 2 | 21 | 5+13 | 1 | 66 | 11 | 119 | 121 | 27.7 / 36.3 |
| after, pair 2 | recompile, new gate.sh | 1 | 20 | - | 2 | 56 | - | 79 | 80 | 36.3 / 28.5 |

Warm worktree, same one-crate change: fast gate 71-80 s after vs 119-126 s before (table above, your numbers).

Cache-warm reference (same tree, no recompile): before 28 s steps / 29 s wall; after 22 s / 22 s.
First before run (after a cold-ish warm-up): 89 s steps, 172 s wall; the 83 s outside the steps was cargo waiting on
the package-cache lock in the scope/metadata calls before the first step.

Result: fast is 42-55 s shorter per one-crate recompile. The removed steps account for 24-29 s; the rest is load noise
(identical clippy and test steps differed by 10-20 s).
Load: busy throughout (other leads, 12 cores, loadavg 23-36). Treat wall numbers as +/- 20 %.

## Measurement method

1. Warm-up run (not measured) so the target dir and sccache were populated.
2. Probe: one `//` comment line appended to `spidair-types/src/lib.rs`. Each run used a different comment text so
   spidair-types and its dependents recompiled every time.
3. Command: `GATE_BASE=<base> /usr/bin/time -f 'wall=%e user=%U sys=%S' ~/scr/eb tools/gate.sh fast`.
   `before` uses base `HEAD` with the original gate.sh in the worktree. `after` uses a scratch commit object (not on the
   branch) that already contains the new gate.sh, so the diff is only the probe line.
   Base `HEAD` with the new gate.sh would have widened the scope to `--workspace`: `select_crates.py` treats any
   `tools/` change as "whole workspace", so that run was discarded.
4. Recorded: step seconds, wall/user/sys, `/proc/loadavg` start and end, `eb status`. Logs:
   `~/works/build-speed-3/gate-fast-{before,after}*.log`.

## Risks

- spidair-search without gemini is now checked only in full (merge): a break shows at merge, not at commit.
- `select_crates.py --nogemini` is now unused by `gate.sh`. Left in place as instructed; can be deleted later.
- A `tools/` change makes `scope` fall back to the whole workspace (select_crates rule, unchanged).

## Why not invert the split

Decision: keep gemini ON in gate fast. Do not make fast the no-gemini build.

- The shipped binary is built with gemini: `crates/spidair/Cargo.toml` has `gemini = ["spidair-search/gemini"]`, and
  the release build uses `--features gemini`. spidair-search's Cargo.toml says the same. Commit-time checks must cover
  the config that ships. Inverting would make the commit check the non-shipped config and move the shipped config's
  check to merge.
- chromiumoxide cost: `chromiumoxide_cdp`, the heavy gemini-only unit, is enabled only by `spidair-search/gemini`
  (`dep:chromiumoxide`). In a warm worktree its units sit in `./target` and gate fast does not rebuild them, so they
  cost nothing per commit.
- The 60 s unit in the supervisor's cargo-timing report (`--workspace --all-targets --features spidair/gemini`, fresh
  worktree, load 25: wall 170.7 s, 632 units) is a compile, not a cache restore (a restore takes about 1 s). It is the
  cold first build of the feature set in a new worktree. Whether that compile was an sccache miss is not verified; we
  do not claim either way.
- Cold-worktree effect: that one-time cost is paid by the first commit of a fresh worktree. It is the same before and
  after this change, because the change only removes the no-gemini units from fast.
- Known gap accepted by the operator: non-gemini spidair-search code is compiled and tested only in gate full (merge).
