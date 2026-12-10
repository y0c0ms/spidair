# Side tabs: performance budgets

The side panel's tabs are measured and gated: the render cost of each tab, the whole app frame with the tab shown, and
the idle cost of the release binary. The numbers live in `engine/tools/budgets.toml [perf]`; this file is what they mean,
how they were measured and how to measure again.

## Measurements (2026-12-07)

Render: release, `TAB_BENCH_FRAMES=1000`, the side panel alone at 60x50 and 40x30, and the whole app frame at 120x50 with
the tab shown (`app <tab>`) and with no column (`app hidden`). p99 in µs.

| tab | fixture | 60x50 p99 | 40x30 p99 | app 120x50 p99 |
|---|---|---|---|---|
| agents | 50 runs | 130 | 65 | 417 |
| diagrams | 120-node flowchart | 72 | 42 | 197 |
| browser | empty (no stream fixture) | 23 | 16 | 198 |
| files | folder of 5000 files | 50 | 31 | 199 |
| git | 500 commits, 200 changed files | 96 | 62 | 345 |
| notes | 500 notes | 52 | 41 | 212 |
| todo | 300 items | 52 | 46 | 203 |
| jobs | 50 running jobs with usage, 10 runs | 109 | 61 | 255 |
| inbox | 200 threads, 4 long lines each | 83 | 44 | 226 |
| homelab | live Prometheus snapshot | 78 | 61 | 228 |
| hidden | no column | | | 119 |

Inbox and Todo before their caches (same fixtures, load 3.0): inbox 11,358 µs at 60x50 p99 and 11,298 µs at 40x30; todo
1,145 µs and 1,058 µs. The table above is one run of 1000 frames per tab at load 0.46, after the caches. The other tabs
did not change code between the two runs, and their numbers agree within noise.

Idle: release binary, one tab shown, 30 s, 2026-12-07 14:58-15:05, 1-min load 0.28-0.63 during the sweep.

| shown | process CPU % | frames/s | draw µs/s | wakeups/s | threads (CPU %) |
|---|---|---|---|---|---|
| rail | 0.10 | 2.03 | 966 | 2.23 | spidair-ui 0.10 |
| agents | 0.13 | 2.03 | 1166 | 2.23 | spidair-ui 0.13 |
| diagrams | 0.13 | 2.27 | 1214 | 2.53 | spidair-ui 0.13 |
| browser | 0.13 | 2.00 | 1075 | 2.20 | spidair-ui 0.13 |
| files | 0.13 | 2.03 | 1162 | 2.23 | spidair-ui 0.13 |
| git | 0.20 | 2.97 | 1776 | 3.60 | spidair-ui 0.20 |
| notes | 0.10 | 2.07 | 1133 | 2.23 | spidair-ui 0.10 |
| todo | 0.10 | 2.03 | 1074 | 2.23 | spidair-ui 0.10 |
| jobs | 0.13 | 2.03 | 1151 | 2.23 | spidair-ui 0.13 |
| inbox | 0.13 | 2.00 | 1124 | 2.23 | spidair-ui 0.13 |
| homelab | 0.13 | 2.03 | 1137 | 2.23 | spidair-ui 0.13 |

Idle, Homelab shown on main after idle-redraw and the side-tab restore fix (engine/side-tab-restore, 2026-12-07 16:41, 30 s, `tab-perf.py idle --tabs homelab`, 1-min load 2.1 at start): the saved `homelab` tab now starts shown.

| shown | process CPU % | frames/s | draw µs/s | wakeups/s | threads (CPU %) |
|---|---|---|---|---|---|
| rail | 0.03 | 0.03 | 18 | 2.16 | spidair-ui 0.033 |
| homelab | 0.07 | 1.00 | 666 | 2.17 | spidair-ui 0.067 |

Reading the idle table: the process is almost entirely the UI thread (`spidair-ui`). Every tab, the rail included, drew
about 2 frames a second with nothing changing, so that baseline was app-wide, not a tab's. Git added about one frame a
second over it: its 2 s poll drew each time. Homelab's own 1 s clock did not show as an extra frame: it landed inside the
2 Hz baseline. The idle numbers are not measured with the side panel hidden; the rail is the closest state.

### Idle after the redraw fix (2026-12-07, release, pty, 30 s per tab)

