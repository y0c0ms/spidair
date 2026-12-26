# Replay scenarios (away, thinking-guard, loop-guard, test-scope-guard, compaction-guard)

Event streams for `replay-node.mjs` and the copy step of `port.mjs`. Format: one JSON object per line,
`{"event": "<wire name>", "payload": {...}, "ctx"?: {...}}` (EXT.md section 8). Each line is one event.

Layout per extension:

- `<ext>/segments/*.jsonl`: one file per segment. Every segment starts with `session_start` and resets the extension's
  state on its own (both extensions reset in `session_start`).
- `<ext>/events.jsonl`: the segments concatenated in file-name order (`hand-*` before `real-*`). Built by:
  `node engine/tools/ext-port/extract-scenarios.mjs --merge engine/tools/ext-port/scenarios/<ext>`
- `<ext>/expected.json`: `replay-node.mjs` run on the TypeScript extension (the reference). Never written by hand.
  Config-reading extensions (away, thinking-guard, loop-guard) are replayed with `SPIDAIR_CONFIG` set to
  `config/spidair.config.json` and `SPIDAIR_USER_SETTINGS` set to a path that does not exist, so the operator's own files
  cannot change the result. `compaction-guard` and `test-scope-guard` read no config.

## Extractor

```
node engine/tools/ext-port/extract-scenarios.mjs --ext away --out scenarios/away/segments/real-1.events.jsonl [--max-sessions N]
  [--skip K] [--max-runs N=2] [--max-events N=200] [--sessions-dir <dir>=~/.config/spidair/agent/sessions]
```

- Stdout: a JSON report (counts and the scrub stats). It never prints message text, input or credentials.
- Session selection: top-level Pi session files (entries with `type`; subagent child logs with `recordType` are
  skipped), sorted by path. A session qualifies when it has a tool call, two assistant replies and two user messages,
  and its first run ends inside the event cap. `--skip K` passes over the first K usable sessions.
- Cut: the segment ends after `--max-runs` runs (after the Nth `agent_settled`), and never past `--max-events`.
  It always ends on a run boundary.
- The session `id` for the segment is `sha256(relative path)`, not a raw path or the session id.

## Event mapping (Pi order, from the entry sequence in file order; branches are not followed)

- session header -> `session_start {reason:"startup"}` with ctx `{hasUI, isIdle, cwd:"/work"}`.
- user message -> `input {text, source:"interactive"}`, `before_agent_start {messageType:"user"}`, `agent_start`,
  then `message_start`/`message_end` with the scrubbed content. `input.text` is a placeholder, except a leading
  slash-command word (`/afk`), which is kept because the extension branches on it.
- assistant message -> `turn_start` (first in a turn), `message_start`, `message_update {thinking_end}` if it has a
  thinking block, `message_end {role, content, stopReason, provider, model}`, then one `tool_call {toolName, toolCallId,
  input}` per tool call.
- tool result -> `tool_execution_start`, `tool_result`, `tool_execution_end`, `message_start`/`message_end` (role
  toolResult). `turn_end` after the last tool result of a group.
- assistant reply with no tool call -> `turn_end`, `agent_end`, `agent_settled {aborted}` (aborted = stopReason
  "aborted").
- `model_change` -> `model_select {provider, modelId}`. `thinking_level_change` -> `thinking_level_select {previous,
  level}` (previous is null before the first change).
- `compaction` -> `session_before_compact`, `session_compact`. End of file -> `session_shutdown`.
- Not mapped: `custom_message`, `custom`, `session_info`, `context_edit`, `usage`. They are extension-side entries or
  bookkeeping, not Pi host events in this set.
- Recorded thinking text has no deltas, so the stream has only `thinking_end`. The thinking-guard delta and loop
  paths come from the hand-written streams.
- Filter: only the events the extension subscribes to are written (`EXT_EVENTS`, from the `pi.on(` names in
  `extensions/<ext>/index.ts`): away = session_start, session_shutdown, message_end, tool_call, agent_settled, input;
  thinking-guard = session_start, session_shutdown, before_agent_start, message_start, message_update, message_end,
  agent_settled; loop-guard = session_start, input, turn_start, message_start, message_update, tool_call, tool_result,
  turn_end, agent_settled.
