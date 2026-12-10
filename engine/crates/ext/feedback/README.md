# feedback (hand-owned, workspace member `ext-feedback`)

Port of `extensions/feedback/index.ts` (the `feedback` extension: the `feedback` tool, the `/feedback` command, and the
Forgejo filing). Hand-finished from the converter's draft (ext-port v3, `~/works/ext-feedback-draft/feedback/`).

- **Do not re-run `port.mjs` over this crate.** It overwrites `src/lib.rs` and `tests/replay.rs`. The hand files
  `src/report.rs`, `src/store.rs` and `src/tests.rs` would be left out.
- Workspace member at `engine/crates/ext/feedback` (not `engine/crates/ext-feedback`). `spidair-ext`, `spidair-guard`,
  `serde` and `serde_json` come from the workspace dependency table; `tempfile` is a dev-dependency.
  Run with `eb cargo nextest run -p ext-feedback`.

## Files

| File | Source | Notes |
| --- | --- | --- |
| `src/lib.rs` | `index.ts`: `install`, the tool, the command, the two handlers | `PortedExt`; host inputs below |
| `src/report.rs` | `index.ts`: the constants, `FeedbackEntry`, `issueTitle`, `issueBody`, `commentBody`, `listText`, `scrub`; `FEEDBACK_DEFAULTS` | pure; ISO timestamp from milliseconds (`iso_utc`) |
| `src/store.rs` | `index.ts`: `feedbackFile`, `appendEntry`, `readEntries` | std::fs only |
| `src/tests.rs` | (hand) | unit tests of every branch |

`_shared/config.ts` is not ported (`shared_config.rs` is dropped): the config is a host input (`with_config`), as the
`ext-away` pilot takes its state from the host.

## Host inputs

- **Config**: `PortedExt::with_config(FeedbackConfig)`. The default is `FEEDBACK_DEFAULTS`. The crate does not read
  `config.json` or `user-settings.json`.
- **Feedback file**: `$SPIDAIR_AGENT_DIR` (when set and not empty), else `$HOME/.config/spidair/agent`, plus
  `feedback.jsonl`. `with_file` gives another path.
- **Clock**: `with_clock(Fn() -> i64)`, milliseconds since the epoch. Default: the wall clock.
- **Tool call**: `feedback_tool(params, &ToolContext { session, model, cwd }, cx)`. `session` is the session file, or the
  id when there is none; `model` `None` reads as `unknown`. spidair-ext has no tool hook, so the host calls this.
- **Command**: `command("feedback", args, cx)`. The registry does not dispatch commands yet.
- **Events**: `session_start` resets the per-session count; `tool_result` sets `lastToolCallId` from `toolCallId`.

## Effects

- `RegisterTool { feedback }` and `RegisterCommand { feedback }`, once, on the first dispatch.
- `Notify { info }` with the `/feedback` list.
- One `FileIssue` per accepted report, after the line is written. The host does the Forgejo calls: it reads the token
  from `token_file`, lists the open issues labelled `feedback`, comments on the one with the same title, or else creates
  the label if missing and files the issue. The token is never in an effect (see `effect.rs`).

## Redaction

`spidair-guard` is used (no dependency cycle: it has no spidair dependencies; its regex and aho-corasick are already in
the workspace lock). `scrub` is `Redactor::new(empty).redact(text)`. It is wider than the TypeScript: it also hides the
value after a secret field key (`password=`, `api_key:`), so a report can show `[REDACTED:Generic Password Field]`.
The eight token shapes keep the TypeScript labels.

## Results

- `grep -c 'TODO(port' src/*.rs`: **196 before** (145 in `lib.rs`, 51 in `shared_config.rs`, the converter draft),
  **0 after**. Nothing is left for the README to explain.
- `eb cargo nextest run -p ext-feedback`: **27 unit tests pass**. No replay (see below).
- `eb cargo clippy -p ext-feedback -p spidair-ext --all-targets -- -D warnings`: clean.
- Production lines (gate counting, tests excluded): 377 (`lib.rs` 189, `report.rs` 141, `store.rs` 47).

## Replay: none

`replay-node.mjs` has no line form for a tool call, so the `feedback` tool body cannot be replayed. A scenario would
cover only `session_start`, `tool_result` and `/feedback`. The worktree also has no `node_modules` for the TypeScript
side, so no `expected.json` could be recorded from it. Coverage is the unit tests: argument checks, the session limit
and its reset, the `lastToolCallId` rule (set, empty, cleared), the write, the write failure, the issue effect layout,
the Forgejo URL, the clock, the scrub, the list (empty, grouped, last 20, bad lines), the command name, and the
registrations.

## Differences from the TypeScript

- **Forgejo HTTP**: not in this crate. The host does it. A failed or timed-out filing is not reported back, so the tool
  says `noted` where TypeScript said `noted (filed #N)`.
- **Invalid arguments**: an error result (`isError`) with nothing recorded and no count. Pi's TypeBox check rejects them
  before `execute`.
- **Write failure**: an error result (`feedback not saved`) and no issue filed. TypeScript threw.
- **Read failure** of the feedback file: `/feedback` shows `No feedback yet.`. TypeScript threw.
- **HOME**: `$HOME` only. Node's `homedir()` also reads the password database when `HOME` is unset.
- **Sort**: target names are compared by bytes (Rust), not by `localeCompare`. Non-ASCII and case-only differences can
  order differently.
- **Non-string `cost`** in a stored line: read as `undefined`. TypeScript printed the value.

## Residual risks

- Until the host implements `FileIssue`, reports stay in the local file only. Nothing warns about it.
- A filing that fails is silent. The local file keeps the report, so it is not lost.
- The per-session limit depends on the host sending `session_start`.
- The wider redaction can mark ordinary text that happens to match a field shape. The mark is safe, but a report may
  read oddly.
