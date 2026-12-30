# herdr port (hand-owned, `crates/ext/herdr`, package `ext-herdr`)

Port of `~/projects/spidair-dev/extensions/herdr` (`index.ts`, `reporter.ts`). Inside herdr it reports the spidair
state (`idle`, `working`, `blocked`), the resume command and the presentation (title, display name, context and cache
tokens) to the herdr binary, and writes a pane file that the sesync bridge reads. Outside herdr it does nothing.
While an answer to a spoken message is written, its spoken line goes to a second file (`src/spoken.rs`,
`docs/engine/changes/2026-12-26-spoken-live.md`).

Started from `node engine/tools/ext-port/port.mjs extensions/herdr --out engine/crates/ext/herdr` (draft: 341 TODO
lines). Hand-owned since then. **Do not re-run `port.mjs` over this directory**: it overwrites `src/lib.rs`.

## Files

| File | Source | Notes |
| --- | --- | --- |
| `src/lib.rs` | `index.ts` (`createHerdrExtension`, the handlers) | state in `PortedExt`; the handlers, `tick`, `on_bus`, host setters |
| `src/reporter.rs` | `reporter.ts` | pure: env gate, argv builders, `clean`, resume argv, pane record JSON |
| `src/agents.rs` | `index.ts` `percentOf`, `parseAgents`, `formatAgents` | exported by the TypeScript; nothing in the extension calls the two list helpers |
| `src/platform.rs` | `reporter.ts` `writePaneFile`, `removePaneFile` | the only file-system I/O; atomic replace, errors ignored |
| `src/tests.rs` | (hand) | unit tests of every branch, each naming its rule |

## Results

- TODO(port) lines: **341 in the draft**, **0 after** (`grep -c 'TODO(port' src/*.rs`).
- `eb cargo nextest run -p ext-herdr`: 41 unit tests pass. No replay: see below.
- `eb cargo clippy -p ext-herdr --all-targets -- -D warnings`: clean.
- Line coverage (`cargo llvm-cov`, ext-herdr files): lib.rs 97.6%, reporter.rs 99.4%, agents.rs 100%, platform.rs 100%.
- Production lines 637 (gate counting), budget 765 (+20%, rounded up).

## Replay: not run

`extract-scenarios.mjs` supports only `away`, `thinking-guard` and `loop-guard`, and no recorded Pi session holds herdr
events that it could scrub. The herdr handlers only act inside herdr, so a replay without a herdr environment is empty.
Every branch is covered by `src/tests.rs` instead. A replay needs the extractor extended first (open item).

## Host contract (HOST-READ)

Each item is a read or a call that spidair-ext cannot give today. The port takes the fallback named here.

1. **Session facts** (`ctx.sessionManager.getSessionId()`, `getSessionFile()`, `ctx.model`, `pi.getSessionName()`). The
   host hands the session id and file over with `Extension::set_session` before each event (filled by spidair's
   `ExtHost`, from the session in place). The host sends `EventName::SessionSwitch` after an in-process switch (`/new`,
   `/fork`, `/clone`, `/resume`, `/tree`). The port then sends `pane report-agent-session` (id, file, resume argv) and
   rewrites the pane file. The model comes with the session facts (`ExtHost::set_agent_model`, at start and on a session switch; a
   mid-session `/model` change reaches the port at the next start or switch). `pi.getSessionName()` still comes from
   `set_host` only (not filled by spidair yet). Without a session id the states are
   reported without a resume command and no pane file is written.
2. **Timers** (`metaTimer`, the trailing metadata report). The host calls `tick()` about once a second. Without it the
   last throttled metadata update of a window is never sent.
3. **Process runner**. Herdr commands are `Effect::RunProcess { program, args, timeout_ms: 2000 }`, pushed in order. The
   host runs them one at a time, discards output, kills after the timeout, ignores failures. The TypeScript's latest-only
   queue per lane is not kept: every change is sent, in order. `seq` still orders them in herdr.
4. **Quit drain**. On `session_shutdown` with reason `quit` the release is pushed last. The TypeScript waited up to 2 s
   for it; the host must flush its `RunProcess` queue before the process exits.
5. **Bus** (`pi.events.on` for `spidair:ctx` and `spidair:cache-stats`). The host calls `on_bus(channel, data, cx)`.
6. **Subscriptions**. `handles()` is true only inside herdr (`HERDR_ENV=1`, `HERDR_BIN_PATH`, `HERDR_PANE_ID`); the
   environment is read once in `PortedExt::new`.
7. **Idle means the operator's turn** (`defer_idle`, `set_quiet`; not in the TypeScript). Herdr's `working` to `idle`
   is what notifies the operator (herdr, and whatever watches its panes; the engine itself sends no push), so a settled run alone is not
   `idle`. The host (`ExtHost::watch_quiet`) says `quiet` after three calm looks 500 ms apart: no run, background job,
   queued or running subagent run, usage-limit resume or `/loop` round. Until then the pane stays `working`; a dialog is
   still `blocked`. While an approval, question or plan dialog of the agent's is open the host sends `ui_prompt_start`
   (the pane says `blocked`: a background subagent's approval would otherwise leave it `working` and unnoticed). A restarted
   engine reports no state until the first verdict, so a restart that continues the run
   shows no `idle` in between. A background job that never ends (a dev server) keeps the pane `working` until it is cancelled.

## Behaviour notes

- Clock: `Clock` is a `Box<dyn Fn() -> u64>` in milliseconds (`Date.now`); `PortedExt::default()` uses the wall clock.
- `pid` defaults to the process id; the pane file name is the pane id with characters outside `[A-Za-z0-9._-]` replaced
  by `_` per UTF-16 unit, as the TypeScript does.
- The 64-argument limit of `resumeArgv` is not in the port: its argv has at most five entries, so it cannot be reached.