- Not extracted: test-scope-guard and compaction-guard. test-scope-guard has no run boundary in its subscriptions (the
  extractor needs `agent_settled`), and the scrub turns every bash command into `xxxxxxxx`, so no recorded session can
  reach its suite test. compaction-guard: the extractor writes `session_before_compact` with no `preparation`, which
  makes the TypeScript throw; a recorded compaction would only test that error. Both are covered by hand streams.

## Scrub rules

Copied from `engine/crates/spidair-session/tests/scrub.mjs`, with changes noted:

1. Every string value becomes `x` repeated min(length, 8). Empty stays empty. (scrub.mjs rule.)
2. Keys stay. Numbers, booleans and null stay.
3. Structural names stay: `type, role, customType, provider, model, modelId, api, stopReason, toolName, name,
   thinkingLevel, level, previous, kind, source, messageType, reason, mimeType, version, timestamp, isError, aborted`.
   A kept value must match `^[A-Za-z0-9_.:/+-]{1,64}$`; otherwise it is scrubbed (counted as `keepRejected`).
   Not inside a tool call's `input` or `arguments` and not in a message's `content`: `name` and `source` are the user's
   words there. All that stays of a content block is its `type` and, for a tool call, the tool's `name` and the hashed `id`.
   A key in there that is not a plain word (a letter or `_`, then up to 39 letters, digits, `_`, `-`) becomes `key-` + 12 hex.
4. Id fields are replaced by `id-` + 12 hex of sha256 (scrub.mjs renumbered them as `id1`, `id2`; the hash is stable
   across runs and does not depend on order). Fields: id, parentId, toolCallId, firstKeptEntryId, targetId, fromId,
   responseId, providerPromptCacheKey, parentSession.
5. Arrays keep their first 4 items (scrub.mjs). Objects deeper than 6 levels become `{}` (scrub.mjs).
6. `cwd` is `/work` (scrub.mjs sets the session header cwd the same way).
7. Self-check: after mapping, every string in every mapped line (including lines the extension does not subscribe to)
   must be `""`, a placeholder `x{1,8}`, a hash, a kept identifier under a KEEP key, or a literal the extractor writes
   (`event`, `cwd`, `text` as a command word, `reason`, `source`, `messageType`, `previous`). Anything else is a
   leftover. The writer refuses to write when the count is above zero. The report field `leftover` is that count and
   is 0 in every run used here. Tool arguments and message content are checked with the stricter rule of point 3.

Report fields: `scrubbedStrings`, `keptIdentifiers`, `keepRejected`, `hashedIds`, `arrayItemsDropped`,
`deepObjectsDropped`, `leftover`. Counts cover the whole mapped session, before the extension filter and the cap.

Not scrubbed, by design: object keys that are plain words (they are tool schema names), the event names, and numbers (durations, counts).
Hand-written streams are authored for the test (synthetic text, no session content). They use `x` runs for thinking
length, which is longer than 8. thinking-guard reads only the length, for its note.

## away: branches (extensions/away/index.ts, logic.ts; read-only)

Config: namespace `away`, read once when the factory loads (`readAwayConfig`). Layers: defaults, then
`$SPIDAIR_CONFIG` (else `~/.config/spidair/config.json`), then `$SPIDAIR_USER_SETTINGS` (else
`~/.config/spidair/user-settings.json`); the user layer wins per key.
Keys: `stallMinutes` (45; a positive number), `watchRepos` ([]; empty means the session cwd), `watchPaths` ([]),
`watchSubagentDirs` (unset means the async-runs root and `nested-subagent-runs` if they exist).

State: `st.active` (the flag). Off to on: the `afk` tool, or `/afk [note]` (`turnOn`: starts the 5-minute watchdog,
sets status). On to off: `/afk off` or `/afk back`, or the first `input` with `source: "interactive"` that does not start
with `/afk` (`turnOff`: report, status cleared, watchdog stopped).

