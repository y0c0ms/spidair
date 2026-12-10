# thinking-guard pilot (hand-finished port)

Rust port of `~/projects/spidair-dev/extensions/thinking-guard` (index.ts, detect.ts, and the `_shared` config and
repetition helpers it imports). Workspace member `engine/crates/ext/thinking-guard`: `spidair-ext` and `serde_json` come from the workspace
dependency table, lints are the workspace set. Run with `eb cargo nextest run -p ext-thinking-guard`.

## Do not re-run port.mjs over this directory

`port.mjs` overwrites `src/lib.rs`, `tests/replay.rs`, `Cargo.toml`, `report.json` and the fixtures. Since the first
hand edit, `src/lib.rs` is the hand-finished port: `src/detect.rs`, `src/repetition.rs`, `src/config.rs` and
`src/js.rs` are hand-written and are not produced by the converter. Re-running the converter loses the port.

`report.json` is the converter's record from the generation (144 TODO lines); it is not updated by hand.

## Files

- `src/lib.rs`: `PortedExt` (handlers, state, publish, intervene, command). Zero `TODO(port)` lines.
- `src/detect.rs`: `detect.ts` (block, sentence, n-gram rules; `LoopWatch`; `describeLoop`).
- `src/repetition.rs`: the sentence rules of `_shared/repetition.ts` that thinking-guard uses (`splitSentences`,
  `findSentenceLoop`). The chunk rule and the prose filter belong to loop-guard and are not ported.
- `src/config.rs`: `_shared/config.ts` loader (paths, `namespaceIn`, `loadConfig` merge).
- `src/js.rs`: JavaScript `Math.round`, number text, and UTF-16 length.
- `tests/replay.rs`, `tests/fixtures/` (copied from `scenarios/thinking-guard`, merged `events.jsonl`, `expected.json`).

## Counts

- TODO(port) lines: **144 before** (converter output, `report.json` `todoLines`), **0 after**.
- Source lines: 236 (`sourceLines` in report.json).

## Hand-todo list (what the converter left, and where it went)

| converter reason (report.json `handTodo`) | lines | now |
|---|---|---|
| after an untranslated return, throw or await (handler bodies) | 52 | handler bodies in `lib.rs` (`session_start`, `message_end`, ...) |
| helper not translated: untranslated return, throw or await (publish, intervene, onThinkingDelta) | 44 | `State::publish`, `State::intervene`, `State::on_thinking_delta` |
| helper not translated: return type not translatable (normalize, newResponse) | 21 | `GuardConfig::from_raw`, `Response::new` |
| factory declarations (`let cfg`, `resp`, counters) | 11 | `State` fields |
| `ctx.ui.notify` effect arguments | 4 | `Effect::Notify` via `notify()` |
| `cfg` / `steerQueued` reads in handlers | 4 | `State` fields |
| helper not translated: a path has no return (estimateTokens) | 3 | `estimate_tokens` |
| call of a helper not translated (newResponse, normalize) | 3 | `State::new_response`, `GuardConfig::from_raw` |
| imports `../_shared/config.ts`, `./detect.ts` | 2 | `src/config.rs`, `src/detect.rs`, `src/repetition.rs` |

`Effect::EventsEmit` (publish), `Effect::Abort` (`ctx.abort()`) and `Effect::SendUserMessage` are the Rust effects
that the translated statements push. Their statements sit under the reasons above.

## HOST-READ (kept as comments, the only remaining host dependencies)

1. **Wall clock** (`Date.now()`): `wall_clock_ms` in `src/lib.rs`, the default of `PortedExt::new()`. The replay test
   and the unit tests inject a clock with `PortedExt::with_clock` (see "Clock contract").
2. **Process environment and config files**: `read_namespace` in `src/config.rs` reads `SPIDAIR_CONFIG`,
   `SPIDAIR_USER_SETTINGS`, `NODE_TEST_CONTEXT`, `HOME`, `TMPDIR` and the two JSON files. The engine has no config
   API in `Cx` yet.

No dialogs (`ctx.ui.confirm` or `select`) and no other `ctx` reads are used by this extension.

## Clock contract

The replay clock is deterministic and matches `replay-node.mjs` (`CLOCK_BASE_MS`, `CLOCK_STEP_MS`):