Same tool and fixtures as the table above. Load 0.5 or less through the sweep.

| shown | process CPU % | frames/s | draw µs/s | wakeups/s |
|---|---|---|---|---|
| rail | 0.03 | 0.03 | 26 | 2.23 |
| agents | 0.00 | 0.03 | 18 | 2.20 |
| diagrams | 0.00 | 0.03 | 17 | 2.23 |
| browser | 0.00 | 0.03 | 17 | 2.23 |
| files | 0.03 | 0.03 | 18 | 2.23 |
| git | 0.00 | 0.03 | 19 | 3.49 |
| notes | 0.03 | 0.03 | 18 | 2.23 |
| todo | 0.00 | 0.03 | 18 | 2.23 |
| jobs | 0.00 | 0.03 | 17 | 2.23 |
| inbox | 0.00 | 0.03 | 19 | 2.23 |
| homelab | 0.03 | 0.03 | 22 | 2.19 |

The 0.03 frames/s is the one draw of the 30 s window (the first frame after the settle); no timer draws. Wakeups stay at
about 2.2 a second: the notes folder scan runs once a second (its wake finds nothing to draw), and a scan in flight wakes
every 25 ms. Git's 3.49 wakeups are its 2 s poll plus the prompt's git read. Wakeups are not a frame cost and are not
budgeted.

How it was found: `SPIDAIR_INPUT_TRACE` now names what set each redraw (`redraw <sources>`) and what ends each wait
(`wait ... until <source>`). Before the fix the rail's trace showed, once a second: homelab (its 1 s clock, while hidden),
prompt-git (every git read, unchanged or not) and notes (every scan reply, unchanged) each drawing, then a second draw
25 ms later from the notes job. After: nothing draws in steady state.

### Background work per tab (from the code)

Checked against the source; "not run" means the tab starts nothing of its own.

| tab | background work | cadence | while the tab is hidden |
|---|---|---|---|
| agents | none of its own; the spinner runs while a run is animating (`RunPanel`) | 100 ms while a run animates | nothing animates without a run |
| diagrams | none | — | — |
| browser | none of its own; the page stream is the app's | — | — |
| files | a thread per folder read (`reload`); a 100 ms poll while the listing loads | per change | not started |
| git | a worker thread per `git` read (`run_git`), reads land over a channel | 2 s poll (`POLL`) | none: `next_deadline` is `None` unless shown |
| notes | a store job thread per scan (`Store::load`) | per change | not verified |
| todo | none | — | — |
| jobs | the `jobs-usage` thread, started with the view: it samples the pid tree of each running job | every 2 s (`SAMPLE_EVERY`) while a job has a pid | the sampler is not gated by the tab |
| inbox | none; threads come from the app | — | — |
| homelab | the `homelab-feed` thread, started at connect: polls Prometheus | `refreshSecs` (30 s default) while shown; every 5 min hidden (`HIDDEN_REFRESH`) | the worker polls every 5 min; the UI checks the feed every 30 s |

App-wide, not a tab: the prompt frame reads the git branch every 1 s, backing off to 5 s when the reads are quiet
(`app/prompt.rs`). Its reads now redraw only when the branch or the count changed.

## Budgets

The gate fails a measurement when it is over its budget by more than 50 % (`GATE_MARGIN` in `tools/tab-perf.py`). The
budgets are about twice the measured value, so the gate catches a regression that doubles a tab and an idle tab that
starts drawing at a real rate.

| budget | value | measured | where |
|---|---|---|---|
| render p99 60x50 per tab | 100 to 500 µs (inbox 170, todo 110) | 23 to 130 µs | `[perf.render_p99_us_60x50]` |
| render p99 40x30 per tab | 60 to 250 µs (inbox 90, todo 100) | 16 to 65 µs | `[perf.render_p99_us_40x30]` |
| app p99 120x50 per tab | 300 to 1000 µs (inbox 450, todo 410) | 119 to 417 µs | `[perf.app_p99_us_120x50]` |
| idle process CPU, any tab shown | 0.4 % | 0.20 % (git) | `[perf.idle] cpu_percent_max` |
| idle frames per second | 0.2 | 0.03 (every tab; 2.97 git before the fix) | `[perf.idle] frames_per_s_max` |
| background thread CPU | by inspection (no per-thread budget yet) | `spidair-ui` is the whole process | — |
| blocking I/O on the UI thread | none in the render path | the Files tab's tab-completion reads a folder on the UI thread (small, on a key press) | — |