Branches:
- A1 off: `input`, `tool_call`, `agent_settled`, `message_end` do nothing; `session_start` sets the status (`hasUI`).
- A2 off: non-interactive `input` (source rpc) is ignored.
- A3 on: `tool_call` for `ask_user_question` is blocked with the reason text.
- A4 on, `agent_settled`: held while jobs or subagents are running or the usage limit holds; otherwise `onSettled`:
  asks for a todo list when none (once per away period); rests when no item is open or all are blocked/done; nudges
  with the open items; stops after 2 unchanged nudges. An aborted run gets nothing.
- A5 on, `input` interactive: turns off and sends the report (`triggerTurn: false`). `/afk` input is ignored.
- A6 on: `message_end` counts short replies to subagent notices; 10 in a row bring the stall reminder forward.
- A7 timer (not an event): every 5 min, a stall reminder after `stallMinutes` with no progress signal change; usage
  wait holds the clock.

Replay notes (away):
- Turn on in a stream is the COMMAND line `{"command":"afk","args":"<note>"}` (`args: "off"` turns it off). A `/afk`
  input event does not turn it on (the TS does not read it that way).
- The state is NOT reset by `session_start` (the TS only sets the status there). It lives for the whole replay process, so
  every segment that turns away on must turn it off again before its end (`afk off` or an interactive input). The
  segments are merged in one process, so an unclosed one changes the next.
- `ctx` in a line is plain data. `ctx.sessionManager.getBranch()` is a stub that returns nothing, so the todo list the
  extension reads is always empty. Every `ctx.sessionManager.getBranch` effect in `expected.json` is that read.
- Wall clock: the status text and the turn-off report contain `since HH:MM UTC` from `Date.now()`. `expected.json` is
  stable within one minute only. The on-segments use `hasUI: false` so that the status effect is absent.

### away coverage (segments in scenarios/away/segments, merged in file-name order)

| segment | lines | covers |
|---|---|---|
| hand-away-active-idle | 9 | A1 on-state via command, A3 blocked, A4 list nudge, A5 input turn-off with report, A1 after |
| hand-away-off | 10 | A1 off, A2 rpc input ignored, A3 not blocked while off, `/afk` input while off |
| hand-away-on-ask | 9 | A3 blocked, non-ask tool not blocked, `/afk` again while on ("already on"), A4 list nudge once, `afk off` |
| hand-away-on-flood | 46 | A6 counter: 9 short, a long reply resets, 9 short, a tool-call reply is not counted, the 10th short reply reaches the gate (no reminder: no open items) |
| hand-away-on-input-off | 11 | A2 rpc ignored, A5 `/afk` input ignored, A3 blocked while on, A5 input turn-off with report, A3 not blocked after, `afk off` when off ("not on") |
| hand-away-on-settle | 10 | note in the rules message, A4 aborted run gets nothing, A4 list nudge once, then nothing (asked already) |

Not covered by the replay, and why:
- A4 held (jobs, subagents, usage limit): the `spidair:jobs`, `spidair:swarm-count`, `spidair:usage-wait` channels are read
  with `pi.events.on`, which the mock does not deliver.
- A4 nudges with open items, rests, stalls, done and blocked endings: need a non-empty todo list, which `ctx` cannot carry
  (see the note above). A6 reminder: same cause.
