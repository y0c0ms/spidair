# away pilot (hand-owned, workspace member `ext-away`, dir `crates/ext/away`)

Port of `~/projects/spidair-dev/extensions/away` (`index.ts`, `logic.ts`, `watch.ts`, and the `away` config namespace).

- **Do not re-run `port.mjs` over this directory.** It overwrites `src/lib.rs`, `tests/replay.rs` and the fixtures. The
  hand files `src/logic.rs`, `src/watch.rs`, `src/config.rs` and `src/tests.rs` would be left out.
- Generated with: `node engine/tools/ext-port/port.mjs ~/projects/spidair-dev/extensions/away --out engine/crates/ext/away --scenarios engine/tools/ext-port/scenarios`
- Workspace member (`engine/crates/ext/away`): the package fields and `[lints]` are inherited from `engine/Cargo.toml`;
  `spidair-ext`, `serde` and `serde_json` come from the workspace dependency table. Run with `eb cargo nextest run -p ext-away`.
  An `--out` outside `engine/crates/` gives a standalone crate instead (see `port-emit.mjs`).

## Files

| File | Source | Notes |
| --- | --- | --- |
| `src/lib.rs` | `index.ts` (`createAway`, `readAwayConfig`, the handlers, the command) | state in `PortedExt` |
| `src/logic.rs` | `logic.ts` | pure rules; same wording; `note` is not kept (never read in TS) |
| `src/watch.rs` | `watch.ts` | std::fs and `git for-each-ref` with a 10 s timeout; walk depth 4, 5000 entries |
| `src/config.rs` | `_shared/config.ts` `loadConfig`, `readAwayConfig` | std::fs on the same files, read at load and again on a watchdog look when a file's mtime or length changed; serde defaults for the raw keys |
| `src/tests.rs` | (hand) | active-branch unit tests; the replay never reaches them |
| `tests/replay.rs` | converter output, then hand-edited | the clock (`CLOCK_BASE_MS + i * CLOCK_STEP_MS` per line) and `command` returning `Option` |
| `tests/fixtures/` | `scenarios/away` | 209 lines (`events.jsonl`) and `expected.json` (Node replay), copied |