The budget comment in `tools/budgets.toml` says what each number was measured against.

## How to run

From `engine/`:

- Render bench (release, feature `tab-bench`; ordinary test builds have no counting allocator):
  `python3 tools/tab-perf.py render --frames 1000`
- Idle check on every tab (release binary, pty, fake Prometheus, 30 s each):
  `python3 tools/tab-perf.py idle --seconds 30 --tabs all`
- What the full gate runs: `python3 tools/tab-perf.py gate` (render best of 3 at 300 frames; idle on `gate_tabs` for
  `gate_seconds`). `tools/gate.sh full` runs it as the `tab-perf` step; `gate.sh fast` runs only the tool's unit tests.
- Per-frame allocations are in the bench's output (`allocs`).

Load: the idle check and the render numbers are only meaningful when the machine is quiet. Check `uptime` first. The gate
skips the idle check with `SKIPPED: idle check, 1-min load X > 4` on its step line when the 1-min load is above 4, and the
render bench still runs.

## The rule for a new tab

1. Add a fixture to `crates/spidair-tui/src/panel/side/perf_tests.rs` (`fixture`): a large, realistic state for the tab,
   the way the existing ones are built (the biggest folder, the longest thread list, the live snapshot).
2. Add the tab's id to `BENCH_TABS` in `bench_guard_tests.rs`. The guard test fails when a registered view has no fixture
   or a fixture has no view.
3. Run `python3 tools/tab-perf.py render` and `idle` on the release build, and read the numbers at a load of 3 or less.
4. Add its budgets to `tools/budgets.toml [perf]` with the measured value in the comment, at about twice the measured
   p99 (render and app) and about twice the idle CPU and frames.
5. Heavy work goes off the UI thread through a channel, the way `homelab-feed` and `jobs-usage` do: the UI thread reads
   the latest result and never waits on I/O. A render must not read the disk, run `git` or wait on a lock.
6. Do not redraw while nothing changes. A tab's timer returns a deadline only while something animates, and
   `next_deadline` is `None` while the tab is hidden unless it has a reason to wake.

## Findings

- Inbox rendered in 9 to 15 ms a frame at 200 threads: every frame re-wrapped every thread's text. Fixed: the body (its
  lines, blocks and buttons) is cached and rebuilt only when its key changes (items or picks revision, width, list,
  show-done, all-days, selection, draft). The test `the_body_is_built_once_until_one_of_its_inputs_changes` counts the
  builds. 11,358 µs to 83 µs at 60x50 p99.
- Todo re-wrapped its 300 items every frame (1.1 ms). Fixed the same way: the rows are cached per width and cleared by
  `set_state`. 1,145 µs to 52 µs.
- The 2 Hz idle redraw is fixed (above). Causes: the prompt's git read drew on every read (`prompt-git`), the notes
  scan drew on every reply (`notes`), the Homelab clock drew once a second while hidden (`homelab`), and the git tab drew
  when its poll started and when it landed (`git`). Each now draws only when the shown value changed; a shown Homelab
  tab still ticks once a second for its ages.
- Homelab feed: one Prometheus poll every refresh interval while the tab is shown, one every 5 min while hidden
  (`spidair_homelab::Feed::set_shown`, `HIDDEN_REFRESH`). The UI checks the feed every 30 s while hidden, so the rail's
  badge follows a refresh within 30 s and draws only when the status changed.
- Open: the Jobs usage sampler runs for running jobs whatever tab is shown. Small, not gated.
- Open: `panel_host.rs` restores the saved side tab (`with_side_layout`) before the Homelab view is registered
  (`with_homelab`), so a saved `homelab` tab is not restored at start. Found while measuring the Homelab tab shown; not
  changed here.
- Open: the Homelab tab shown (1 Hz ages) is not in the pty table, for the restore reason above. Its once-a-second redraw
  is covered by `a_shown_tick_asks_for_a_redraw_once_a_second_and_nothing_sooner`.
- Open: the Files tab's tab-completion reads the folder on the UI thread on a key press. Small, not a frame cost.