- `CLOCK_BASE_MS = 1700000000000`, `CLOCK_STEP_MS = 1000`.
- Before load, `Date.now()` = `CLOCK_BASE_MS`.
- Before line `i` (0-based, every non-empty line counts), `Date.now()` = `CLOCK_BASE_MS + i * CLOCK_STEP_MS`, for all
  handlers of that line.

`tests/replay.rs` sets the injected clock to these values in `replay()`; no wall clock is read in the replay.
`tests/fixtures/expected.json` is the copy of `scenarios/thinking-guard/expected.json` regenerated under this clock.
Node under this clock reproduces that file exactly (367 lines).

## Replay status

`eb cargo test` (crate root): unit tests 16 passed; replay test compares 367 lines, **0 diffs**.

- Before the clock contract: the replay failed on the `perSecond` field of `message_end` lines 80, 134 and 188
  (wall clock: a 0 ms span gave 0, a 1 ms span gave 657000).
- After: 0 diffs over 367 lines, 3 consecutive runs green.
- The fixture copy was stale (it predated the regenerated scenario file). It was refreshed by copying
  `scenarios/thinking-guard/expected.json`; no expected value was edited by hand.
- Under the clock each line advances 1000 ms, which is more than the 250 ms publish throttle. So `message_update`
  lines that the throttle suppresses in the wall-clock run now emit (the throttle is no longer hit by the replay).
  The regenerated expected file already has these effects, since Node runs the same clock.

## Command

`Extension::command` is overridden (returns `None`, as the trait default). The `thinking-guard` command pushes the
counts notice (`info`, "thinking: ... tokens ..."). The stream has no command lines, so the command is covered by the
unit test `the_command_reports_the_counts` only. The replay test calls `Extension::command` explicitly, since the
registry does not dispatch commands yet.

## Branches covered by the replay (expected.json lines)

- normal: publish on `thinking_end` (line 4), no intervention (hand-tg-normal and the real segments);
- loop warn: block loop, "Stopped and steering the model." (line 73), then steer on settle (line 81);
- cap block: "The 2 interventions for this turn are used up." with abort and no steer (line 181);
- steer run: the steer's `before_agent_start` does not reset the cap (run 2 of loop-warn-cap), user run resets it;
- length-steer: "Steering the model once." (line 5), steer on settle (line 6), then "Not steering again this turn." (line 10);
- level change: `thinking_level_select` is not subscribed, no effect (hand-tg-level-change).

Not covered by any stream: `enabled: false` (T1), the token budget (`maxThinkingTokens`, T8). Both are config-only.
The `thinking-guard` command (and its counts notice) is not in any stream; the unit test covers it.

## Residual risks

1. Replay clock is injected, not the wall clock. The production default (`PortedExt::new`) still reads the wall clock
   (HOST-READ 1); the registry has no clock in `Cx` yet, so a host must pass one (`with_clock`) to be deterministic.
2. Throttle: the 250 ms throttle is exercised by the unit test with a fixed clock. The replay (1000 ms per line) does
   not hit it; a stream with lines closer than 250 ms would be needed to replay the suppressed-emit path.
3. Non-string `thinking_delta` is skipped; the source would throw on `delta.length` (an error effect in the Node
   replay). Non-array `content` in `message_end` is treated as empty; the source would throw. Neither occurs in the
   replay streams.
4. UTF-16 counts are exact. The string rules run on the same tail converted back to text, so a lone surrogate at a cut
   becomes U+FFFD. Counts and lengths are unchanged; the sentence and n-gram text may differ at that cut only.
5. JavaScript `\s` and `trim` differ from Rust `split_whitespace` / `trim` for a few code points (for example U+FEFF).
6. Config: a JSON number that does not fit `f64` (e.g. `1e400`) makes serde reject the file, where JavaScript reads it as
   `Infinity`. If `HOME` is unset, the user layer and the repo layer (when `SPIDAIR_CONFIG` is unset) read as empty;
   Node would fall back to the password entry. Neither occurs in this environment.
7. `Extension::command` returns `None` for every name, and the `thinking-guard` command returns no value. The Node
   side answers an unknown command with an `error` effect ("unknown command"); this port pushes no effect for an
   unknown name. No stream has command lines, so the difference is not replayed.
8. `target/` in this directory is build output; `.gitignore` excludes it.