**Decision engine.** `on_settled` decides through the shared `spidair-loop` crate (`engine/crates/spidair-loop`, the
engine `/loop` uses too): away's todo-list rule is the engine's `plan` stop, the unchanged-progress rule is
`spidair-loop/src/stall.rs` with `MAX_UNCHANGED_ROUNDS` (still 2, so `did not change after 2 reminders` is
byte-identical), and the order of the checks after a yield (abort, pause, condition, plan, bound, stall, continue) is
`Engine::decide_after_yield`. Away keeps what is its own: the wording, its events, and the no-dialog policy (`ASK_REASON`
stays away-only; the engine's stall notice is not used). The Node replay parity fixtures and their expectations are
unchanged.

## Results

- TODO(port) lines: **227 before** (converter output, `grep -c "^\s*// TODO(port):"`; 228 with the header mention), **0 after**.
- Only `// HOST-READ:` comments remain for host reads (list below).
- `eb cargo clippy --all-targets -- -D warnings`: clean. `eb cargo fmt --check`: clean (the pilot crate was formatted).
- `eb cargo test`: 22 unit tests pass. Replay: **209 of 209 lines match, 0 diffs**, twice in a row.
- Earlier (before `set_has_ui`): 204 of 209 matched; the 5 `set_status` diffs were lines 1, 7, 10, 96, 167.
  - The 5 diffs were all `set_status` (key `spidair-away`, text null), from `setStatus(ctx)`, which returns early when
    `!ctx.hasUI`. Fixed by the `has_ui` host input (see below): the replay sets it per line from the line's
    `ctx.hasUI` (a boolean), else true. Line 7 (an `input` with no `ctx`) therefore gets true, as the Node mock does.
  - Before the hand changes of this round: 21 diffs. The `getBranch` reads (see item 1) are now recorded as
    `unsupported` effects at the TypeScript's call points, and the clock is per line, which removed the other 16.
- Replay clock: `PortedExt::with_clock(f)` takes any `Fn() -> f64`. The replay sets it to `CLOCK_BASE_MS + i * CLOCK_STEP_MS`
  before each line (the contract in `replay-node.mjs`), so the `since HH:MM UTC` texts match Node.

## Hand-port list (HOST-READ)

Each item is a read or a call that spidair-ext cannot give by itself. The port takes the fallback named here; `host` is
the spidair engine's `ExtHost` (`crates/spidair/src/ext_host.rs`), which answers the first two through the extension API.

1. **Todo list** (`ctx.sessionManager.getBranch()` + todo/list.ts `stateFromBranch`). Resolved: `Extension::set_todo_list`
   is the host input, and `ExtHost` hands away the session's task list before every event it dispatches
   (`ExtHost::set_todo_store`), which step 2 used to be for. Each place the TypeScript reads the branch still pushes
   `Effect::Unsupported { detail: "ctx.sessionManager.getBranch" }` (the replay records the same); the read itself is
   never faked.
2. **Watchdog timer** (`schedule`, `stopTicks`). Resolved: `Extension::tick` is the host's timer, and `ExtHost` ticks
   every `TICK` (5 min) while the session runs (`ExtHost::spawn_tick`).
3. **Bus** (`pi.events.on` for `spidair:jobs`, `spidair:swarm-count`, `spidair:usage-wait`). Resolved without a bus: `ExtHost`
   gives the running background jobs (async subagents are jobs too) and the provider wait before each settle and each tick
   (`Extension::set_running_jobs`, `Extension::set_usage_waiting`). A settle is held while a job runs that ends by itself. A
   `bash` job may be a server, so the agent is asked once per state of the list, and held after that. The three
   `pi.events.on` effects stay `Unsupported`, as the converter emits them.
4. **Dialog hook** (`globalThis.__spidairAway`, read by tools/patch-pi/away-dialogs.mjs). The port exposes
   `dialog_hook_active()` and `record_dialog(kind, title)`. The dialog patch itself is outside the port, and the engine
   has no equivalent yet: `ask_user_question` is refused by the tool call, but an approval dialog still waits.
5. **Tool execute** (`pi.registerTool` body). Resolved: `Extension::tools` carries the definition and `Extension::call_tool`
   the execute, and `ExtHost::tools` offers it to the model as one tool per entry.
6. **Status line** (`ctx.hasUI`, `ctx.ui.setStatus`). Resolved: `set_has_ui(bool)` is the host input (default true,
   set before each dispatch). `setStatus` pushes `Effect::SetStatus { key: "spidair-away", text }` at the three TypeScript
   call sites (session_start, turnOn, turnOff): `afk since HH:MM UTC` while away, `None` otherwise; nothing when false.
   The host must set `has_ui` from its handler context; the port cannot read it.
7. **`ctx.isIdle`** in the stall reminder. Taken as idle (the TypeScript's own `?? true` fallback). So `deliverAs: "steer"`
   is never used. `Effect::SendMessage` has no delivery field.
8. **`ctx.cwd`** (`watchCwd`). Resolved: the `cwd` of `Extension::set_session`.
9. **Message type and display.** `pi.sendMessage` takes `customType: "spidair-away"` and `display: true`; `Effect::SendMessage`
   has neither field, so the custom type is lost.
10. **`ctx.ui.notify`.** Pushed as `Effect::Notify` unconditionally: the handler context is assumed to have a UI.

## Away mode across an engine restart

The engine restarts itself into a rebuilt binary with an `exec` (`crates/spidair/src/restart.rs`), so nothing in memory
survives it. Away is one run across that: `PortedExt::carried_state` writes away on, `since`, the report's events and
the watchdog/stall counters as JSON, the old engine puts it in the session entry `engine_restart_state` before the
`exec` (every restart writes one, away off included: `awayOff`, with the report the agent has not had yet), and the new
engine hands it back through `Extension::restore_carried` before its first event. Only that restart's entry is read: the
newest one of the session, when no `engine_restart` marker comes after it, and `SPIDAIR_RESTARTED` names the commit that
wrote it. An older "on" state is never restored. The report at the end then counts the
work of both engines. `Extension::note` brings the host's own events into the same report (`host: engine restarted …`,
`host: restart failed: …`), and a failed hand-over also starts a turn, so an unattended run goes on instead of
stopping.

## Replay coverage

The replay (209 lines, `scenarios/away/events.jsonl`, merged from six hand segments and the two real sessions in
`segments/`) turns away on and off with the `/afk` command lines (COMMAND lines), so the active branches run through the
replay too. Branch names are those of `scenarios/README.md`, away section.

- Covered: A1 (off: input, tool_call, agent_settled, message_end do nothing; session_start sets the status), A2 (rpc
  input ignored), A3 (ask_user_question blocked while on, not while off), A4 (settled: aborted gets nothing; the todo
  request and the list nudge; the nudge once, then nothing), A5 (interactive input turns it off, `/afk` input ignored,
  report with `triggerTurn: false`), A6 (short replies counted; the gate runs, no reminder with no open items).
  `/afk` while on says "already on"; `/afk off` while off says "not on".
- Not covered by the replay: A4 held (jobs, subagents, usage limit: the bus channels are `pi.events.on`, not delivered
  by the mock); A4 nudges with open items, rests, stalls, done and blocked endings and A6 reminder (need a non-empty
  todo list; `ctx` cannot carry it, the branch read is unsupported); A7 timer (no host clock event); the config keys (the
  replay sets no config files). These are covered by `src/tests.rs` (see below).
- `src/tests.rs` covers the uncovered branches: the ask block and the return report, the held run, the watchdog timing
  (45 min, escalation, todo change as progress, usage hold), the flood gate with open items, the dialog hook record,
  the failure words. Those expectations come from the TypeScript rules, not from a Node run.

## Watchdog inputs (engine, 2026-12-05)

- **Config.** `readAwayConfig` runs at load and again on a watchdog look when `away.watchPaths`, `watchRepos` or
  another key of the two files changed (mtime or length of each file; `config.rs`, `ConfigFiles`).
- **Running background jobs.** The host hands them over on each settle and tick (`Extension::set_running_jobs`, `ExtHost::tick`).
  A job's progress is the total size of its files (`Job::logs`: a bash command's output log, a subagent run's session
  file). A job that is no longer running drops out of the watch. The reminder lists the running jobs before the wording.