- A7 timer: no host clock event. The 5-minute interval is a real `setInterval` (unref'd) that a replay never waits for.
- Config keys (`stallMinutes`, `watchRepos`, `watchPaths`, `watchSubagentDirs`): read at factory load from
  `$SPIDAIR_CONFIG` and `$SPIDAIR_USER_SETTINGS`. The replay sets neither, so the defaults always apply.

## thinking-guard: branches (extensions/thinking-guard/index.ts, detect.ts; read-only)

Config: namespace `thinking-guard`, read at every `session_start` (`loadConfig`, same layers as away).
Keys: `enabled` (true), `maxThinkingTokens` (null; a positive number enables the budget), `loopCheckEveryChars` (2000),
`maxInterventions` (2), `loopUniqueNgramRatio` (0.3, in (0, 1]). Invalid values fall back to the default.

State: `cfg.enabled`, `turnInterventions`, `sessionInterventions`, `lengthSteered`, `steerQueued`, `steerInFlight`,
the response watch (`resp`), `thinkingActive`.

Branches:
- T1 `enabled` false: every message handler returns early. Not reachable by a stream (config only).
- T2 thinking deltas: publish to `spidair:thinking` (throttled to 250 ms of wall clock); `thinking_end` publishes at once.
- T3 loop warn: `LoopWatch` finds a loop (block, sentence, cycle, or low 5-gram variety) -> `ctx.abort()`, notify
  "Stopped and steering the model", steer queued.
- T4 cap block: the loop found after `maxInterventions` in one turn -> abort and notify "Stopped. The 2 interventions for
  this turn are used up." with no steer.
- T5 steer run: `agent_settled` with a queued steer -> `sendUserMessage`; the resulting `before_agent_start`
  (messageType user) does not reset the per-turn cap.
- T6 a user run (`before_agent_start`, not a steer) resets the per-turn cap and `lengthSteered`.
- T7 output limit with only thinking (`message_end`, `stopReason: "length"`): steer once per turn; the second one
  notifies "Not steering again this turn."
- T8 token budget (`maxThinkingTokens` set): intervene when the estimate is over it. Not reachable by a stream
  (config only).
- T9 `thinking_level_select`: not subscribed by this extension; no branch. Kept in one stream as a contract check.
- `/thinking-guard` (command): not an event; not reachable.

## Coverage

| file | lines | covers |
|---|---|---|
| away/segments/real-1.events.jsonl | 71 | real session: 2 runs, tool calls, two settles (A1: off, no effect; no ask_user_question in this session) |
| away/segments/real-2.events.jsonl | 43 | real session: 2 runs, tool calls, two settles (A1) |
| away/segments/hand-away-off.events.jsonl | 10 | A1, A2 (rpc input), A3 (ask_user_question while off, not blocked), `/afk` input while off |
| away/segments/hand-away-active-idle.events.jsonl | 9 | A1 on via `afk` command, A3, A4 list nudge, A5 input turn-off (see the away coverage table) |
| away/segments/hand-away-on-ask.events.jsonl | 9 | A3, A4, `/afk` while on (see the away coverage table) |
| away/segments/hand-away-on-flood.events.jsonl | 46 | A6 counter and gate (see the away coverage table) |
| away/segments/hand-away-on-input-off.events.jsonl | 11 | A2, A3, A5 (see the away coverage table) |
| away/segments/hand-away-on-settle.events.jsonl | 10 | A4 aborted and list nudge (see the away coverage table) |
| thinking-guard/segments/real-1.events.jsonl | 102 | real session: message_start/update/end, 2 runs, settle (T2 thinking_end publish) |
| thinking-guard/segments/real-2.events.jsonl | 63 | real session (T2) |
| thinking-guard/segments/hand-tg-normal.events.jsonl | 8 | T2 with thinking under budget: publish, no intervention |
| thinking-guard/segments/hand-tg-loop-warn-cap.events.jsonl | 168 | T3 (run 1 warn), T5 (run 2 steer, cap not reset), T4 (run 3 cap block, no steer), T6 (user run resets) |
| thinking-guard/segments/hand-tg-length-steer.events.jsonl | 17 | T7 (steer once, then the no-steer note), user run resets |
| thinking-guard/segments/hand-tg-level-change.events.jsonl | 9 | T9 contract only |

Not covered by any stream: away A7 (timer), away config keys, the away todo-driven nudges (see the away coverage table), thinking-guard T1 and T8 (config).

## loop-guard: branches (extensions/loop-guard/index.ts, logic.ts; read-only)

No config is read by the replay defaults (`loadConfig("loop-guard", DEFAULTS)`: the bundled config and DEFAULTS agree).
State is per session and reset by `session_start` and by a non-extension `input` (interactive or rpc).

Handlers and branches:
- session_start: reset. Executed at each segment start; its effect is only visible when a previous segment left state.
- input: `source` "extension" does not reset (hand-g: a third identical call still steers); "interactive" resets (hand-g:
  the count restarts); "rpc" resets (hand-a, no visible effect).
- turn_start: new turn state (text hits, once-per-turn flags, keys).
- message_start: assistant starts a text watch; user does nothing (hand-a).
- message_update: non-`text_delta` returns early (thinking_delta, hand-a). `text_delta`: no finding (hand-a); finding
  steers once per turn (hand-f, detection 1); the second detection aborts (`ctx.abort`, hand-f, detection 2).
  The `textLoop: false` branch is config-only (not hit).
- tool_call: refused calls return `{block, reason}`: repeat block (hand-b), stop (hand-b, count 8+), error block (hand-c),
  broken-args block (hand-d), monologue block (hand-e), cycle block (hand-e), edited-repeat text (hand-c); a poll is
  never blocked (hand-d). Steers from the cycle check and the stop rung are queued (hand-b, hand-e).
- tool_result: blocked results are ignored (hand-b, hand-c); a duplicate call in one turn is not counted (hand-b); unknown toolCallId ignored (hand-g stray);
  repeat steer at the steer rung (hand-b, hand-c, hand-d broken); error steer at the third error (hand-c), error count
  cleared by a success of the same call (hand-g); poll steer once at 30 identical outputs (hand-d); a changed poll
  output restarts it (hand-d `pq status`).
- turn_end: a poll-only turn is not scored (hand-d, 31 polling turns with text); empty text resets the monologue (hand-a);
  monologue steer at the third identical reply (hand-e); queued steers held while an armed text-loop run is not resumed
  (hand-f, X); queued steers flushed otherwise (hand-b, hand-f Y, Z).
- agent_settled: not armed returns (hand-a); armed with steers resumes once per user turn with `triggerTurn: true`
  (hand-f, X and Z); armed with no steers returns (hand-f, Y).

logic.ts, not hit by a stream:
- Cycles of 3 to 5 calls (only length 2 is hit). `cycleId` rotation is evaluated, but only one cycle identity appears.
- Poll markers `pq result`, `until `, `subagent status` (only `sleep` and `pq status` are used).
- Text chunk rule (`textChunkAt`, the 50-char repeat): the sentence rule is the only text rule hit.
- `observe` rung (`observeAt`): writes a log line only. Not observable in `expected.json`.
- `textOf` for non-array content, `assistantText` for string content; labels longer than 160 characters (`short`).
- Config keys other than the defaults (`enabled: false` returns nothing; `textLoop: false`; any other threshold).

## test-scope-guard: branches (extensions/test-scope-guard/index.ts; lib/subagents/long-tests.mjs; read-only)

- tool_call: not `bash` returns (hand-b n1); `bash` with no command or a non-string command (hand-b n2, n3);
  a suite run with no filter records the pending note (hand-a, most lines); a filtered run records nothing (hand-a).
- tool_result: no pending note returns nothing (hand-b ghost and the second `e1`); a pending note appends one text block
  to the old content (hand-a, all hits), also when `isError` is true (hand-a `output 0`, hand-b `e1`).
- long-tests: the six forms (npm test, vitest, jest, cargo test, pytest, go test ./...) with their filters; wrappers
  `time`, `FOO=1` assignments, `npx`, `pnpm exec`, `uv run`, `python -m`, `bunx`; `&&` splits; quoted text is not a run.
  Not hit: `py.test`, `pnpx`, `poetry run`, `cargo t`, `vitest watch`, `jest -o`, `;`, `|` and `||` separators.

## compaction-guard: branches (extensions/compaction-guard/index.ts, digest.ts, notes.ts; read-only)

Handlers (`ctx.sessionManager.getBranch` is a stub that returns nothing; see the note in away):
- session_start: reset (hand-b after a compaction: the next threshold runs, not cancelled).
- turn_end: not counted before the first compaction (hand-b); counted after it (hand-b).
- session_before_compact: threshold within 4 turns after a compaction is cancelled (hand-b); manual and overflow are
  never cancelled (hand-b); threshold at 4 turns runs (hand-b); a fresh session runs (hand-a, hand-b).
  Result: `compaction` with `firstKeptEntryId`, `tokensBefore`, `details {source, reason}`.
- digest.ts: head with and without `previousSummary` (hand-a truncated at 600, hand-d); request lines with text and parts
  (hand-a, image part dropped); empty request skipped (hand-d); request budget (hand-d, "30 oldest omitted"); long request
  truncation (hand-d request 1); files touched with read/edit and `path`, `file_path`, `filePath`, blank `path` (hand-d),
  re-touch moves to the end (hand-d); cancelled calls (no result) with a file, a command and name-only labels, and the
  "earlier omitted" count (hand-a, hand-d); last command with output, with empty output (hand-e), and with a long command
  (hand-d); tools sorted by count then name (hand-a, ties); no request header with no request (hand-e).
- notes.ts: todo state with items and the "(+N more items)" cut (hand-a, hand-e); decisions per turn with the head line
  and up to eight list items; fenced code skipped (hand-a); numbered items (hand-a); an errored reply skipped (hand-a);
  custom entries skipped (hand-a); dedupe across turns (hand-a); entries after `firstKeptEntryId` are not used (hand-a);
  `firstKeptEntryId` not on the branch, so all entries count (hand-e); the 1500-character budget (hand-e).
- session_compact: no `compactionEntry.id` returns (hand-a, hand-b); an id with no branch returns (hand-b).
- context: no compaction summary (hand-c); a summary that is not a string (hand-c); a summary that already has notes
  (hand-c); a summary with no matching compaction on the branch: empty text, cached per summary (hand-c, one miss,
  one cache hit, one new key).

Not hit (the mock cannot carry a function, and `ctx.sessionManager.getBranch` is one):
- session_compact with a branch: `notesFor` stores the notes entry (`appendEntry`, `spidair-compaction-notes`).
- context with a branch: the stored notes are appended to the summary (the non-empty `text` path).
- `storedNotes` and `lastCompactionIndex` loops (they run only on a branch).
- The head line with no prose (a reply that is only list items): `headLine` returns "".

## Coverage (loop-guard, test-scope-guard, compaction-guard)

| file | lines | covers |
|---|---|---|
| loop-guard/segments/hand-a-session-input.events.jsonl | 16 | session_start, input (extension, rpc, interactive), thinking_delta early return, monologue reset, agent_settled not armed |
| loop-guard/segments/hand-b-repeat-ladder.events.jsonl | 44 | repeat observe, steer (3), block (5..7), stop (8, steer and block, 9..10), duplicate call in one turn |
| loop-guard/segments/hand-c-restart-edit-error.events.jsonl | 90 | changed result restart, repeat steer, edited-repeat steer, error steer (3), error block (5), blocked results ignored |
| loop-guard/segments/hand-d-broken-poll.events.jsonl | 162 | broken args steer (2) and block (3, 4), poll steer once at 30 (31 polls), changed poll restart, poll turns not scored, a non-poll bash call is not a poll (once) |
| loop-guard/segments/hand-e-monologue-cycle.events.jsonl | 64 | monologue steer (3) and block (5), cycle of 2 steer (3) and blocks (5, 6) |
| loop-guard/segments/hand-f-text-loop.events.jsonl | 26 | text loop steer, abort, held steer, resume once per user turn, second loop in a turn (no resume), resume flag reset by input, thinking_delta early return |
| loop-guard/segments/hand-g-canon-reset.events.jsonl | 45 | key canonicalisation (argument order), volatile result text normalised (time, duration, pid, /tmp), extension input does not reset, interactive input resets, error count cleared by success, stray result |
| loop-guard/segments/real-1..3 | 140, 84, 117 | real sessions, scrubbed: turn, message, tool, settle events. Their repeats come from the scrub (all inputs are `xxxxxxxx`), so their steers are not realistic loop evidence |
| test-scope-guard/segments/hand-a-forms.events.jsonl | 65 | every suite form and wrapper, filtered and unfiltered, pending pairing with error results |
| test-scope-guard/segments/hand-b-pairing.events.jsonl | 11 | non-bash call, no or non-string command, error result patched, stray result, second result of a pending call |
| compaction-guard/segments/hand-a-digest-notes.events.jsonl | 5 | threshold digest with notes (todo, decisions, fenced, numbered, errored, custom, dedupe, kept-tail split), cancelled calls, files, last command, tools, session_compact without id, context hook (no summary) |
| compaction-guard/segments/hand-b-cancel-turns.events.jsonl | 16 | cancel within 4 turns, manual and overflow not cancelled, 4 turns runs, session_compact with and without id, session_start reset |
| compaction-guard/segments/hand-c-context.events.jsonl | 7 | context: no summary, non-string summary, summary with notes, cache miss and hit, new key |
| compaction-guard/segments/hand-d-digest-limits.events.jsonl | 3 | request budget omission, long request, previous summary cut, file cap and re-touch, cancelled cap, long command, blank values, empty request |
| compaction-guard/segments/hand-e-notes-limits.events.jsonl | 3 | no request header, last command without output, todo cut, notes budget, notes with no kept id |

Not covered by any stream: loop-guard config-only branches and the logic.ts items listed above; test-scope-guard
separators and the forms listed above; compaction-guard notes storage and the context injection (see the list above).

## Residual risks

loop-guard, test-scope-guard, compaction-guard:

A. The loop-guard recorded segments are scrubbed: every input and result is `xxxxxxxx`, so distinct calls look identical
   and the repeat rules fire on artifacts. They prove the event order and the reference result, not loop behaviour. The
   hand streams carry the behaviour.
B. Text-loop coverage is hand-written only. Recorded text has no `text_delta`. The text chunk rule is not hit.
C. loop-guard config (`enabled`, `textLoop`, thresholds) is read from files at factory load. The default export is the
   only entry the replay has, so a config fixture needs a replay-time env or a different harness.
D. The replay mock cannot carry a function. `ctx.sessionManager.getBranch` is therefore a stub that returns nothing, so
   compaction-guard's notes storage (`appendEntry` of `spidair-compaction-notes`) and the context injection of stored
   notes are not replayed. The `unsupported ctx.sessionManager.getBranch` effects in its `expected.json` are that stub.
   Closing this needs the replay to supply a branch (for example a `branch` member on the line ctx), which is a change to
   `replay-node.mjs`, outside this task.
E. compaction-guard has no recorded segment: the extractor writes `session_before_compact` without `preparation`.
   Real compaction behaviour (threshold churn in a real session) is covered only by the hand streams.
F. test-scope-guard has no recorded segment (see the Extractor section). Its note lands in the tool result, so a real
   run's suite detection cannot be checked against a real session.
G. Timing: loop-guard reads `Date.now()` only (pinned by replay-node). Its poll steer text reports minutes from that
   clock; `expected.json` is deterministic. No `new Date()` and no random values in these three extensions.

Earlier extensions:

1. (Away, resolved) Turn-on runs through the registered `/afk` command: COMMAND lines reach it. The `afk` tool is not
   called by the replay (tools are not run). Remaining away gaps are listed in the away coverage section. Wall-clock text
   in away effects (`since HH:MM UTC`) makes `away/expected.json` vary across minute boundaries (see the away notes).
2. Config branches (away keys, thinking-guard `enabled` and `maxThinkingTokens`) are read from files at load or at
   `session_start`. The stream cannot set them. Covering them needs a config fixture at replay time.
3. thinking-guard publish throttling uses wall-clock time (250 ms). Publish counts in the replay can vary between runs
   when a segment takes longer than that. The effect is an unsupported `pi.events.emit` only.
4. Real segments contain no thinking deltas (recorded text has none). Real-derived thinking-guard streams do not test
   the loop rules.
5. The session directory is live (other sessions are written during the day). Re-running the extractor can pick
   different sessions unless `--skip` and `--max-sessions` are the same and the directory has not changed. The committed
   segments are the reference; the extractor is not reproducible across days.
6. Mapping choices: file order (branches and `parentId` are not followed); one `input` per user message; no
   `message_update` text deltas; `tool_result` has no `structuredContent`; `custom_message` (extension messages) is not
   replayed, so an extension's own messages do not reach the stream.
7. Object keys that are plain words are not scrubbed (they are tool schema names): a one-word key that is itself private
   would pass.