- **Model provider.** An assistant reply that ends with `stopReason: "error"` is a failed request; a reply that ends
  otherwise ends the streak. While a streak lasts, the reminder names the provider and its last error (first line) and
  since when, in place of "no progress". The report's watchdog event says the same.

## Residual risks

- With the host items above unwired, away mode is a shell: it turns on and off, but never sees planned work or the bus,
  and never reminds. Items 1 and 2 matter most.
- Clock: `Date.now` is the system clock (`PortedExt::new`). Tests and the replay use `with_clock`. The replay follows the
  deterministic clock of `replay-node.mjs`; the unit tests use a thread-local clock.
- `ctx.hasUI` is a host input (`set_has_ui`), default true. A host that does not call it on each dispatch gets the
  status line written on every handler (the TypeScript's interactive case). The replay sets it per line.
- `command` returns `Option<Value>` (the trait's). The replay compares `returns` as the Node side does: none for `/afk`.
  Unknown command names are not dispatched; the Node side records an error for them. No scenario has one.
- Machine-dependent reads: the default subagent run folders (`PI_SUBAGENTS_TEMP_ROOT`, or `/tmp/pi-subagents-uid-<n>`) are
  read on each watchdog look. The uid is read from `/proc/self/status` (Linux). On other Unix systems the scope falls
  back to the user name, which differs from Node's `uid-<n>`. Tests pin `watchSubagentDirs` to `[]` for this reason.
- `JSON.stringify` key order: serde_json sorts object keys, so the `ask` text can differ in key order from Node.
- `Number()` edge cases: JS reads `0x10` as 16; the port reads it as NaN. Config values like that fall back to 45 min.
- String lengths are counted in chars, not UTF-16 units (the 80-char short-reply rule and the 200/120 cut-offs). Only
  non-BMP text differs.
- `NODE_TEST_CONTEXT` is honoured for the user-settings path, as in the TypeScript. It is never set under cargo.
- `Cargo.lock` is the workspace lock at `engine/Cargo.lock`. `target/` is ignored by `engine/.gitignore`.
