# spidair engine changelog

What changed in the Rust engine (`engine/`), newest first. One section per day, then one line per change:
`- area: what changed, in the user's terms (branch)`.

**Every merge to `main` that touches `engine/` adds its line here, in the same branch.** `gate.sh full` (the gate
`merge-lead` runs) fails without it. Put the line under today's date (create the heading if it is missing), say what
a user of the engine sees, not how the code does it, and name the branch. Docs-only and Node-only merges do not need
a line. The commit log keeps the detail; this file is the summary someone reads after a day away.

## 2026-12-28
- tests: the terminal tests read the screen row by row, so a click on Windows hits the button it means (no user-visible change) (engine/win-pin-click)
- update: `spidair update --to <the running version>` gets the PDF and voice helpers that an update made by 0.2.11 leaves out; a missing PDF helper names this command (engine/update-helpers)
- tests: the console test of the Jobs shell waits for the app before it presses a key (no user-visible change) (engine/win-first-key)

## 2026-12-27
- transcript: ctrl+o shows long commands and lines whole, find reaches matches past 200 rows, subagent rows name their runs and chain steps, a running call redraws 8 times a second, not 60; a stuck clipboard program no longer holds the screen (engine/fix-m-a-transcript)
- command guard: `env -S git reset --hard` is asked about; a script in a here-document is judged in the folder where its shell runs, so a harmless one is no longer refused and one for another folder no longer passes; `bash --version` no longer makes a script of every text in the call (engine/guard-attack-spidair)
- tests: the Git tab's test reads a folder name that wraps (no user-visible change) (engine/win-git-tab-test)
- gates: an external provider asks again when its folder or variables change, and a relative script needs a `cwd`; the subagent model check judges the model the child runs; prompt hooks see what is typed during a run; `ext port` no longer drops a guard (engine/fix-m-gates)
- release: 0.2.12. Since 0.2.11: sessions, settings and files survive full disks, crashes and two spidairs at once; long sessions start fast; a usage limit is waited out; the command guard asks and sees far more; PDFs can be marked and drawn on; `/skills`, `/mcp`, the Board and the job details are new; voice and the browser tab (Linux) can be turned on; Windows installs without Developer Mode or Python (engine/release-0.2.12)
- guard (Windows): `rd /s`, `del /s` and `format` through `cmd`, and PowerShell's `Format-Volume` and `Clear-Disk`, are asked about before they run; a `cmd //c "rd /s /q folder"` deleted a folder without a question (engine/guard-cmd)
- tests: the console tests pass on a real Windows 11 too (no user-visible change) (engine/win-native-tests)
- input on Windows: a paste that a busy machine hands over in pieces is no longer sent before its end when a line end arrives in two parts (engine/paste-late-lf)
- install (Windows): `install.sh` works in Git Bash on a PC without Python, also the first time and in a user folder with a quote in its name; it stopped with "no release was found" (engine/win-install, #67)
- Files tab: going quickly back and forth between folders on a slow disk no longer shows a folder you have left or moves the selection (engine/files-ticket)
- tests: the test of two compactions no longer fails on a busy machine (no user-visible change) (engine/flaky-compact-paste)
- tests: the Windows terminal tests no longer press Enter before the app has read the line (no user-visible change) (engine/flaky-windows-enter)
- editing and scrolling: one undo per tick or paste; jumps show lines from their start and in colour; cursor moves cost nothing; wide text copies without spaces; the scrollbar reaches the start; a resumed conversation keeps low motion (engine/fix-m-a-editor)
- tests: the test of a subagent run you answered yourself waits for what it clicks on (no user-visible change) (engine/flaky-click-waits)
- side tabs: the Board ignores a hook's git variables and scrolls its open card; a wanted width never narrows yours; a narrow tab strip keeps the current tab; a GIF says it is not drawn here and `o` opens it; `auto` glyphs stay `auto` (engine/fix-m-a-side)
- sessions: opening one waits while another spidair rewrites it, instead of failing after 0.3 s; an import from Pi or omp says how many messages it had to leave out; the sign-in lock of a spidair that died is free at once for `codex_answer` too (engine/review-8ed204f2)
- tests: seven faults that a second reading found in the old reader of the command guard are gone with the new one, and are tests now (engine/causes-close)
- tests: the test of the browser display that ends no longer mistakes the next display for its own (no user-visible change) (engine/flaky-display-file)
- tools: after an Esc on a busy machine the agent gets what the interrupted tool answered (that a job is still running, the output so far) instead of "Operation aborted" (engine/esc-keeps-result)
- tools: a save by `edit` or `write` keeps the temp file as closed as the old one, keeps a file's group, and no longer empties a file it has to write in place (engine/fix-delta-save)
- tests: the weekly mutation run no longer calls exclusions out of date that are not, and its baselines hold the scores of 27 Dec (engine/mutants-weekly)
- images and search: a zoomed PDF page is drawn on sixel terminals; a search pasted with a CR line end opens the result (engine/fix-m-a-image)
- settings: a change of a settings file no longer gives up with "in use by another process" while other sessions take their turns; only a holder that has stopped is reported (engine/settings-wait)
- privacy: the workspace brief no longer sends secrets written in JSON or under longer names; `/bug` says who an upload reaches and exports by default; a skill file cannot exhaust memory, and indexing stays inside a cloned repository (engine/fix-m-content)
- rpc: a thinking level that the session cannot save is not applied, also when a prompt was starting just then (engine/fix-d8-thinking)
- mcp: an access token echoed in a server's error is no longer shown in /mcp or sent to the model (engine/fix-d8-mcp)
- llama-swap: a process listing that stalls is stopped with everything it started (engine/fix-d8-procs)
- external providers: a program's output is no longer logged once spidair.log holds 50 MB (engine/fix-d8-procs)
- tests: three tests that were loosened check exactly again (no user-visible change) (engine/fix-d8-tests)
- tests: the test of a stale login lock no longer runs into its time limit and stops merges that have nothing to do with it (engine/win-stale-lock)
- restart: a draft in a file is no longer dropped when you typed while the new build loaded, a long one no longer breaks the restart on Windows, and a failed restart says where it is (engine/fix-delta-restart)
- subagents: a message to a child that is slow to read it is no longer dropped after 10 s; a message sent the moment a run starts goes after its task; an interrupt of an idle child no longer aborts its next run; a reply's receipt says it is being delivered (engine/fix-m-subagents)
- logins and keys: a refreshed login is not lost when `auth.json` cannot be written; `/login google-antigravity` asks before it replaces a sign-in; a redirect to another server no longer takes the API key along; passwords in MCP URLs are not shown; a bad update address is an error and the token stays on its own server (engine/fix-m-auth)
- idle: with a browser daemon on the machine (`~/.browsermcp`), an idle spidair no longer wakes up 10 times a second; without the Browser tab it does not connect to it at all (engine/browser-feed-idle)
- import: a key that another tool sends to a templated proxy URL is no longer copied for the official provider (engine/fix-d8-keys)
- hooks: a PostToolUse command gets the input of the call it answers, not of the latest call of that tool (engine/fix-d8-hooks)
- hooks: a hook whose output cannot be read refuses a tool call instead of allowing it (engine/fix-d8-hooks)
- sessions: `/clone` works again in a new session before its first message (engine/clone-before-first-message)
- tests: a mutation run of the code that kills process trees runs its tests in a PID namespace, so it keeps its machine (engine/mutants-proctree)
- tests: a mutation run of the crate spidair builds the programs its tests start, so that branches which change it are checked again (engine/mutants-helpers)
- tests: a No to the transcript question of `/bug`, failed commands on a shared page and the question of `/share` without a left branch are tested (engine/session-page-tests)

## 2026-12-26
- files tab: esc stops a contents search; a huge paste no longer freezes it; a failing `rg` is not "0 matches"; a share that died no longer freezes Tab, spins the icon or leaks threads (engine/fix-m-a-files)
- guard: one real bash parser reads commands for the command guard, plan mode, leads and managers, and approvals. A command it cannot read is asked about instead of refused; a `|` or `>` in quotes no longer counts as one; `bash <(curl ..)`, programs in here-documents, `subprocess.run([..])`, `pkill -u`, `cat .env*` and `env | grep .` are seen now; `chmod 600 <key>` and `git rm --cached .env` pass (engine/bash-parser).
- panels: `/hotkeys` lists real keys; the `/model` status lines cover nothing; `/mcp` and `/import-providers` keep their notice and page long lists; `/mcp` says `working…` at once; a tall questionnaire scrolls; a long paste stays fast; run times follow the clock after sleep (engine/fix-m-a-overlays)
- keys: one part of the screen has the keyboard; a key that the side tab or the open file does not use goes nowhere (it went into your draft), and a paste goes to the field that has the keys: the filters of Jobs, Settings, `/model`, `/login` and `/resume`, a typed answer in Todo, the find bar. A paste that nothing takes says so (engine/one-keyboard-owner)
- subagents: a test for the file that is named as the source of their settings (engine/rescue-subagent-searched)
- history and sessions: a repair of a refused request takes itself back exactly; a refused prompt keeps the job results that came with it; Esc and Alt+Up keep the hidden messages of the queue; a pane stays on its own branch and says when it is not saved; a tool's own `cache_control` key is left alone (engine/fix-m-history)
- panel and dialogs: a command typed in a side list leaves the prompt draft; Enter no longer deletes on the `y/N` question; text typed for a multi-select question is in the answer; pasted images are private files; a click in the Files tab means the button on screen; renaming an open note no longer makes two notes; the Notes title row shows its hint (engine/fix-m-a-data)
- diagrams tab: ctrl+drag pans the shown diagram or image, and `[-] [+] [fit]` buttons stand at the foot (engine/rescue-diagram-pan, #86)
- files: a session, its search index and a Board card keep who may read them when spidair replaces the file, as the settings already do (engine/hole-ext-mode)
- files and history: `edit` and `write` no longer empty a file before they write it; `/rewind` keeps working when an edited path became a folder; a session message that misses a field reaches the model again; a `null` a tool means (an MCP tool clearing a value) is passed on; three faults of saving and drawing in the PDF tab (engine/fix-m-files)
- subagents: a key set under `subagents` in the agent dir settings takes effect (engine/rescue-subagent-settings, #63)
- `/share` shows what it uploads and asks first; the page (also of `/export`) and the transcript of `/bug` hold the conversation on screen, without prompts and answers you went back from with `/tree` or `/revert` (engine/hole-share)
- tests: 352 tests of the terminal UI and the spidair crate that could not fail now fail when the behaviour they name is broken, and 26 duplicates are gone (engine/tests-ui-spidair)
- dialogs: an approval is shown ahead of an open report; a cancelled question goes; Tab in the prompt completes with a file open; a drag can end on the tab strip; `/copy` and `/login` follow the session and the logout; the skill install warning is whole; the All tab of `/resume` lists each folder once (engine/fix-m-a-dialogs)
- hooks: a hook that says no is always obeyed, however it ends; a `PreToolUse` or `UserPromptSubmit` hook whose answer cannot be read (a timeout, broken JSON, output held open by a program it started) now refuses, and says why (engine/hole-hook-deny)
- tests: 42 tests of the search, fetch, image, text and PDF crates that could not fail now fail when the code breaks (engine/tests-rest-search-pdf)
- tests: the length a sentence is announced with, the loudness it plays at, and the shell pane's cursor are tested; three branches had landed with these untested (engine/mutation-after)
- rpc: a line that is not UTF-8 no longer ends the server; `get_state` says when auto-compaction is on; session totals keep what compaction removed; a thinking level that differs from the recorded one is written; a job ending during a session switch stays with its session (engine/fix-m-a-rpc)
- tests: 28 tests of the voice crates that could not fail now fail when the code breaks (engine/tests-rest-voice)
- tests: 37 tests of the extension, lazy, skills, usage, brief, verify, theme, hooks and tool crates that could not fail now fail when the code breaks (engine/tests-rest-rest)
- herdr: while an answer to a spoken message is being written, its spoken line is kept in a file of the pane (`herdr-spoken/<pane>.json`), so the phone's voice mode can read it aloud before the written answer is done (engine/spoken-live)
- tests: the hidden display's end test compares its own socket, not the number another display may take at once (engine/desk-test-race)
- prompt: a text pasted while a list is open (it goes to the prompt), a recalled prompt and the first line of an attached paste no longer bring invisible control characters into what the model is sent (engine/chaos-refused-spidair)
- lint: the spelling check leaves downloaded packages (`node_modules`) out, which had turned the nightly gate red (engine/chaos-refused-spidair)
- tests: 32 tests of the session, boot, types and models crates that could not fail now fail when the code breaks (engine/test-audit-session-types)
- sessions: opening a session brought over from another tool (`--session`, `-c`) no longer moves the run into the folder it records: the start asks first, never offers the home folder, and a restart keeps the answer; `-p` and rpc stay and say so (engine/hole-import)
- voice: spoken commands work ("stop", "what are you doing", "faster", "work quietly", "show files"): they are carried out and not sent to the model (engine/rescue-voice-commands)
- prompt: a mouse selection of a wrapped line is drawn where the text is, not shifted to the right over the frame; tests: sixteen crates have a measured mutation score that the weekly run compares (engine/mutation-baselines)
- lint: the option letters of the command guard are not read as a typo, which had turned main red (engine/rescue-typos)
- settings: two sessions, or a session and a command, no longer undo each other's settings, pinned folders, starred models, trust decisions or PDF notes; a settings file that is a symlink stays one and keeps its permissions (engine/settings-writer).
- tests: 42 tests of the subagents, rpc, mcp and update crates that could not fail now fail when the code breaks; an update whose signed manifest does not name the archive is now tested to be refused (engine/test-audit-subagents-rpc)
- two spidairs at once: the recall index, the herdr pane file and the MCP broker socket no longer lose to each other (engine/rescue-races)
- jobs tab: a run started by a subagent no longer offers `c stop` and `s steer`, which failed with `unknown run`; it names the run that can stop it (engine/rescue-nested-jobs, #101)
- windows: release installs and updates work without Developer Mode (directory junctions); the refusal of a development build names the installer by its URL; release installs have the spidair-lead, manager and worker agents (engine/rescue-windows-install, #67)
- tests: 37 tests of the provider and agent crates that could not fail now fail when the code breaks; the ones that need `node` fail in CI when it is missing instead of passing (engine/test-audit-provider-agent)
- tests: 27 tests of the guard, tools, approval, compaction and config crates that could not fail now fail when the code breaks (engine/test-audit-guard-config)
- tests: the usage fetch errors, rate-limit windows and env names, and the labelled lazy-tool trigger set run in Rust (engine/rescue-tests)
- mcp: an error of an MCP server no longer carries the query string of its URL, where some servers take their key: it went to the model with a failed tool call, and into the /mcp panel's notice (engine/mcp-notice-url-secret)
- files tab: the Contents search no longer lists what is in `.git` (engine/rescue-files-git)
- usage limit: after a wait the chat says how long it really was (`Waited 1m 4s`, not `Waited 2m`) (engine/rescue-waited-time)
- keys: Backspace works in terminals that send the byte 0x08 for it (the prompt and every field) (engine/rescue-backspace)
- resume: a session whose header has spaces after the colons (written by another tool) is listed again by `/resume` and sesync (engine/rescue-resume-header)
- approvals: "for this session" on `sudo`, `env`, a shell, an interpreter or `A=1 cmd` covers that exact command only, and the choice says what it covers; a change to `models.json` says why it asks and starts on Deny; in away mode an approval is refused at once and filed in the Inbox; the preview of an edit or write reads `~`, shows the edit tool's own result and never opens a pipe or device; subagents no longer take over your session grants after a restart (engine/fix-m-approve)
- repository: the old Node version of spidair is removed; an archive of it is kept (docs/LEGACY-NODE.md). The `install.sh` of the engine no longer makes `spidair-node` (engine/retire-node).
- `/changelog` shows what changed in spidair itself, newest day first, also on an installed release; it showed Pi's changelog, or nothing (engine/retire-node).
- `/changelog` and `/usage`: a long line wraps instead of being cut at the right edge, and ↑↓ and Page Up/Down scroll the report (the keys scrolled the transcript behind it) (engine/retire-node).
- local core provider: its script moved to `engine/adapters/gemini-direct/`; `/import-providers` (or `--install`) repairs a declaration that names the old place (engine/retire-node).
- board: Done cards older than 7 days leave the row; `a` shows them; no file is moved (engine/rescue-board-archive)
- side tabs: an empty tab says in whole sentences what is missing and how it fills; key hints drop whole keys where they were cut mid-word (engine/rescue-empty-states)
- tests: the open details of a Board card over a rescan (engine/rescue-board-test)
- chat: a cancelled job says `cancelled`, a refused call says `not run`, and a check that failed behind a pipe (`pytest | tail`) is no longer plain green; what the model is sent is unchanged (engine/rescue-honest-endings)
- paste: goes to the field that has the keys (find bar, `/model` `/login` `/resume` `/skills` filters, Settings, Jobs and Todo fields); files with odd line ends and an undone scrolled paste no longer crash the file pane; Ctrl+G text comes back without CR and tabs (engine/rescue-paste)
- git tab: `j`/`k` at the end of a list and a chord on a question no longer reach the prompt or answer it; push and pull boxes count only what they move; a process a hook leaves running no longer holds `working...`; narrow header, filtered counts, branches without a commit, the picker and the commit box fixed (engine/rescue-git-tab)

## 2026-12-25
- browser tab (off unless `panel.browserTab` is on): it shows a real Chromium with its own tabs, address bar, menus, right click, dialogs, downloads and your sign-ins, sharp and scrolling smoothly in a terminal that shows pictures, also through herdr; a click gives it every key until ctrl+\, the agent uses the same browser and waits when you click or type; other terminals, Windows and macOS offer to open the page in your browser instead. It needs Linux and `Xvfb`. The old frame view, its address line and `panel.browserSearchUrl` are gone (engine/browser-tab-spidair)
- budgets: a new prompt no longer pays again for the runs of earlier prompts; `--session-max-*` alone bounds subagents too; a budget `delta` on an axis without a limit is refused instead of capping the run at the delta; an agent file can say `cache: long` to keep its prompt cached for 1 h while it waits on builds (engine/rescue-budgets)
- chat: scrolled up, it stays on the text you read, whatever arrives and through a resize; a "new messages ↓" button at its foot (a click, or End) goes to the end and follows again; only a message you type jumps there (engine/scroll-spidair)
- guard: `git checkout <file>`, `./` and `:/`, `git rebase -x` with a destructive command, `kill -9 -1` and PowerShell `Remove-Item -Recurse` are asked about; a session grant no longer covers a command with a line break (engine/rescue-guard).
- guard: fewer false refusals (`jq .key`, `find -name '*.env'`, `cp .env.example .env`, reading `~/.ssh/config`, `git commit -am`, a `cd` before commands that only read the agent's files) (engine/rescue-guard).
- secrets: `secret-guard.mode` and `allow` now work, with a row in Settings; only your own files can loosen the guard, and the agent is asked about before it changes one (engine/rescue-guard-settings).
- sessions: `/resume` lists the sessions of a configured `sessionDir`; Enter on a row opens that row's file, also when another folder holds a session with the same id; `/fork` of the first prompt no longer puts the workspace brief in the editor; two spidairs that open one session at the same moment both open it; a new name given in `/resume` to the open session is known to it at once (engine/rescue-sessions)
- rewind: two spidairs on one session keep each other's checkpoints (they numbered their turns alike and deleted each other's file contents), and a file edited through a symlink is restored itself, where the link was replaced by a copy and the file kept the edit; deleting a session also deletes its recall index, which holds the words of the conversation; every line of `spidair.log` has its time and process id, and lines a full disk refused are written once there is room (engine/rescue-checkpoints)
- settings: the names of the rows with a text or a button are whole ("Wake phrase", "Speech-to-text server"); they were cut after ten letters with the value right behind (engine/rescue-settings-labels)
- Subagents: a repository's `.spidair/agents` replaces a built-in or your own agent, and gets MCP servers, only after `/trust` for the folder; a later start delivers every finished step of a background chain; a chain step that cannot launch is an error; a result written at a restart or quit is not delivered twice; a steer while a worktree run finishes is refused instead of lost (engine/rescue-subagents)
- jobs: the selected job or subagent run shows a detail pane under the Jobs list: a bash job's full wrapped command, state, elapsed time, exit code and live log tail; a run's full task, model and thinking level, budget used and cap, state, the tool it is running now with its arguments, its last assistant text and `output.md` when done; `enter` expands the detail to full height, `o` opens the log or output, `c` cancels, `s` steers or replies, `t` changes the sort order, and the detail files are read off the UI thread (engine/jobs-detail, engine/jobs-land)
- approvals: an approval setting written as plain text ran every command without asking; it now stops with an error that shows the right form (engine/approval-ask-asks)
- subagents: every `subagent` call returns at once (single, tasks, chain, reply): results arrive as job messages and `async` is accepted and ignored (engine/esc-land)
- spidair -p: the wait limit for background jobs (`SPIDAIR_PRINT_WAIT_MINUTES`, 10 by default) starts again at each sign of a subagent's work, so a long run that works is not cancelled (engine/esc-land)
- Esc while a tool runs: one Esc interrupts it and the turn goes on (the running line says `esc to interrupt`, a subagent call `Started in background`); a foreground command or a `job wait` says "interrupted by the operator" and its job keeps running, as it does when you send a message; Esc twice still stops the run (engine/esc-land)
- docs: the review ledger and specs place a finding on the followed branch that has its code; every open high and medium finding was compared with today's code (engine/coverage-two-branches)
- docs: the review ledger, the specs and the coverage page after the fixes of 25 December (engine/coverage-ledger-2)
- subagents: an answer or a reply that comes just as a subagent ends its turn is read by it; it was shown as given and lost (engine/answer-while-it-ends)
- workspace brief: a file with a password in JSON, a connection string or any other credential the redaction knows is named and no longer sent to the provider; a file is found by its bare name (`prompts.rs`, `claude.md`, `Makefile`); text in a file cannot end the block and pose as your words; `AGENTS.md` and `CLAUDE.md` are not sent a second time; the setting says that the brief goes once per conversation (engine/rescue-brief)
- thinking: over rpc, a level set right after a prompt is the one its request sends, or the command fails; it could answer success for a level no request sent (#53); providers: a number in an error that is no status ("at least 500") is not retried; what an external provider prints is redacted, cut and limited in `spidair.log` (engine/rescue-provider)
- voice: mute, voice off and stop work at once while `/compact` runs (what the room said meanwhile reached the model), Esc also stops the rest of the spoken answer, an answer that failed is not read to its half sentence, the panel shows the speed voice really speaks at, and the settings say that the wake word and the kept clips are not available yet (engine/rescue-voice)
- todo: `/new` and `/resume` take the questions of the session before out of the tab, where Enter answered them into the new one, and a key for a question that is scrolled away shows it first; notes: a note just created or renamed is the selected one, so `d d` no longer deletes another; tabs: on a narrow screen the tab on show keeps its place and its `×`, and a short file name is shown (engine/rescue-tabs)
- edit: a match with plain quotes or dashes changes only the text it matched (it rewrote the whole line, `r²` became `r2`), and `"foo "` no longer matches inside `foobar` (engine/tools-exact)
- compaction: sentences of the files in the workspace brief no longer become your standing instructions, a pasted log or table no longer hangs it, a `<skill>` tag you write about no longer drops the rest of your message, and "Compacted from N tokens" is right after a failed answer (engine/rescue-compact)
- approval: the question shows the whole command, page by page; it was cut after 24 lines and the rest was approved unseen (engine/approve-whole-command)
- tools: the mutation check of a branch builds the browser search code and its tests (the `gemini` feature); before, every changed line there counted as untested (engine/mutants-gemini)
- Subagents: an interrupted or stopped run stays stopped (also with a steer behind it, a job that ends, or a reply waiting for a slot), the report of a child that waits for its job is kept and shown, background workers' tokens count, and two replies cannot take the same budget (engine/subagent-reports).
- board: git runs beside the screen, so typing does not stop for it every 5 seconds on a busy disk; a card is selected as soon as the Board shows, and the selection stays on its card when others are added or it moves on disk; "Reading the cards..." shows until the first read is done (engine/rescue-board)
- Board: the scrollbar's thumb is dragged, and a card moves to another row by dragging it or with shift+↑↓ (shift+←→ reorders it); the wheel over the scrollbar scrolls its row sideways, which works in Konsole, where a horizontal wheel and Shift+wheel never reach the app (engine/board-scroll)
- side panel: on a terminal under 80 columns a file or run opened from a side tab is shown; it opened behind the panel with the keys, so `x` and `y` could discard a change nobody saw (engine/narrow-shows-the-file)
- compaction: the summary says how a background command ended (it said `exit 0` for all of them), and the receipt of a question is no longer kept as its answer (engine/compact-tells-true)
- guard: passwords in escaped JSON, in quotes and from `.netrc` or `.git-credentials` are hidden from the model, and text that prints `[REDACTED:` no longer switches that off; macros and format slots stay as written (engine/redact-code-and-secrets)
- docs: the review numbers count only what a test or a run has shown, and `spec-refs.py --fix` no longer deletes the requirements of a file that was split (engine/coverage-honest)
- voice: no `pactl`, `parec` or `paplay` stays behind when the voice helper is killed or crashes; before, `pactl subscribe` processes ran for hours, and the helper's tests loaded an echo canceller on the machine's real sound server (engine/fix-pactl-orphan-spidair)
- tests: the test of steering, interrupting and stopping a subagent waits for the interrupt before it stops the run; it failed by chance under load and held up merges (engine/interrupt-test-waits)
- settings: in a narrow side panel no label, value, button or help line is cut any more; they wrap, and a value that does not fit goes under its label (engine/settings-rows-narrow)
- todo: an answer in the Todo tab asks before its request re-writes a cached prompt, and one given while the engine stops for a restart leaves the question open instead of being lost (engine/todo-answer-asks-first)
- paste (Windows): a paste that the console hands over late or in pieces keeps one line break per line end, and a late piece of it is no longer sent as a prompt (engine/fix-paste-crlf-spidair)

## 2026-12-24
- search, import, sessions, verify: imported endpoints that would stop spidair from starting are not offered and keep writes no part of a conflicting row; Gemini queued questions are not sent during a pause, a short good answer or a question with a limit phrase is not refused, configured browser names work and two processes do not share one Chrome profile; non-UTF-8 pages are decoded and cut pages say so; source_check compares numbers exactly and long pages stay fast; DDG pacing and blocks hold across processes and stale port files do not redirect a live local SearXNG; the search log keeps no query text; Claude Code import keeps its folder/start time, compactions and file mentions; verify output keeps failure/status lines, redacts with current credentials, the ladder only runs with verify and never raises the level, zero tests do not say all pass, and jest/pytest counts are right; Codex refuses incomplete answers, keeps the account id and takes over the engine lock (engine/coverage-search)
- prompt: a key typed in the prompt (Ctrl+A, Ctrl+Y, a doubled or held `y`) no longer answers an approval or accepts a plan; `/plan text` and an inline `/plan` keep plan mode on and send the text; `/share`, `/new`, `/revert` and the other commands without arguments no longer act on a sentence that starts with their name; a pasted `/loop` runs nothing; pastes and images in a draft survive a plan comment and a restart; long questions and sign-in addresses stay readable; smaller fixes to Enter in the side column, mouse copies, `/resume` clicks and the Settings tab (engine/coverage-prompt)
- away: a question that only saves money (the expired cache, the first request after an update) no longer holds the work when nobody is there: after 5 minutes without a key it compacts first and says so; `spidair send` gives a running session a program's message without ending away mode; text that is no choice of a list goes to the prompt instead of hiding the choices; long warnings in the transcript wrap instead of being cut (engine/unattended-questions-spidair)
- editor: quitting with unsaved file buffers asks first; `ctrl+s` over a file that changed on disk asks instead of overwriting it; a save keeps permissions and symlinks; a discard question drops the file it named; `[`/`]`, reloads, `ctrl+t` and the marked view no longer lose, change or bring back typed or discarded text; merge and rebase in the compare view run in the repository on show; no more panic on a comment or code fence past the window, or a busy CPU core on a compare tab (engine/coverage-editor)
- tests: a mutation of the code that ends the Jobs shell can no longer kill the whole test machine, and the shell's cursor has a test (engine/coverage-shell-mutants)
- voice: the clock and the word being read out move on the panel without a run; muting the mic keeps the button that stops the speech; Enter sends the prompt again after voice ended with the speed picker open; who gets your words is also said when voice starts by itself (engine/voice-panel)
- voice: what is read aloud keeps its meaning: "-5" is "minus five", "1,2" is not "twelve", "$12" is "twelve dollars", "10/12" is "ten of twelve" and "and/or" is no file; "don’t" and "café" are said whole, and a sentence that ends in a quote, bold or a web address ends there (engine/voice-says-it-right)
- voice: an answer that repeats the words of the question is sent, not dropped as an echo, and an utterance that is still dropped as one is said on the panel; a cough after a sentence no longer drops the sentence; noise and a run that ends without words no longer leave old text or "Thinking..." on the panel (engine/voice-own-words)
- subagents: a reply to a run that is just being stopped or suspended waits until its process has exited; before, a second process could start on the same session file and damage the conversation (engine/fix-second-child-spidair)
- tests: the merge gate runs the same random schedules and property cases every time, so a branch is red only for its own fault; new ones run every night, and what they find is saved and reported (engine/fix-second-child-spidair)
- terminal: a fault in an extension, a tool or a tab that the app survives is a line in spidair.log; it no longer drops the app to the normal screen with dead keys and mouse (engine/panic-keeps-screen)
- tests: two tests that open thousands of session files have seven minutes on Windows, so a slow GitHub machine no longer turns other branches red (engine/windows-slow-file-tests)
- tests: the terminal benchmark, its quiet round and the Windows test run report a number or a pass only for what they measured: the editor, a reply that streamed, the binary just built, a commit (engine/bench-measures)
- voice: preparation for approvals by voice (not connected yet): a spoken delete question names only targets that are certain, a quick "no" counts, and "I'm reading" stops the speech and never the run (engine/voice-question-targets)
- files: a Contents search in a pinned folder on a dead network share no longer freezes the app, and says that the folder has not answered yet (engine/contents-search-dead-folder)
- plan mode: models without native tool changes are told how to call `propose_plan`, which they could not; todo: the tab is empty after `/new` and `/todo clear`, and follows `/resume`; loop: with `loop.mode = compact` a run that a background job started is not aborted; sessions: `/resume` beside a slow MCP server keeps the cached prompt; models: `--model` finds a model an external provider has got since its last start (engine/plan-loop-todo)
- sessions: `/loop` asks before its first request re-writes a cached prompt, and waits for slow MCP servers; herdr shows and resumes the model chosen with `/model`; a login brings its models into `/model` at once; `/trust` says that the decision is not enforced yet (engine/session-details)
- print: `spidair fix the bug` without a terminal sends the prompt (it was dropped, with exit code 0), piped input that is not UTF-8 is read, and SIGTERM ends `spidair -p` while its input is still open (engine/print-mode-input)
- tools: a message typed while the agent works loads the tools it names, and after a restart the tools of a server you signed in to are there again; a resumed session keeps its cached prompt in both cases (engine/lazy-load-place)
- away: a plan is no longer put to a user who is away, the agent is left alone while a subagent works for it, and commits in the session's folder count as progress; guards: the settings of loop-guard and thinking-guard saved with `spidair ext` or in the Settings tab are used, and the thinking guard's limit starts over with each message (engine/away-and-guards)
- restart: a new build that was replaced or removed since its check, or that would stop work started meanwhile, cancels the restart, and the engine and its task go on; if the build still cannot start, the reason is on the screen and the queued messages come back at the next start; a restart keeps the provider of a model id with a slash, and plan mode as it is (engine/restart-keeps-going)
- sessions: a subagent report you put off with "Not now", and the report of a run you answered, wait for their own session instead of going to the one you open next; messages still queued at `/new`, `/fork`, `/clone` or `/resume` go to the editor; `/resume` asks before an owed report re-writes the cached prompt; `spidair -p` without a prompt no longer loses an owed report (engine/reports-own-session)
- voice: speech services on `localhost` that listen on IPv4 only are reached, an address may end in `/v1` or be an IPv6 one, an `https://` address says that it does not work yet, a main transcription service that hangs costs one wait instead of two minutes per sentence, and an allowed remote address is no longer shown as refused in the settings (engine/voice-service-address)
- browser: quitting or restarting spidair ends the headless Chromium and the daemon it started; they ran on and kept the next session from opening the browser (engine/browser-ends-with-engine)
- tests: the test that a restart ends a command which ignores SIGTERM no longer fails by chance and gets other branches refused (engine/hand-over-test-race)
- extensions: `spidair ext port` works again (it refused every extension since 6 Dec), and a tool guard it cannot translate always blocks and is listed as a safety item (engine/ext-port-guards)
- browser: a check of the browser view that is interrupted leaves no copy of the profile and no browser behind (engine/browser-agent-cleanup)
- release: the next release run can start and its Linux archive passes its smoke test (a missing permission and a wrong path of the voice helper stopped both), a moved release tag runs every test, the nightly gate can mount its dead share, and all nine fuzz targets run (engine/release-workflow-checks)
- install: `install.sh` sends the update token only to the server it belongs to and shows it to no other user of the machine, and `--from` takes a prerelease and a file of the current folder (engine/install-token)
- tests: a gate step no longer passes on the results of an earlier run: the coverage check, the post-quantum TLS check, and the idle checks, which measured the first binary built in a worktree; builds of the engine no longer compile `spidair` again when nothing changed (engine/gates-stale-results)
- bash: a command that prints a lot of bytes that are no text shows its end instead of nothing (engine/mutation-guards-land)
- git: staging or discarding one change keeps the file's line ends and characters; the push after a commit goes to the repository that was committed; `space` twice stages two files, not the whole group; `esc` closes the repository list, branches and picker; paste goes to the field with the keys; reads no longer run `core.fsmonitor` or leave `index.lock`; slow commit hooks can finish; push uses the branch's own remote (engine/coverage-git-2)
- pdf: ink and highlights stay on the text on terminals whose cells are not 1:2 (most showed them lines away from where they were saved); marks and typed text are no longer lost when a mark is drawn while the file is read again, when another PDF or tab is opened, when two sessions have one PDF, or when a page was copied or removed; a save into a damaged PDF is refused (other readers showed it with no pages); a double click on Save no longer writes into a signed PDF; sixel, very long pages and a few smaller faults of the view (engine/coverage-pdf)
- tests: the mock API every end-to-end test talks to sees a change of the model, the thinking level or an effort marker in the cached prompt, counts the cache by its breakpoints, and fails a test whose request the API would refuse (engine/testkit-cache-check)
- jobs shell and subagents: a paste into a shell whose program is not reading no longer freezes spidair; `/restart`, a session switch and quit end the shell's background jobs; `ctrl+\` leaves the shell on terminals without the kitty keyboard protocol; the wheel scrolls the job rows; a background command that ignores SIGTERM no longer outlives spidair; a subagent that waits for its workers is no longer ended after 30 minutes while they work, and one that waits for its own job takes a reply, a steer and an interrupt at once (engine/coverage-shell)
- voice: what you say while the mic is muted, or while a reply closes it, is no longer in the next message; a recording the speech service refuses is kept and sent again when it answers, and voice then goes on by itself; after a restart of the sound server, or a mic that stops, voice hears and speaks again within seconds, and ends with a notice if no mic comes back; while nothing is heard the panel says so; the mic is heard while a named headset is off; a sentence that could not be spoken no longer leaves the panel on "Speaking" (engine/voice-mic-safe)
- tests: the mutation check of a branch plans its runs by time, so large branches do not hold up the merges (engine/mutation-shard-time)
- docs: every capability has a spec made from the full read of the code (docs/engine/specs/README.md), all findings are in one ledger (docs/engine/review/ledger.md), and the gate refuses a spec that names a file that does not exist (engine/coverage-finish-spidair)
- exit: closing the terminal window, or quitting while a connection opens, no longer crashes the engine (SIGABRT and a core dump) (engine/coverage-exit-2)
- tests: the changed lines of the spidair crate can be checked by mutation (engine/mutation-spidair-crate)
- settings: the update button is "Check for new version"; only when a release newer than the running one has files for your platform does it offer "Update to <version>", with a dot. A development build is never told it has an update; `/update` and `spidair update` skip releases without your platform's files (engine/settings-update-row)
- tests: the Windows test of typing across a restart no longer fails by chance (engine/restart-keys-flake)
- subagents: a run that waits with a question keeps it when you abort a reply that was still waiting for a free slot (engine/race-mutants)
- compaction: the summary keeps its note on how to recall what was left out when earlier summaries had many short lines (engine/mutation-survivors)
- tests: a mutation run of one shard no longer runs twice (engine/mutation-one-shard)
- tests: the weekly mutation run is red only for a real drop, a lost shard or an exclusion that no longer fits, and can check only the lines a branch changes (engine/mutation-red-runs)
- sessions: a background job that ends while you open another session no longer starts a turn there, and a `/loop` is paused instead of going on in it; a Todo answer, an away reminder or a prompt that arrives as a run or a compaction ends is answered at once instead of waiting for your next prompt; subagents: a revived run cannot get two children, and two calls cannot share one rest of the budget (engine/shuttle-spidair)
- voice: a reply to speech is read aloud as it is, with no `SPOKEN:` format asked of the model; voice says "Checking." or "One moment." while the agent works and "Still on it." on long work; half sentences are held and joined; interrupting works on speakers (the echo canceller is switched on by itself, none on headphones), the output device is followed and a named one is waited for; the reply stays above your words in a box that grows with them (engine/voice-polish)
- pdf: a Shapes button (`a`) in the toolbar: rectangle, ellipse, line, arrow, text box, tick and cross from a menu, with colour, width and fill; every mark, pen strokes too, can be selected, moved, resized, changed and deleted, with undo and redo; `w` or Save writes them into the PDF as standard annotations that other readers show and edit, after the original bytes, and asks first when the PDF is signed (engine/pdf-shapes)
- prompt: a worktree whose repository is on a network drive that is not connected no longer stops the app: the prompt frame shows no branch until it answers (#108) (engine/git-stamp-off-thread)

## 2026-12-23
- command guard: it follows `cd`, subshells, quotes, redirections, heredocs, globs and wrappers as the shell does, so `cd build-dir && rm -rf x` is judged where it runs (131 of 184 such refusals were wrong) and a dozen forms no longer slip through; a question names every rule a command breaks; `@~/x` and `file://` paths mean one file to the guard, the approval, `/rewind` and the tools (engine/guard-commands)
- redaction: source code (`Token::X`, `secret::x`, `token = next_token;`) is shown as it is written, two credentials in a row no longer lose the whole tool result, and OAuth tokens, `.env` values with a comment and `*_PASS`/`*_PWD`/passphrase values are hidden (engine/guard-redaction)
- todo and voice: the Todo tab shows the answer you pick before Enter sends it; a muted mic stays muted when voice is turned off and on; only one session listens at a time; push to talk works with `alt+u`; a terminal that does not answer the image query keeps its keyboard (engine/todo-answer-and-mute)
- safety: a setting of the wrong type costs that setting only, where it turned the hooks, the budget and plan mode off; plan mode and role bash read comments and expansions as bash does; the workspace brief does not follow a link out of the workspace (engine/coverage-security)
- data loss: `/clone` of a read-only session keeps the messages of the run, `/export` refuses the session's own file (it emptied it), `/rewind` names every file it changes, taking a model's subagent mark off keeps its other overrides, spidair's own sessions open unchanged from the sesync tab, Esc no longer loses a Codex login that is being refreshed, and an answer to a finished subagent run reaches it (engine/coverage-data-loss)
- subagents: a worker that ends its reply while its background job runs is no longer reported done and its job killed; Esc stops all parallel runs; a crash during a revival no longer delivers the old report; a revived worktree run is in its own folder; the event logs are a tenth of their size (engine/subagents-critical)
- subagents: a report with a heading such as `## failed tests` is delivered whole after a restart (it was cut there and marked failed), a revived run keeps counting what its earlier subagents spent, and the runs under a stopped run no longer show as running (engine/subagent-records)
- subagents: two replies to a waiting run no longer both prompt it (the second steers it), and a question answered while the run still works is not asked again at its end, which dropped the report (engine/subagent-replies)
- subagents: a run whose stop was cut short (Esc during a subagent call whose child is slow to exit) ends properly; before, it stayed `running` for good and quitting the engine hung; a run a reply revives is locked against worktree pruning again and does not inherit an old interrupt (engine/subagent-run-ends)
- subagents: when you answer a run's question from the Jobs or Todo tab, the agent that started the run gets its report; before, the report reached nobody (engine/subagent-operator-reply)
- bash: a timeout or a cancel ends the call even when a process that left the group (`setsid`) keeps writing, and a job that ignores SIGTERM no longer outlives the engine (engine/bash-escaped-output)

- tools: `edit` refuses a file that is not UTF-8 (it damaged it) and says at once when a text is not found; mcp: a server that never lists its tools no longer keeps spidair from starting, and a reconnect during a stuck call holds; providers: long sessions get their full answer length, and Gemini 2.x takes parallel image reads (engine/coverage-small-fixes)
- compaction: the summary holds the whole todo list, where it had the tool's receipt ("Set 8 todos."), so the agent keeps its plan after `/compact` (engine/compact-keeps-todo)
- compaction: a context filled by one prompt's long tool loop, or by screenshots, is really cut; before, the compaction kept almost all of it (or said "Nothing to compact") and an overflow failed again after its retry (engine/compact-cut-size)
- herdr: the pane says idle, and so notifies you (herdr, Agent Hub, ntfy), only when the session waits for you: not while a background job, a subagent run, a usage-limit resume or a `/loop` round is still to come; an approval, question or plan dialog now shows the pane as blocked ("needs input") (engine/turn-notify)
- prompt: on a narrow screen the usage-limit countdown stays (`resumes in 2h 13m`) when the reset is on another day; it disappeared (engine/narrow-countdown)
- restart: when the new build would re-write the cached prompt, the engine asks first, with the tokens and the cost, also before the run it goes on with by itself; a changed tool description counts (engine/ask-before-rewrite)
- subagents: a report recovered at a start is in the session file and on the screen (it was only in the model's context, which also blocked `/compact`), and a result of another session waits for that session instead of starting a turn in the open one; rpc: a refused prompt fails instead of hanging, and `new_session` moves everything to the new session (engine/results-reach-their-session)
- sessions: a refusal about the account, a header or the context size no longer rewrites the conversation, a repair that did not help is taken back, and a background command survives Esc in its first second as a listed job (engine/heal-only-content)
- checks: the merge gate's test step works when GitHub has no build cache to restore (engine/gate-target-dir)
- tests: the Windows console tests press Enter after a slash command once its keys were read, not while they are (engine/windows-command-enter)
- files: a pinned folder, a worktree or the home folder on a network drive that is not connected no longer stops the app at its start or at a click: its button says `(no answer)` and works again when the drive is back (#108) (engine/files-roots-off-thread)
- start: a new or changed MCP server and an external provider that are slow or silent no longer hold the start: the app is there at once, the footer names the servers it connects to, and the first message waits up to 10 s for their tools (#108) (engine/start-servers-behind)
- start: a start that is held up says so: there is always a picture within a second, it names what does not answer (a settings, home or project folder on a network drive that is not connected), and ctrl+c quits; spidair.log gets the name of every step over 5 s, again at 30 s; a dead folder in PATH or a session's dead folder no longer holds the start (#108) (engine/start-watchdog)
- tools: `engine/tools/load-times.py` measures every load time (start, `/restart`, side tabs, lists, keys, prompts) of one or more builds on a small and a big session; the first table is in `docs/engine/tui-perf.md` (engine/load-times)
- files: git no longer runs on the screen's thread: typing and drawing do not stop for it after each bash call, edit and finished run, nor when the Files tab opens or the app starts; "reading the folder…" shows only when it takes a while (engine/files-scan-off-thread)
- sessions: a disk that is full for a while no longer ends the saving of the session: the messages are kept and written, in order, once it has room, and the screen says both; a session that is not saved any more is always said, once, and a read-only one too; `NOT SAVED` stands in the prompt's border for as long as it is true, and an error notice wraps and stays until a key is pressed; `/clone` and `/fork` keep a compaction summary and what stands before a Pi label (engine/session-save-retry)
- sessions: a session with half an emoji in its text (a JavaScript tool cuts a string inside one) or a line nested too deep opens again; before, that one line kept the whole session from opening, and an import dropped it (engine/session-half-emoji)
- sessions: a large session (over 1 MB) whose last line lost its newline (a power cut, a full disk) keeps its last entry and the next one when it is resumed twice: the second resume joined them on one line, and both were lost (engine/session-cut-newline)
- thinking: Shift+Tab and `/thinking` show the new level on the key press, before the engine has set it; a refused level goes back at once (engine/thinking-level-instant, #87)
- start: a big session opens faster: the tool changes of a resumed session and the `/tree` list no longer read every answer and tool output of the file (engine/resume-tool-replay)
- start: the boot animation covers the loading instead of coming after it: the engine loads while it plays, it ends within 0.7 s of the engine being ready, and it holds and names the step while a big session loads; what is typed meanwhile is in the prompt. Without the animation a big session (also after `/restart`) shows a bar in two parts, the file and the steps after it, that moves until the prompt is there. `/resume`, `/tree`, `/fork`, `/export` and `/compact` say what they wait for when they take over 150 ms (engine/boot-covers-loading)
- pdf: drawing on a page no longer flashes: the page stays on the screen and only the part under the pen is sent, the stroke shows while it is drawn instead of after it, and a zoom or a resize shows the page it has until the new one is ready (engine/pdf-draw-spidair)
- checks: the merge gate measures the side tabs at rest on the release binary its smoke test has built, instead of building that binary twice (engine/perf-in-smoke)
- chat: an error is shown whole, over as many lines as it needs, instead of one line cut with `…` (engine/error-shown-whole)
- limits: a turn that hits a usage limit (5-hour, weekly) or is refused with a 403 waits and then goes on by itself, with the same request, also inside a tool loop: a notice and the prompt frame say what it waits for and until when, one Esc stops it, messages typed meanwhile are kept; print mode and subagents wait too, at most 6 days 23 hours. Settings → Usage limits (`retry.waitForUsageReset`, `retry.maxWaitHours`) (engine/wait-for-quota)
- thinking: a resumed session sends the thinking level it shows. A level or model changed just before quitting, or kept over a compaction, was ignored after the resume and the old level was sent; `/resume` to a session of another model asks again before a level change that re-reads its cache; `--thinking off` on a session sent with thinking on is refused as `/thinking off` is; a level the model lacks is shown as the one it sends, and `/model` to such a model and back keeps the level you chose; and the questions about an expired or changed cache are asked also when the session ended on a usage limit (engine/resumed-request-effort)
- tests: the Git tab's "not inside a git repository" test passes with a temp folder of any length (engine/git-tab-test-wrap)
- files: the search of the Files tab looks in the folder shown and everything below it, and names that folder; matches show while the folder is still being read, the nearest folders first and the caches last, with the count of paths scanned; a very large folder (a home folder) no longer stops at 100,000 paths without a word: the limit is a million, and the foot says when it cut the search; `esc` stops it (engine/files-search-here, #85)
- checks: the merge gate runs the Linux tests in two shares and the Windows tests in six; the coverage budget is still checked over all of them (engine/gate-partition)
- chat: the workspace brief stays one line when the message has an image attached; it was shown in full (#107) (engine/brief-with-image)
- git: the Git tab never pushes after a plain commit because of an earlier refused `ctrl+enter`, drops or pops the stash that was chosen even when another one is made meanwhile, closes its questions when it moves to another repository, gives the changes back when `stash and switch` cannot switch, unstages renames whole and before the first commit, and stages groups of any length (engine/git-tab-write-safety)
- checks: the merge gate runs its Linux part as three jobs at once, builds the Windows tests without debug info and with a faster linker, and names the test or file that broke a build (engine/gate-jobs)
- paste (Windows): a paste with Windows line ends that the console hands over in two reads, cut inside a line end, no longer gets an empty line there (engine/flaky-gate-tests)
- checks: the spelling check knows the test strings of the Files tab branches (cut bytes, typed name starts, key sequences) (engine/gate-typos)
- prompt: Shift+Enter with the command list open is a newline instead of running the command, and Down walks the history past a command (engine/command-list-keys)
- keys: Super+C, Cmd+V and other unbound Super chords no longer type their letter in terminals with the kitty keyboard protocol (engine/super-chord-text)
- welcome: typing on the first screen costs a tenth of the CPU: the still spider is no longer computed again for every key (engine/welcome-art-once)
- start: on Linux the system's CA certificates are read once instead of once per HTTP client, seven times at every start (engine/ca-roots-once)
- files: `enter` on a huge untracked file the session made no longer reads it whole for its diff (several times its size in memory): the pane says it is too large to diff (engine/changes-diff-limit)
- resume: the `/resume` list keeps what it read of each session and reads only the files that changed since (engine/resume-list-cache)
- look: the light theme is readable: the pickers (`/model`, `/resume`, `/login`, ...) have a light surface instead of the dark one, code and the `thought` line use the light theme's colours, and filled buttons and the Board's selected card are readable on every theme (engine/look-light-theme)
- keys: an arrow key or a paste whose bytes a network splits after the first one is still that key or paste; the paste used to send its first line (engine/split-escape)
- prompt: Ctrl+W, Alt+D and Delete take a [paste #N] marker whole, and a cut, yanked or undone marker keeps its text; the model used to get the words of the marker. Undo no longer copies big pastes (engine/paste-marker-whole)
- files: a named pipe or a huge file in the project no longer hangs the start, leaves the Files tab on "(empty folder)" for ever or takes gigabytes of memory; one unreadable tracked file no longer stops the change marks; a folder still being read says so; `enter` on a pipe or on a file over 256 MiB says why it is not opened (engine/files-odd-files)
- resume: a resumed session loads from its last compaction and reads older history from the session file when you scroll up or search (the search bar says `reading history…` for a moment), so a long session starts sooner and takes a fraction of the memory (a real 160 MB session on Linux: typing works after 1.7 s instead of 5.5 s, 106 MB resident instead of 571 MB); older history that cannot be read is said in one line; the `↑` `↓` token counts after a resume count the part shown, not the whole file (engine/resume-from-compaction, #92)
- git: discarding, deleting, staging or unstaging a file whose name reads as a pattern (`[id].tsx`) no longer does the same to the files that pattern matches (`i.tsx`, `d.tsx`), and its diff is its own (engine/git-literal-paths)
- compaction: a session in which the provider refused a prompt compacts again; before, `/compact` and the automatic compaction failed for the rest of it with "cannot map the context to session entries" (engine/compact-after-drop)
- plan: the Plan tab's icon is a page with lines again; it was an empty square, the glyph of an empty checkbox (engine/plan-tab-icon, #90)
- panels: a terminal or split pane made as low as five rows with `/model`, `/resume` or another panel open no longer ends the session with "the UI thread stopped" (engine/overlay-tiny-screen)
- files: the Contents search shows its matches as they arrive (on a quiet screen it stayed on "searching the project… 0 matches" until the next key), goes on after a line that is not UTF-8, and no longer holds the screen when it stops at 400 matches in a large tree (engine/files-contents-search)
- files: the selected row stays put when the project index or a folder read lands in the background (it jumped to `..`, or to another match, so `enter` opened the wrong thing); `c`, `/` and `esc` on a menu keep it too; `space` and `h` over search results no longer fold a folder that is not on screen; going to a folder with a query in the field shows the folder (engine/files-selection)
- files: a path pasted while `ctrl+l` types one goes into the path field (it went into the prompt), and `tab` there completes a name typed without a folder and in another case (`doc` to `Docs/`) (engine/files-path-field)
- files: a folder with thousands of subfolders is listed at once and `s` sorts it at once (20,000 subfolders took 18 s, and `s` froze the screen for as long) (engine/files-big-folder-sort)
- files: outside git, a session switched to in another folder no longer lists the files edited in the folder before (`/edit` opened one of them) (engine/files-session-switch)
- settings: the mouse wheel scrolls the Settings tab's list, PageUp and PageDown move by a window and Home and End go to the first and the last setting; only Up and Down moved before (engine/settings-scroll, #83)
- providers: a failed request ends with its error when the provider stalls or never ends the error's body (it hung until Esc), or names an absurd `retry-after` (the request task panicked); a Gemini per-minute limit waits the seconds Gemini names and goes on, instead of failing as a used-up quota (a used-up day still fails at once) (engine/provider-error-replies)
- cache: a switch to the same model at another provider (`anthropic/claude-opus-5-5` to `opencode/claude-opus-5-5`) is recorded and warned about as a switch at its first request; it was silent, or, between two APIs, told to the agent as an unexpected cache bust (engine/cache-provider-switch)
- files: the Files tab's `+ pin` button reads `− unpin` when the folder shown (or the one selected in the list) is pinned, and a click unpins it; the keys at the foot name only the one that applies, `+` or `x` with the folder it unpins (engine/files-unpin-button, #84)
- approvals: letters typed while an approval, a plan, a questionnaire or a tool's yes/no question opens go on into the prompt instead of answering it, until the typing pauses for a second; the question says so meanwhile (engine/question-typeahead)
- providers: an external provider program that prints a byte that is not UTF-8 (a message in the system's code page) keeps working; the engine stopped reading it there, so its start or its answers timed out (engine/external-provider-bytes)
- claude: a tool that fails without a message, or answers an image with an empty text (some MCP servers do), no longer makes the API refuse the request and the session repair itself (engine/empty-tool-results)
- thinking: a level change in the middle of a session on a GPT-6 model of OpenCode Go applies at once: the TUI no longer asks to pay for a cache re-read that does not happen, and print and RPC mode no longer refuse it (engine/responses-level-change)
- cache: `/clone`, `/fork`, `/resume` and `/tree` keep the cached prompt of the conversation they show: the tool bundles loaded in it stay where they were loaded, and the bundles of the conversation before it are dropped. The first prompt after such a switch re-wrote the whole conversation when a bundle had been loaded, without a warning (engine/switch-keeps-tool-loads)

## 2026-12-21
## 2026-12-22
- voice: the voice instruction is sent once per context, replies are the short spoken part, the pause setting goes to 5 s (default 2 s) and a sentence is no longer cut at 18 s (engine/voice-note-once)
- board: a horizontal wheel or Shift+wheel scrolls the row under the pointer, the wheel's scroll stays, and a scrollbar under the rows shows and jumps the position (engine/board-hscroll)
- models: Ctrl+R on /model takes anthropic and google from models.dev, so a model released today (claude-opus-5-6, claude-sonnet-5-6) shows without a new build; a new model inherits its family's compat, thinking levels, prompt-cache and input limits from the catalog row; the offline snapshot has the 5-6 models (engine/models-dev-direct-providers, #82)
- start: the external provider's approval question of a big session start is asked on the normal screen instead of over the loading frame (engine/loading-asks-on-main-screen, #80)
- voice: the voice mode lands on main: the helper with GPU speech-to-text and a CPU fallback, barge-in that answers the interrupting question, the word highlight, short replies spoken ("Ok." no longer refused), and the Todo tab's Needs you (engine/voice-wire)
- tests: perf budgets for the Board and Settings tabs (the gate failed a train for their missing entries) (engine/perf-budgets-board-settings)

## 2026-12-21
- skills: `/skills` opens a popup to see this session's skills and switch each on or off, for this session or by default (the Settings tab's Manage skills button too); a Shop tab searches six public skill repositories and installs a skill into `~/.config/spidair/skills` (engine/skills-manager). A switch reaches the system prompt's skills list at the next compaction; injected skills at once
- todo: the session's open questions show in the Todo tab's Needs you, above the list, and the Board's Needs you holds only its cards; the answer keys are the same (pick with `←` `→`, `enter` sends, `e` writes, `d` dismisses), and the Todo tab's badge counts the questions (engine/voice-wire)
- voice: the voice panel is layout A of the design mock-up: a status line with a coloured dot over a rounded box (the turn, the elapsed time, `mute mic`, `stop speaking` and the speed button); the words being said, or the agent's answer, in three rows (spoken words white, the word being said highlighted); the speed picker opens over the transcript. The round button on the prompt line is the square while voice is on; with voice off it is the microphone when the voice endpoints are set and the prompt line is at least 60 columns wide (engine/voice-look)
- glyphs: the side panel's divider is one heavy line `┃` (was two lines `║`) in the nerd and unicode tiers, and the diagram viewer's divider the same; the ascii tier keeps `|`, and the focus and drag colours and the two-column grab zone are unchanged (engine/unicode-tier-glyphs, #78)
- glyphs: the unicode tier (no Nerd Font, Windows Terminal or conhost) draws its bars as `━` (done, accent) and `─` (rest), the spinner as `- \ | /`, context as `ctx`, the thinking level as its name alone, and the Jobs, diff and overlay selection bars as `┃`; the block and shade characters that the terminal drew as glitches are gone from that tier, and the nerd and ascii tiers are unchanged (engine/unicode-tier-glyphs, #71)
- mcp: `/mcp` opens the MCP servers panel: each server's state (connected, not connected, failed, needs login, disabled), its tools and its last error; `e` turns a server on or off in `mcp.json` (a server's tools that are new to the session load in the next session; the session's tool list does not change mid-session), `r` reconnects it, `l` signs in to an HTTP server; a disabled server's tools reach neither the model nor a subagent child (engine/mcp-command)
- files: the roots row lists the local drives only, on Windows (a mapped network drive appears only when pinned), and the drives are probed off the view's thread so a stalled share cannot hold the view; the welcome hint names `ctrl+l` for the model picker; `esc` in a Files search that `ctrl+p` opened from the prompt gives the keys back to the prompt; a PNG or JPEG opened from the Files tab shows in the Diagrams image view, not an editor tab (engine/files-roots-and-hints)
- files: the Files tab's project index shows its results as soon as the walk ends, even on a quiet screen: before, a search typed while the walk ran (a large tree, a loaded machine) stayed on "indexing the project…" until the next key (engine/board-p1)
- settings: the Jobs tab's Shell row shows each shell by name (PowerShell 7, Windows PowerShell, cmd, Git Bash, WSL) with its path in the help line, finds Git Bash of a per-user Git install, offers WSL only when a distribution is installed, and says a running shell keeps its program until it exits; Prompt → Workspace brief shows `on` when the key is unset, the value an interactive run uses, so the first toggle saves `off` (engine/settings-shell-brief)
- tests: the terminal tests and the subagent restart tests get two retries (and the restart tests run two at a time), after the merge preflight refused every branch on tests that pass alone (engine/gate-nextest-retries)
- self-heal: a request the provider refuses for its content (a 400) is repaired and sent again, by a ladder (the block the API names, a sanitize pass, the last turn as notes, then a local summary that says the full history is still in the session, /tree), at most four retries per prompt, one per step; the repair is kept in the session, the next prompt is answered, the user is told which step healed it, a refused new prompt goes back to the editor as a draft, and a resumed session's cache bust after a local summary is announced (engine/session-self-heal)
- self-heal: a new prompt the provider refuses is no longer kept in the session: it and its refused response leave the conversation and the session (a dropped context entry, the file keeps them), so the draft sent again from the editor is the one user message the next request and a resumed session hold (engine/refused-prompt-not-saved)
- images: an image over 2000 px (or its size limit) is scaled down when attached (a clipboard paste, a file, a Read, an MCP result), and the marker says so (`[image #1: image/png, 33 KB, scaled 3840x2160 → 2000x1125]`); a session already holding an oversized screenshot sends again: the provider scales only the images the API would refuse (Anthropic: 2000 px in a request with more than 20 images), so the later prompts that failed with a 400 go through (engine/image-size-limits)
- context: the footer shows the compacted context at once when the engine compacts inside a run too (the context-overflow retry and the threshold check after a response), not only after `/compact` (engine/footer-midrun-compact, #70)
- restart (Windows, Unix): the old engine stops before it hands over: no run starts again (a job result or a typed prompt is not sent), its background jobs and subagent runs are cancelled and have stopped, and it writes nothing more to the session; a prompt sent in that instant says so instead of vanishing. A new engine's child (a bash command, a subagent, an external provider) no longer sees the restart variables, so it cannot continue another session's run (#33, #72) (engine/windows-restart-old-engine)
- messages: a message typed during a run is steered in at the run's next tool boundary, also after a restart: a prompt sent while the agent is busy is a steer, not a follow-up that waited for the whole run (the app's running flag can lag after a restart); `spidair.log` gets a `queue:` line for each steer, follow-up, tool-boundary take, run-end delivery and restart hand-over (engine/steer-after-restart-continuation)
- files: the Contents selection paints its snippet row too and draws a scrollbar on a long hit list; `@ attach` shows only while a file is selected; the roots row's buttons sit on a button surface, the overflow button reads `… +N` beside `+ pin` (dim while the folder shown is pinned already; a press there says `already pinned`), and an overflow menu label cut to fit ends with `…`; the empty search placeholder is the longest phrase that fits, and an unfocused query or a breadcrumb's last folder cut to fit ends with `…`; breadcrumb separators are one cell; the unicode and ascii tiers draw folders as `▄`/`d` and files as `¶`/`.` (engine/files-tab-look-2)
- context: the footer shows the compacted conversation's context estimate at once after `/compact` (and the cache-expired, predicted-bust and loop compactions), instead of the percentage from before the compaction until the next answer ends (engine/footer-after-compact, #70)
- files: tree names draw in the normal text colour instead of dim grey, long names, notices, status lines and snippets cut on the right with `…` (paths keep their tail), and a one-cell gutter keeps names off the git letter and scrollbar, whose track no longer takes the selected row's background (engine/files-tab-look)
- files: `+ pin` and `+` pin the folder shown in every case (a fresh tab shows the session folder, which was refused because it is a root already; a folder another root shows is listed as a pin too), and `alt+p` pins from the whole tab, the search field included, where `+` is text; Shift+Enter on a folder (`alt+enter` where a terminal sends plain Enter) makes it the view root: the breadcrumb starts at it, the names and the contents search cover only it, the roots row lists and lights it, and `.` clears it (engine/files-pin-and-root)
- messages: queued messages no longer wait after a run that ends on an error or across a restart: an error end starts the next run with them at once (the error stays shown), and a restart carries the steering and follow-up queues to the new engine and sends them right after it resumes (engine/steer-after-error-restart)
- tests: the Windows ConPTY split-paste test waits for the engine to read each split before its Enter, not a fixed 500 ms (a load-dependent failure on the CI runner; no product change) (engine/conpty-paste-flake)
- files: Enter in the Files tab's search field opens the selected result (a file in the main view; a folder match is entered) even pressed at once after the query, before the project index read has answered, and a paste in the field fills the query, its trailing line end opening the result (a Windows console sends a typed line and its Enter as one paste) (engine/files-search-enter)
- pdf: a release install finds the PDF helper: the release archives (Linux tarball, Windows zip) hold `spidair-pdf` beside `spidair`, and `spidair update` and `engine/tools/install.sh` install it next to the engine when the archive has it; 0.2.11, which has none, still installs (engine/release-pdf-helper)
- git: the Git tab's branch line is never blank: it reads `reading…` until the first read lands, and a failed read or a read that panics shows `git failed: <error>` there; before, an empty tab gave no reason (the operator's empty tab is not reproduced yet, see docs/engine/changes/2026-12-21-git-tab-empty.md) (engine/git-tab-empty)
- files, git, diagrams: spec-review fixes: Tab in the path field completes a fully typed folder with `/`; roots sharing a name show their parent for every kind; change marks and `changed only` follow each row's path, so files under open folders are marked and kept and same-named unchanged files are not; replacing the change list keeps the selected file; each remote group in the Git tab expands on its own; the Diagrams hint no longer says `enter full screen`; a closing fence takes up to three spaces of indentation and no tabs (engine/spec-review-fixes)
- messages: a message typed while the agent is idle is sent at once (a steer to an idle agent no longer waits for the next event, such as a background job's result), and the messages queued during a run reach the agent in the order typed (a steer no longer overtakes an earlier follow-up) (engine/steer-at-run-end)
- tests (Windows): the side-panel UI tests run through ConPTY on Windows too (`ui_tabs_e2e`): every tab opens by its key and by a click on its icon, the Git tab shows its branch and groups, a Settings toggle saves; run natively on node00win by `wintest` (engine/windows-e2e)
- tests: a critical-path regression suite in one command (`engine/tools/critical.sh`, nextest profile `critical`) covers compaction, model and provider switches, thinking-level cache safety, resume, `/restart`, subagents, tool approvals/guard and session saving; its feature-to-test map and gaps are in `docs/engine/design/critical-suite.md`, three new non-PTY tests fill the cross-platform gaps (model switch and back keeps the cache and conversation, compaction then resume keeps the summary, provider switch keeps the session), and the critical requirements of the compaction, command-guard and side-panel-shell specs are marked `Critical: yes` (engine/critical-suite)
- session, pdf: two writers of one new session file no longer share a temp file (a second create is refused, not given the first one's bytes), and two savers of one PDF's notes no longer share a temp name (no spurious save error) (engine/race-coverage)
- diagrams: zoom in the Diagrams tab: `+`/`-` and `ctrl+=`/`ctrl+-`/`ctrl+0` or Ctrl+wheel zoom diagrams, images and the hosted PDF through one 50 to 300 percent table, shown in the tab header at the default width; images pan when wider than the body, and top-down flowcharts grow wider as well as taller (engine/pdf-in-diagrams)
- diagrams: a PDF opened from the Files tab is shown in the Diagrams tab, as an entry named by its file, not a tab of its own; the PDF's keys and page are kept while another entry is shown, and a saved layout that named the PDF tab opens Diagrams (engine/pdf-in-diagrams)
- pdf: in Highlight mode a mouse drag selects the text lines its boxes cover; the page shows them highlighted, and `n`, `a` and `y` act on them as on the keyboard selection (engine/pdf-highlight-mouse)
- pdf: in pen mode the colour keys 1-8 and the width keys +/- work with the picker closed; a render for a page that was asked again at another zoom is dropped; a page with no text says so instead of sending an empty prompt (engine/pdf-mouse)
- pdf: the pen, the toolbar, the pen mark and the colour picker answer the mouse: a drag draws a stroke, a click on a mode or the mark works even when the pointer moves before the release, and the picker is drawn over the page instead of under it (engine/pdf-mouse)
- pdf: a PDF opened from the Files tab draws its pages; before, every page showed `[image]` because the PDF tab never got the terminal's image capabilities (engine/pdf-image-caps)
- tests: the race proofs that a naive temp name is found (five `should_panic` tests in ext-pdf, spidair-session and spidair) pause their naive write between the temp write and the rename, so they fail on every run instead of when the threads happen to overlap (engine/race-flake-pdf-notes)

## 2026-12-20
- board: the Board tab replaces the Inbox tab in the side panel (alt+8): the repository's change records by state (Needs you, Backlog, Proposed, Approved, In progress, Review, Done), rows that scroll sideways, a card's details with its history and answers, and the open questions in Needs you; Alt+Shift+B shows it at full width; the prompt's alt+shift+b (word back) is alt+left (board-p1)
- windows: an interactive spidair runs under a launcher that owns the console; `/restart` ends the old engine before the new build starts, so only one engine process is left after a restart, and a Windows restart is refused when the engine was not started by the launcher, and a restart whose new build cannot start goes back to the previous build on the same session (engine/windows-launcher, #33)
- models (Windows): the llama-swap scan no longer hangs when the PowerShell process listing stalls; after 10 s it gives up and finds no running llama-swap, as for any failed listing (engine/llama-swap-ps-timeout)
- release: version 0.2.11 (the changes since 0.2.10 below: the Files tab's roots and fuzzy search, the PDF view, Ctrl+C in the Jobs shell and the Windows PowerShell silence fix, the Windows console submit and test fixes, the tool spinner glyph, the weekly dependency updates, the race fixes; `/revert` is in 0.2.10 already) (release-0.2.11)
- subagents: `subagent action=reply` returns at once, like an async spawn: the revived run's result arrives later as a message; `async: false` keeps the blocking reply (engine/subagent-reply-async)
- windows: the config, models, favourites, search and sign-in files are read with delete sharing, so a save that replaces one is not refused while another spidair reads it; the save also retries a busy rename for about a second, with jitter (engine/windows-replace-retry)
- ci: actions/cache v6.1.0 in the nightly workflow (deps/major-actions-cache-v6.1.0)
- deps: signal-hook 0.4.6 (the run inbox's SIGWINCH wake) (deps/major-signal-hook-0.4.6)
- voice: phrases for voice mode, not yet wired to a voice session: stop, cancel, what are you doing, update me, faster and slower decided from the run state; "open <view>" and "show <view>" name a side view (the new `open_view` tool loads with the `ui-navigation` bundle); extension phrases refuse a collision with a built-in or another extension (voice-p7-phrases)
- glyphs: a running call draws its braille spinner in the nerd tier again: a conversation replaced in on a resume or restart (and a subagent run tab, the plan tab) drew the unicode half-block spinner (engine/tool-spinner-glyph)
- tools: the weekly dependency updates (`engine/tools/dep-update`, a systemd --user timer): compatible updates merge with a change record, majors go to the Board as cards, dependabot keeps alerts only (tools/dep-updates)
- voice: the voice core crate (spidair-voice): the voice state, the speed bounds 0.75 to 2.0, the voice settings with their checks (remote endpoints need the allow, both endpoints before voice starts), and push to talk unless the echo canceller is healthy; no device or speech yet (engine/voice-core)
- voice: the voice helper (P3, not yet merged): speech is found by the Silero voice detector (150 ms to start, 1 s of silence to end, 18 s cap), with a high-pass and noise suppression before it; partial transcripts every 1.5 s while speaking; one final per utterance of at least 500 ms; a stock phrase on a short segment is dropped; an unreachable speech service stops capture with "Transcription is down"; a lost microphone falls back to the default; a helper crash turns voice off with a restart (engine/voice-p3-helper)
- voice: the voice helper's rig mode (P2, `--rig` only, no device): a WAV clip as the mic, null sinks, a simulated echo with an ERLE probe (20 dB pass), speech clients with clean refusal errors (engine/voice-p2-rig)
- deps: rusqlite 0.44.0 (the omp importer's SQLite reader) (deps/major-rusqlite-0.44.0)
- side panel: a hidden Agents or Jobs tab draws nothing (a subagent's run redrew 14.7 times a second behind it); Notes scans only while shown; the prompt's git read runs on a repository change (30 s fallback); Files and PDF caches free after 10 minutes hidden; diagram renders bounded at 8 MiB; `tools/tab-perf.py lazy` gates it (lazy-quiet)
- voice: a question put by voice answers from a fixed set of words: yes, allow or allow once for an approval, only the class phrase ("confirm delete" and the rest) for a destructive command, and no within 30 s, or two misheard answers, denies; no voice line or speech yet, so nothing asks by voice (engine/voice-p8-answers)
- voice: the voice panel above the prompt while voice is on: the state and elapsed time, mute mic, stop speaking and a speed picker (0.75x to 2x, Alt+S), the answer shown as it is spoken, and a round on/off button at the prompt line's right end; the keys Alt+V, Alt+S, Alt+U, Alt+X (engine/voice-p6-strip)
- voice: the Settings tab's Voice section shows the speech services (the speech-to-text and text-to-speech addresses with a reachability dot, and their Test buttons), the microphone and output device, the echo canceller's state and last check, listening (mode, silence window, barge-in), speech (speed, acknowledgements), the wake word (off by default, with its phrase and an enrolment row that is not available yet), and the privacy rows with Delete voice logs; each row can be reached with the cursor and by a voice phrase such as "set speed to 1.25"; one voice session per machine is claimed through a file lock; with voice off the engine runs no voice helper, no voice thread and holds no audio device (checked on Linux); the Test buttons and the speech clients come with the voice runtime, not in this build (engine/voice-p9-settings)

## 2026-12-19
- pdf: the PDF tab's highlights: `V` selects text lines, `a` puts the passage in the prompt with its page and line references (and its SyncTeX source lines when the PDF has a `.synctex.gz`), `n` keeps it in `<file>.notes.json`, `y` copies it; a changed PDF reloads at the same page and the highlights are found again by their text (phase 2 of #58; the note text and the ink follow in phase 3) (engine/pdf-view)
- pdf: a PDF opens in a side tab, pages in one column with scroll (wheel, j/k, g page), zoom (+/-, Ctrl+wheel) and a mode toolbar (Scroll, Highlight, Pen, Erase; s/h/p/e); Send page attaches the page to the prompt, Page text puts its text there, Open hands the file to the system viewer. It is an optional pack: `spidair ext install pdf` turns it on, and the `spidair-pdf` helper renders the pages (phase 1 of #58; highlight and pen follow) (engine/pdf-view)
- keys: Ctrl+P is the Files tab search from anywhere, so Ctrl+P and Ctrl+Shift+P no longer cycle the models (models change on /model and Ctrl+L) (engine/files-tab-roots)
- files: the Files tab's search field is always there and takes every key while it has the focus (`/`, a click, `ctrl+p` from anywhere, the prompt included; `esc` gives the keys back); the search is fuzzy over the whole project, names first, with Names and Contents as buttons; the roots row lists the session, the repository, its worktrees, home, `/` or the drives, the pinned folders (`files.pins` in settings.json) and extension roots, numbered in that order; the breadcrumb folders are buttons and `ctrl+l` types a path; no emoji, the glyphs come in three tiers (engine/files-tab-roots)
- session, sync, config, models, search, subagents, mcp: saving one file twice at once in one process no longer fails (the writers' temp files are unique); a session's index and migration no longer share a temp file; the Windows console tests press Enter once the text is on the screen; a nightly race job runs the race tests at 20,000 schedules (race-wide, engine/race-wide)
- restart, session: two restart requests that race through their preflights schedule one restart (the second is refused, it no longer overwrites the first); a session's own lock holds are never read as another spidair's (race-pilot, engine/race-pilot)
- jobs shell: `ctrl+c` in the focused Jobs shell goes to the shell (it interrupts the running command) and no press of `ctrl+c` or `ctrl+d` quits spidair from it; before, the second `ctrl+c` quit the whole app and its runs (engine/jobs-shell-ctrl-c)
- release: version 0.2.10 (the changes since 0.2.9 below: Ctrl+V pastes text, images and copied Explorer files; on Windows a key typed with AltGr types its character (`@ { [ ] } \ €`); the Settings tab (`alt+0`, `/settings`) with Session and Harness sections, a theme choice and a Glyphs row; the glyph tiers (`auto` is nerd only in WezTerm, Ghostty and herdr, and the unicode tier draws only characters every default Windows console font has; the welcome shows no art outside the nerd tier); a thinking level change in the middle of a session keeps the prompt cache (Anthropic models that take mid-conversation effort send it as a directive turn); OpenAI Responses models and OpenCode Zen are served; the git tab has one mode at a time; the guard asks on screen before it stops a destructive command; `/restart` shows its check, keeps typed keys and draws a loading frame, and says so when the build is already running; the Jobs tab has a shell; the Inbox has search and shows subagent questions at once; Esc shows its hints and a blocked tool ends at once; the side panel's keys follow the focused pane; Shift+Tab changes the thinking level only while the prompt has the keys; the close cross of a tab is readable; a context that holds the messages in another order compacts from the session file; the diagrams draw in herdr on Windows; subagent model marks are checked at each spawn (release-0.2.10)
- tests: the Jobs tab's shell tests give a shell 60 s to print its prompt and its echo (was 10 s), so a slow PowerShell start on a loaded Windows runner no longer fails them (engine/windows-whole-suite)
- windows: the input trace of a long paste is shorter (at most 64 key records of a read are traced), so a 64 KB paste reads faster. (windows-input-hardening)
- windows: keys typed while the engine is still starting are read as one burst; a command typed then and ended with Enter is kept in the prompt as a paste: press Enter again. (windows-input-hardening)
- away: a restart writes its away state every time, away off included, and a restart restores only the state it wrote: away the operator turned off is no longer turned back on by a later restart (engine/away-restart-stale)
- side panel: Esc on a takeover gives the keys back and keeps the column on screen (it no longer collapses it); the takeover's foot says `esc back to chat` without the keys; Git, Jobs and Settings show `esc back to prompt` before their key rows; alt+- and alt+= save the width as alt+< and alt+> do; `panel.widthPct` is the start width when no width is saved (spec-pilot-decisions)
- command guard: `echo x | bash -s arg` is blocked as a pipe into a shell; `/dev/null/x` is not a device path; an environment dump run in a quoted command of interpreter code (`os.system('env')`) is blocked; a subagent child may not start a whole test suite (`cargo test`, `pytest`, ...), as the rule was off in the shipped engine (spec-pilot-decisions)

## 2026-12-18
- compaction: a context that holds the agent's messages in another order compacts from the session file (the agent is re-synced from it); any other mismatch is refused naming the first differing message by kind, and logged to spidair.log (engine/compact-context-differs)
- tabs: the close cross of a file or subagent tab is drawn in the theme's text colour, bold, instead of dim (engine/tab-close-contrast)
- images: inside herdr on Windows the Diagrams tab and the other image views draw half blocks (herdr's panes pass no graphics there, so a diagram showed as an empty area); a terminal without truecolor gets the 256-colour palette; `o` opens the shown image in the system viewer, and on Windows the viewer is `explorer` (diagram-halfblock)
- windows: Ctrl+Enter is a newline, and a paste with a line end is one prompt whose trailing newline is not sent (an Enter with fewer than 4 characters typed before it, in the same read, submits); the keys in it that are not text (Escape, Ctrl or Alt chords, arrows) are dropped, and a bracketed paste ends at 10 s or about 1 MB. A restart hands over the keys typed around it and the prompt's draft (unix too), and on Windows the new engine ends with the one that started it (windows-input-hardening, #33)
- build: the vendored crossterm compiles without the `unused_parens` warning, so the docs check (`cargo doc -D warnings`) passes on every branch again (vendor-crossterm-parens)
- paste: Ctrl+V pastes whatever the clipboard holds: an image is attached as before, text is inserted as a bracketed paste would be (a big one is offered as a file), and files copied in Explorer attach their images and insert the other files as quoted paths; Windows Terminal's own Ctrl+V is unchanged (ctrl-v-text)
- welcome: the mascot spider is drawn only in the `nerd` glyph tier; in `unicode` and `ascii` the welcome shows no art (name, version, tips, todo and usage from column 0) and the boot animation does not play, so no half-block or ascii spider is drawn in any tier by default (welcome-no-art, #46)
- command guard: a destructive command the guard stops (`git reset --hard`, `rm -rf` outside the folder, `dd` to a device, ...) is put to you on screen as Allow once or Deny, instead of refused; a secret file is refused twice and asked on the third try; deleting your home folder or the filesystem root asks and starts on Deny; in away mode the guard refuses and files an Inbox question; a dialog nobody answers in 30 s says `no answer within 30 s` (engine/guard-ask)
- tests: two timing-sensitive engine tests stop failing on slow runners: the 50k-entry print-resume test writes its fixture lines directly (the 60 s limit no longer covers the 33 s build under coverage), and the keep-alive stall test drops its 5 s wall-clock bound, which raced four retries of real backoff (flaky-timing-tests)
- restart: `/restart` with no path on the build that is running shows `already running this build (<version>); /restart <path> runs another one` instead of a refusal, and hands nothing over (engine/restart-noop-notice)
- thinking: Shift+Tab changes the thinking level only while the prompt has the keys; with the side panel focused it moves between that tab's panes or does nothing (engine/restart-noop-notice)

## 2026-12-17
- providers: models.dev maps `@ai-sdk/openai` models (OpenCode Go and Zen) to the Responses API, and the GPT-6 family takes thinking-level changes as configuration updates by default on OpenCode Go (a models.json `compat` override turns it off) (engine/openai-responses)
- providers: OpenAI Responses models (`opencode-go/gpt-6-luna`, `gpt-5.6-luna`, `grok-4.7`, `muse-spark-1.2-contributor`) are served instead of refused as "api openai-responses is not supported"; OpenAI's own models are not in the catalogue and need a models.json entry; a mid-conversation thinking level change keeps the cached prompt (engine/openai-responses)
- providers: OpenCode models on the Anthropic and Google APIs (Claude Haiku, Qwen, MiniMax-M3, Gemini through opencode-go) no longer fail with `400 MissingSessionID`; OpenCode Zen (`opencode/…`) works with the OpenCode Go login, since one console key serves both; requests to OpenCode name spidair (`x-opencode-client`) (engine/opencode-zen-session)
- git tab: one mode at a time: the changes with the commit box (labelled CHANGES; `+`/`-` or a drag of the box's top rule size the box), or the graph alone (`g`, labelled GRAPH; `g` or `esc` goes back). The Git keys show once: in the panel's foot, or in one body line while the tab is not focused. Each CRLF notice is its own note (two rows at most); a note is dropped when the mode changes (engine/git-tab-modes)
- settings: the Settings tab is `alt+0` whatever tabs come before it (alt+0 no longer only focuses the side panel). It has a `/` filter, a Model row with Change… (the model picker), Restart and Update buttons, Theme (live preview, Enter saves, Esc restores; `dark`, `light`, `high-contrast` and your `themes/*.json`; the engine reads `theme` at start now; the Node launcher keeps a saved theme, and a theme Pi cannot load runs as the shipped default) and Glyphs rows; extensions can add rows through `x-row` in their settings schema, marked with a plug (engine/settings-tab)
- settings: `/settings` opens the Settings side tab, always the last tab (after the extension tabs), in two sections: Session (the thinking level and the cache lifetime of this session only, kept on the session; a cache choice applies at the next request) and Harness (the settings.json and web-search.json values, as before; the prompt-cache row is now "Cache lifetime of new sessions"). The centred settings overlay is gone; subagents keep 5 min whatever a session chooses (engine/settings-tab)
- thinking: in the TUI, a level change on a model without a cache-safe switch asks first (switch now, compact then switch, or keep), with the cost; opencode-go hy4-flash-free and longcat-2.5 keep the cache on a level change and take it with no question (`levelChangeKeepsCache`); a resumed session whose last request had other request settings asks before its first prompt (go ahead, compact first, not now); a model switch no longer tells the agent of its cache warning (mid-convo-effort, #53)
- thinking: on Anthropic models that take mid-conversation effort (Opus 5, Opus 5.5, Sonnet 5.5, Haiku 5.5, Fable 5.1/5.2) a level change keeps the prompt cache by sending the effort as a directive-only system turn per reply, as Pi does (mid-convo-effort); the other models keep the directive in the next message
- thinking: a level change in the middle of a session keeps the prompt cache: the request effort is fixed for the session and the chosen level reaches the model in the next message (a directive); changing thinking on or off mid-session is refused, since it would rewrite the cached conversation (thinking-level-cache-safe)
- esc: while a run goes on, the hints say `esc esc to interrupt` (the running tool, the queue line) and `esc esc to cancel` (the login wait); after the first Esc the running tool and the queue line show `esc again to stop` for their 1 s window, then revert (engine/esc-stop-hint)
- glyphs: the unicode tier (and the Node status line) draws only characters every default Windows console font has: the footer, prompt frame, transcript, notes and side panel no longer show `◑ ⦿ ◷ ⟲ ↯ ⑂ ⌂ ⛁ ✦ ⚙ ⠋ ✓ ✗ ❯` as boxes; the ascii welcome is pure ASCII; `spidair ext doctor` prints the glyph tier and why, with the hint to install a Nerd Font and choose `nerd` in Windows Terminal (glyph-tiers-ui, #46)
- glyphs: the unicode tier draws only characters that Consolas and Cascadia Mono both have (checked against their font files): the fresh screen (welcome, footer, prompt frame) and the running tool card draw no box characters, the spinner is `▀ ▐ ▄ ▌` (it was quadrants, which Consolas lacks), and the ascii welcome and the ascii screen are pure ASCII; `spidair ext doctor` prints the glyph tier and why, with the hint to install a Nerd Font and choose `nerd` in Windows Terminal (glyph-tiers-ui, #46). Not yet covered: the inbox, the login and resume overlays, markdown boxes, diagrams, the git graph, the rail and the Files spinner (docs/engine/changes/2026-12-17-glyph-tiers-ui.md)
- glyphs: one setting for the whole UI, `Glyphs: auto | nerd | unicode | ascii` in /settings (`status-line.icons`, the key Node reads too), with `SPIDAIR_GLYPHS` over it. `auto`, the new default, is nerd in WezTerm, Ghostty and herdr and unicode elsewhere, so Windows Terminal and a Windows console stop showing boxes for the side panel's icons and the welcome's spider and marks; unicode and ascii draw the side tabs as their names when they fit and as initials when they do not (`A2 D• B  F  T  »`), and the welcome in characters every console font has. kitty users set `nerd` by hand (welcome-art-capability, issues #46 and #49); the Glyphs row of the Settings tab switches the screen at once
- restart: `/restart` shows its check in the footer from Enter (versions, not hashes; a normal path), the candidate's preflight reads the session's tail instead of the whole session, the new engine draws a loading frame with the progress of a big session's load, and keys typed during a restart are kept for the engine that runs next (engine/restart-feedback)
- release: version 0.2.9 (the changes since 0.2.8 below: subagents ask on screen before a model they were not allowed to use, and an interrupted run resumes after an engine exit; a message is on disk before the next step shows it, and `/import`, `/resume` and an old session's upgrade write through a temp file; secrets from `.env` and credential files are hidden in more forms, and a Windows path with backslashes is checked like a Unix one; Esc ends a blocked tool and a cancelled `mcp__spidair__login` ends at once; a request that stays silent ends as a stall after five minutes, and a model request that fails before its first content is retried; an interactive run at the context window is compacted and retried; the resume command is printed on quit; the Inbox tab shows subagent questions and milestones; the Git tab is laid out top to bottom; `/thinking` and effort changes warn about the cache re-write cost; a bash command no longer matches its own `pgrep -f`; the browser for `gemini_answer` is found on Windows and macOS; the Windows archive smoke runs the paste tests on the zip (release-0.2.9)
- subagents: the `subagent` tool's schema no longer lists the models marked for subagents; each spawn (and each chain step, and a reply that revives a run on a model) is checked against the marks in `models.json` as they are then, so a model unmarked after the engine started is refused and names the marked models, and one marked after it is accepted (engine/subagent-live-models)
- thinking: a `/thinking` change on an Anthropic model warns about the cache re-write at the write price for the request's cache lifetime (Opus 5.5: $8/M for 1 h, $5/M for 5 min) and not at the input price, leaving out the system prompt and tools that stay cached; an effort change is warned about too, since it re-writes the conversation; the idle question before a re-send after the cache expired is priced the same way (effort-directive)
- design: DECISIONS.md has a Design index (one row per feature: what we want, its design doc, status, what must not change without the operator's approval) and a generated Port gaps table; `gate.sh fast` fails when the table is stale, and merge-lead refuses a change to a listed feature whose change record does not cite its design doc (design-index)
- inbox: `/` on the Answers list opens its search (a query that is a command's name too; the prompt no longer takes it), the foot shows the filter with its match count, and a subagent's question shows at once without waiting for the parent's next event (engine/inbox-search)
- inbox: a question a subagent asked is listed once when the agent asks it again (marked as asked by the agent too), `esc` clears an applied answers search (a second `esc` gives the keys back), and an empty search says `esc clears the search` (engine/inbox-fixes)
- approval: an approval dialog nobody answers closes after 30 s and the call is refused as "no answer within 30 s", not "Denied by the user" (engine/inbox-fixes)

## 2026-12-17
- side panel: the prompt frame names the inner pane that has the keys (`keys: side panel · Files · path`, also on Inbox, Jobs, Notes and Git); Tab and Shift+Tab move the keys between the Files and Jobs panes; Esc returns the keys to the prompt from every tab, and a tab's own open field (a filter, a search, a draft) takes the first Esc; alt+1 to alt+8 with a file open in the main area give the keys to the column, not the file (engine/panel-focus)
- tui: on Windows a character typed with AltGr (the console reports it as Ctrl+Alt) is typed into the prompt, the dialogs and the edit pane, so `@ { [ ] } \ ~ €` work on pt-PT, de-DE, fr and es layouts; a bound Ctrl+Alt chord (Ctrl+Alt+E) keeps its action, and Linux and macOS are unchanged (windows-altgr-text)

## 2026-12-16
- subagents and approval: a subagent may run on a model the operator has not marked for subagents only when the operator allows it on screen: "Allow once" for that spawn, "Allow for this session" until `/new` or `/resume`, or Deny; with no screen to ask (print, rpc, a child) the spawn is refused and names the model; a change to the agent's own `models.json`, `models-store.json`, `settings.json` or `auth.json` (by an edit, a write or a shell command) asks in every mode and is refused where nobody can answer (engine/subagent-model-approval)
- tests: the gitleaks rule test draws the same fakes on every run (seeded per rule) and lists the rules it cannot sample by name, so a random draw no longer fails CI (gitleaks-sample-deterministic)
- redaction: a secret whose value starts with `$` (`$rd~...`, a bcrypt hash `$2a$10$...`) is hidden; only a whole shell reference (`$NAME`, `${NAME}`, `$(...)`) is left as written (gitleaks-sample-deterministic)
- build: a build without the gemini feature passes clippy again (the doctor's browser row; ext-doctor-nogemini-lint)
- bash: a command's own text no longer matches its `pgrep -f` or `pkill -f`, so a restart that kills an old process by its command line no longer kills its own shell (exit 143); the command runs from a private script file, so `$0` is that file (bash-no-self-match)
- tests: the Windows CI runs no longer fail two gemini browser tests: the doctor's "no browser" test looks only in empty directories, and the dead-browser test kills the browser by pid on Windows too (ext-doctor-nogemini-lint)
- mcp login and esc: Esc with a blocked tool ends it and sends the queued messages at once (before, the queued message was lost); if the run does not stop within 3 s the queued messages stay queued and a warning says so (#36, #37; engine/mcp-login-cancel)
- mcp login: a cancelled `mcp__spidair__login` ends at once ("sign-in cancelled by the user"); Esc or a queued message ends the browser wait, whose timeout is 2 minutes; each login HTTP call has a 15 s timeout; a tool that ignores Esc no longer holds the turn (500 ms grace, then the call ends "Operation aborted"); the steps are logged to spidair.log (engine/mcp-login-cancel)
- browser: `gemini_answer` finds Chrome, Edge, Chromium, Playwright and puppeteer browsers on Windows and macOS too (Chrome under `%LOCALAPPDATA%`/`Program Files`, Edge, `chromium.exe` on PATH, newest `ms-playwright` build, `/Applications` and `~/Applications` bundles), and `spidair ext doctor` shows a `browser (gemini_answer)` row with the browser found or `not found: set SPIDAIR_BROWSER` (windows-browser-lookup)
- resume: after the TUI quits (Ctrl+C twice, `/exit`, `/quit`) it prints `Resume this session: spidair --session "<path>"` on the normal screen when the session has a message (with a `cd` first when the session is in another folder; both Git Bash and PowerShell forms on Windows where needed), so the operator can reopen it (exit-resume-hint)
- guard: a command on Windows that names a path with backslashes (`C:\Users\x\.env`) is read as that path, so its secret files and directories are checked and learned as on Unix (guard-windows-paths)
- side panel: every tab's header icon takes one left click and shows its tab (also the overflow `+N` count, which shows the nearest hidden tab, and the strip follows the current tab); the focused column shows its focus in the header and rule, `?` lists the tab's keys, and labels show when every name fits (engine/side-panel-input)
- inbox: the Inbox tab shows subagent questions and milestones (a child's `contact_supervisor`, `ask` and `progress`) in the parent session, answering a question replies to its run; answers are one line each, grouped by thread, with `/` search, `u` unread filter and answers older than 7 days under an `older` header; progress grouped by track; `ask` and `progress` say when to use them (inbox-usability)
- overflow: an interactive run at the context window is compacted and retried like a headless one, and a request whose window leaves under the 4096-token floor for the answer is never sent with a clamp of a few tokens; a retry after compaction is no longer clamped from pre-compaction usage, and print mode no longer fails a run whose overflow was recovered (engine/interactive-overflow)
- git tab: the side panel's Git tab reads top to bottom as the branch with its ahead/behind, the changes (staged and unstaged, `enter` opens the diff), and a commit message box; the branch list opens only on `b` and the graph only on `g`; graph columns keep a gap and cut with `…`; a git warning on a successful write (a CRLF notice) is shown dimmed, not as an error; each foot shows only the keys of the focused pane (git-tab-layout)
- tui: the Jobs tab has a shell at its top, in the session's folder; its program is chosen in Settings → Harness → Jobs → Shell (the shells found here, each with its path; the default is the login shell, or on Windows the Windows Terminal default profile, else PowerShell; `SPIDAIR_SHELL` overrides it; it applies at the next shell start): enter or a click focuses it, ctrl+\ gives the keys back, alt+1 to alt+9 and alt+0 go to the shell while it has the keys, the divider is dragged or moved with alt+shift+↑/↓ and kept for the session, `/restart` and a session switch end it; the Jobs list marks each job with one filled circle (green done, red failed, running breathes) (panel-terminal)
- security: four of gitleaks' vendored sample lines that GitHub push protection reads as tokens are replaced by a note, so branch exports can reach the public CI again (gitleaks-samples-public)
- security: the CI secret scan allows the guard's vendored gitleaks false-positive samples and rule file (test data), so the published tree scans clean again (gitleaks-fixture-allow)
- secrets: the values of a `.env` or credential file in a directory the agent works in or names (a `cd`, a path in a command, a `read` path) are hidden from tool results, in every form the guard knows (raw, base64, hex, reversed, spaced), also when the agent reads them through a run-time file name, and a secret file a blocked call names is learned too (guard-learn-referenced)
- session: a tool result with no call before it (an imported session, or two panes that wrote one file) is sent to the model as text, not as a tool result, so Anthropic, OpenAI and Gemini no longer refuse the next request with a 400 (engine/session-durability)
- session: a user or assistant message is on disk before the next step shows it, and a new session's name is synced to its folder, so a power cut keeps them; the sync costs about 3 ms per user prompt and per model reply (engine/session-durability)
- resume: `/resume` reads the session before it moves the run into the session's folder, so a session that cannot be read leaves the run where it was (engine/session-durability)
- session: an old session file (format v1 or v2) is upgraded through a synced temp file, so a kill during the upgrade leaves the file whole (engine/session-durability)
- resume: a session whose chain does not reach its first entry says how many entries are left out of the conversation (engine/session-durability)
- session: opening a session that another spidair process has open says so once and suggests `/clone`; both still write to it (engine/session-durability)
- secrets: a value a `.env` gains mid-session, and its base64, hex, reversed and spaced forms, is hidden from the next tool result the model gets; provider token formats (gitleaks rules, a Discord bot token) and a PEM key with altered armor are hidden; `curl`/`wget`/`nc`/`scp`/`rsync` uploads of a file named at run time are blocked (guard-leak-hardening)
- resume: a tool result that arrives after another pane's message is paired with its call (the call's error placeholder is replaced in place), and a result with no call at all is sent as user text (not dropped); the provider no longer sends a request the API refuses with 400 for such a session (provider-tool-order)
- compaction: a session file with a blank, torn or non-UTF-8 line still compacts (the lines are skipped as the session skips them); a run with one prompt and a long tool loop can be compacted (the cut lands on an assistant message, keeping each call with its result); a compaction that would drop nothing is refused instead of written (engine/compaction-durable)
- subagents: an engine exit (quit, SIGTERM, SIGHUP, restart) and a cancelled call leave a running subagent run `interrupted (engine exit)`, resumable by a reply, instead of `stopped` (only `subagent action=stop` stops a run for good); a run queued when the engine ended starts from its full task on a reply, and each session's engine adopts only its own runs; run records are written atomically and an unreadable one is logged, not silently dropped (runtime-exit-adoption)
- subagents: a background run that finished before its result reached the conversation, when the engine stopped or crashed, is delivered to its session at the next start, once, as its job result; before, the result was lost and the run was listed nowhere (runtime-delivery)
- subagents: the Agents tab lists a run from before sessions (no session recorded) only in the folder it ran in, and an unfinished one only for 24 h after it started; before, another folder's old queued runs appeared in every session (engine/legacy-run-scope)
- provider: a headless run whose input leaves the context window no room for a 4096-token answer is not sent with a shrinking limit: the guard compacts the conversation and retries it once, as for any context overflow (engine/provider-overflow)
- release: the archive smoke runs the Windows ConPTY and console tests against the unpacked zip (`SPIDAIR_SMOKE_BINARY`), so a release proves the paste fix in the shipped binary (release-conpty)
- tools: `usage` tool shows the model the same provider quota report as `/usage` (windows, percentages, reset times) and tells it to relay that to the user, so it can plan scheduled work around resets (usage-tool)
- provider: a model or external program that goes silent ends the request as a stall after the idle limit (five minutes by default): an external program that accepts a request and says nothing is stopped with a retryable error instead of hanging until Esc, and a model stream of only keep-alive comments or pings is no longer kept open forever (provider-idle)
- provider: a model request that fails before its first content (an Anthropic `overloaded_error` after the HTTP 200, a dropped connection, an idle stall) is sent again within the same three retries and backoff, so the answer is one stream; a stall after text was sent is not retried, and a local endpoint whose response head does not come within 15 minutes is not retried (retry-first-content)
- compaction: a long session is compacted in time that depends on the context it summarizes, not on the size of its file: the file is no longer read whole under the session lock, and the compaction runs off the async worker (compaction-offlock)
- resume: a resumed session streams its history from the file, and a compacted session shows a one-line summary for the tool output before its last compaction instead of holding all of it: a 30 MB session holds 3 MB on the screen, and the resume peaks at 50 MB instead of 104 MB (engine/stream-resume)
- cache: after a `/compact`, the model-switch and thinking-change cache warnings and the idle "Compact first?" question no longer size the next send from the usage before the compaction (the 431k-token warning of spidair-private#35); the compaction left no warm cache to lose, so none is shown until the next answer (engine/compact-cache-estimate)
- import: `/import` (and the resume panel's sesync tab) writes the session through a temp file and links it into place, so a cut import leaves no file under the session's name; a session already imported is brought up to date from its source when spidair has written no entry in it (a copy made before the #31 and #34 fixes is replaced), and otherwise kept with one line saying why; a copy open in another spidair is not touched (engine/import-durability, risk 6)
- sessions: a file system that refuses hard links (FAT, some network mounts) keeps its sessions: the first message creates the file under its name and syncs it; a failed first write says the session file could not be created and that the message was not saved, and the next message tries again (engine/import-durability, risk 8)
- sessions: an append after another program replaced the session file under its name reads the file that is there now, not the one it had open (engine/import-durability, risk 9)
- resume: a session brought over from another tool that records another existing folder asks before the run moves there; "no" keeps the run and the session in this folder; the root and the home directory are refused for such a session (engine/import-durability, risk 10)

## 2026-12-15
- release: version 0.2.8 (windows: a multi-line paste in a ConPTY is one editor buffer: the line feed is an Enter with Control, so the paste was submitted line by line; a blank line in an LF paste is kept; #33)
- release: version 0.2.7 (windows: a multi-line paste is one editor buffer when the console sends its bracketed-paste markers as keys (herdr, ConPTY), and a CRLF is one newline; #33)
- tui: `SPIDAIR_INPUT_TRACE=1` writes each raw terminal event (kind, key, modifiers, state) and the UI loop's steps to spidair.log; any other value is a file, as before (windows-paste-conpty)
- windows: a multi-line paste in a ConPTY (the operator's #33: herdr `send-text`, the ConPTY probe) is one editor buffer: a line feed arrives as Enter with Control, so the paste was not recognised and each line was submitted; a CRLF is one line break, and a blank line in an LF paste is kept (windows-paste-conpty, #33)
- release: version 0.2.6 (windows: /restart and a pasted block with newlines on the console; `/revert`; `/resume` of a session of another folder moves the engine there; `/import` of a Claude Code session keeps its tool calls and thinking; search: page tables, `recency`, `queries`, `source_check`)
- windows: a multi-line paste is one editor buffer when the console delivers the paste's bracketed-paste markers as key presses (a ConPTY or herdr paste) or as a plain burst with CRLF line ends: nothing is submitted by the paste, and CRLF is one line break (windows-paste-markers)
- import: a Claude Code session brought over with sesync keeps its tool calls and results (paired, with spidair's names for the tools it has) and its thinking, which is shown but never sent back to the provider; an omp or Pi session's thinking is not sent back either, and a result with no call is shown as user text instead of breaking the next request (engine/import-tools-thinking, #34)
- resume: `/resume` (the panel or an id) of a session another existing folder records opens the session in that folder, in the running engine: the tools, the footer, the project's context files, the prompt, the hooks and the approvals follow the folder, the conversation is drawn, and the next prompt is saved into the session's own file; a folder that is gone still opens the session here with one line saying so (engine/resume-switch-folder, #30)
- tui: `/revert` and `/tree` take the queued messages out of the queue (they do not run after the move) and put them in the editor below the prompt, a notice counts them; `/revert` names the files the reverted turn changed by the prompt's entry, not its text (engine/revert-followups)
- tui: `/revert` goes back to before your last prompt and puts its text back in the editor, to edit and send again; a running turn is aborted first; a second `/revert` goes one prompt further back; the files the agent changed are not restored (`/rewind` does that), and the notice says so when that turn changed some (engine/revert)

## 2026-12-14
- search: `fetch_content` reads a page's tables and long lists that readability dropped (python.org's release list, the ECB rate table), and no longer returns a page's "interactive scripts did not run" notice as its content (engine/search-fetch-tables)
- windows: `/restart` (and the restart after `spidair update`) hands the console to the new build: the old process stops reading keys and waits, so the typed input is no longer split between two engines (before, most keys typed after a restart were lost; issue #33, the likely cause of #29); a pasted block with newlines is one prompt, not one prompt per line (engine/windows-restart-handover)
- resume: `/resume` (the panel or an id) of a session another existing folder records does not move the engine: one line names that folder and the `spidair --session <id>` that opens the session there; the in-process switch is a follow-up (engine/resume-hand-over)
- start: `-c` and `--session` of a session another existing folder records start the engine in that folder: tools, footer, project files and child agents follow it; a folder that is gone opens the session here with one line saying so (engine/resume-startup-folder)
- library output: no library crate writes to the terminal while the TUI runs. The settle timeout ("the subscribers did not handle the turn's events within 2 s"), a refused prompt, a failed automatic compaction, the Google and OAuth token refresh notices and the extension timer's notices are one line in spidair.log; a refused prompt and a failed automatic compaction also show as an info notice. Clippy denies `print_stderr` and `print_stdout` in the library crates; the CLI commands, print, line and rpc modes, and the startup before the screen opens allow them with a reason (engine/no-raw-prints, #32)
- search: a web search lists the official and primary sources first (the query's own project or company domain, `.gov`, `.edu`, `.int`, arXiv and DOI, a GitHub owner the query names) and the known content farms last; the engine's order holds within each group (engine/search-primary-sources)
- spidair: an extension that aborts a run (loop-guard on a repeated reply) now writes `[ext <name>] aborted the run` to spidair.log; the bench reply that tripped it no longer repeats (engine/sse-cut-investigation)
- search: the headless Chrome behind `web_search` mode=answer and `gemini_answer` is ended with its helper processes when spidair exits, in every mode (print, interactive, rpc, a subagent child) and on a repeated Ctrl-C; a run used to leave about 50 chrome-headless processes behind (engine/search-chromium-teardown)
- search: `web_search` takes `recency` (day, week, month or year; web mode): SearXNG gets the window as its time range and DuckDuckGo as its date filter; a week on SearXNG is a month window with the dated hits of the last seven days kept; operators in the query (`site:`, `filetype:`, quotes) reach the engines as written (engine/search-recency)
- search: a web result shows the day its page was published when SearXNG reports it (`1. Title (2026-12-10)`); the day is kept in the stored results too (engine/search-dates)
- search: `web_search` takes `queries` (2 to 5 phrasings, web mode): they are searched together and their hits merged round by round, each URL once; a phrasing nothing answers is named under the results; the researcher agent's `queries` call now works (the `workflow` argument in its prompt is ignored) (engine/search-multi-query)
- search: `source_check` is implemented: give a claim and 1 to 5 source URLs and it fetches each page and quotes the passage that shares the claim's words and numbers, with its URL and a content fingerprint; verdict `supported`, `unclear` (read the quote) or `missing-evidence`; it cannot tell a contradiction (the research and evidence agents name the tool, and it was dropped before) (engine/search-source-check)
- fetch: a PDF with no text layer (scanned or image-only) says so and that the engine does not OCR it, so the answer can name the gap instead of guessing (engine/search-pdf-ocr-hint)
- search: a SearXNG gateway answer of 502, 503 or 504 is retried once after half a second (other errors are not); the search log names the failed backends' reasons, without the query (engine/search-backend-reasons)
- tests: the chaos-declares files are rustfmt-clean again (the lint job failed on three hunks of the merge; formatting only) (engine/chaos-fmt)
- bench: the tui-bench streaming rows stream again (a short prompt; a 25-line paste opened the paste-file dialog and the Enter answered it), and the nightly perf job reports the animation table with the streaming frame interval (engine/tui-bench-streaming)
- tests: the 50k-entry resume test has a strict nightly job: alone on a release build it must draw its first frame within the flat 10 s bar (1.9 s measured on a runner); the gate keeps 2.5 x only as a hang and crash bound (engine/nightly-big-session)
- tests: the 50k first-frame budget is 2.5 x under the gate's coverage run (the gate's other tests share its CPUs; measured on GitHub: 4.0 s alone, 10-11 s in the gate) (engine/50k-budget-coverage)
- tests: the chaos storm declares the session changes it makes (each session is its own conversation for the mock: the chaos model asks for the affinity header) and takes the busts the engine announces in its log; a bust it does not announce still fails (engine/chaos-declares)
- tests: CI runs the five cargo-fuzz targets on every change (60 s each, required) and for 20 minutes each nightly with the corpus kept; the nightly soak runs the kill -9 resume rounds at 28 per scenario and the chaos storm, on Linux (the pty suites are cfg(unix)); miri checks spidair-text; tests that passed only on a retry are listed in the job summary (engine/robustness-ci)
- spidair: `/import` of an omp session keeps its chain: entries it does not map (`model_usage`, `mode_change`, ...) are bypassed, so the resumed session shows the whole conversation, not an orphan branch; omp image blobs come over inline (a missing one as a text note); a resume whose last entry's chain breaks logs it (engine/import-reparent)

## 2026-12-13
- install: `engine/tools/install.sh --version X` (and the default GitHub install) downloads the release archive and SHA384SUMS through GitHub's redirect; before, the bootstrap saved an empty SHA384SUMS and stopped with "the archive does not match SHA384SUMS" (engine/install-redirect)
- paste: an image pasted with Ctrl+V and typed against straight away (no space after `[image #1]`) keeps its path a word of its own, so the message sends the image instead of a path glued to the question (engine/release-paste)
- tests: the resume preview's debounce test waits for its answer up to ten seconds instead of a fixed sleep, so a loaded Windows CI partition no longer fails it (engine/release-flake)
- release: version 0.2.5 (the changes of 2026-12-11 to 2026-12-13 below since v0.2.4: the save path, resume, subagent and cache fixes, and the release gate runs the Windows archive before it is published) (engine/release-0.2.5)
- tests: the provider's remaining mutation survivors are killed: the bearer token and its Debug, the local IPv6 endpoints, the network error chain, the retryable flag of a failure, the retry-after of exactly one minute, the renewal of a token only after a 401, an abort after a cancelled run, the refusal log hook, the overflow boundaries (413, a stop at the window, a length cut at 99 %), the cache TTL and idle hours, the reread price and the cache marker before a system turn (engine/mutants-provider-http)
- tests: the Gemini wire format's mutation survivors are killed: the request body (thinking levels and budgets, const schemas, strict tools, images, tool-result turns) and the stream's blocks, ids and error texts are read back from the scripted server (engine/mutants-provider-google)
- tests: the chat completions provider's mutation survivors are killed: the request body (compat switches, cache retention, effort per thinking level, empty tool list), the streamed tool calls, reasoning details and finish reasons, and the message's reasoning fields and cache markers are read back (engine/mutants-provider-openai)
- tests: the session crate's mutation survivors are killed or excluded: an index record of an entry the index does not need has no kind; the equivalence exclusions match by column, not by line (engine/mutants-session)
- tests: the 50k-entry resume test bounds its wait by wall clock and checks its budget against the app's own first-draw trace (engine/big-session-wait)
- tests: the config crate's mutation survivors are partly killed: the model resolver's glob and dedupe, the built-in provider list, the launch profile and the compaction safe-integer bound (engine/mutants-config)
- tests: the checkpoint crate's mutation survivors are killed: a missing file versus an unreadable one, a deleted or unremovable turn manifest, a turns path that is not a directory, and the restore of a file the user already deleted (engine/mutants-checkpoint)
- subagents: runs queued for the one active-run slot start in launch order, also when several are launched at once (a launch takes its place in the queue when it is made, not when its task first runs; issue #25) (engine/queue-fifo)
- subagents: a child is told it is at 80 % of its allocation (a hidden notice in its context, once per allocation level), a raised or lowered allocation applies to a running child at once, and the Agents tab shows each run's spend against its allocation (engine/budget-followup)
- subagents: a child's prompt is written to its session before its first model request, so a child killed during that request can be resumed; a reply to a run that never wrote one says so instead of "session file is gone" (engine/child-prompt-first)
- subagents: a child spends only its allocation: the parent reserves a `budget: {tokens, cost}` for each spawn (a quarter of what it has left by default), a child's spend counts up the tree, `action=budget` raises, lowers or revokes an allocation, and a child asks for more with `contact_supervisor` reason `budget_request` (engine/subagent-budget)
- subagents: the shipped-agent test reads config/agents through SPIDAIR_HARNESS when it is set, so the mutation run on GitHub has a baseline (tests only; engine/mutants-subagents)
- compact: the summary and recall tests pin the rule-clause cap, the sixty-character path limit, the edit and commit rules for failed calls, the eight-item cap of a turn, the list and fence handling of a head, the BM25 scores and the eight-KiB index cap (tests only; engine/mutants-compact)
- away: an `/afk` note typed while the agent works reaches it at the next tool boundary, not when the turn ends, and a queued away prompt is taken back when the operator is back, so it never turns away mode on again; the queue lists every queued message (#24, engine/afk-note-delivery)
- rpc: `agent_end` is written after the session file holds the run, so a client that reads the file on that line finds it (no NotFound on the first turn; rpc-agent-end-after-save)
- subagents: a restart of the engine with subagent runs working no longer loses them: each run is reported interrupted, and a reply resumes it from its session (engine/restart-children)
- subagents: regression tests for the child scenarios that already work: queue order and results under more runs than slots, a spent token budget, a silent or stuck child (stall, stop), and a refused first request (engine/subagent-scenarios)
- tests: the rpc subagent e2e's leftover-process check counts only its own run's child and the processes that carry its root dir, not every zombie of the shared test process (engine/rpc-subagent-flake-scope)
- swarm: a print, line or rpc top that opens a Leads session starts its children at the Leads depth, as the TUI does (engine/leads-mode-e2e)
- gate: the full gate's nextest runs print a PASS line per test in the CI log, so merge-lead's proof check accepts a proof test that is Unix-only (engine/gate-pass-lines)
- rewind: a checkpoint manifest left empty by a power cut no longer turns `/rewind` off for the rest of the session: the other turns stay restorable (engine/night-checkpoint-empty-manifest)
- deps: MCP client uses rmcp 3.13.0 (rejects null fields in tool-call parameters; Dependabot #2) (engine/dep-rmcp-3.13)
- resume list: a session whose first prompt was cut inside a character (a crash, a power cut) shows its next prompt as its label instead of "(no messages)" (engine/night-first-user-label)
- subagents: a child at the depth limit is told in its prompt that the subagent tool is withheld, so it does the work itself instead of looking for the tool (engine/night-child-withheld-note)
- subagents: a spawn result says which started children have their subagent tool withheld at the depth limit (engine/night-child-spawn-note)
- session: a kill during a new session's first turn no longer leaves an empty or torn session file that will not open; the first lines appear whole (engine/night-first-turn-file)
- models: an Anthropic OAuth request that the server rejects with 401 refreshes the login and is sent once more; the login's expiry is checked against the wall clock, so a laptop that slept refreshes at once (engine/night-oauth-401)
- away: a bridge notice (gh-bridge, agent-bridge typed into the pane) no longer ends away mode; only the operator's own typed message does (engine/night-away-injected)
- away: the report that ends away mode reaches the agent as a hidden notice (`Effect::SystemNotice`), not a queued steer: Alt+Up cannot take it back, and a restart carries it until it is sent (engine/night-away-report-effect)
- rewind: a `/rewind` that a crash or a write error cut short can be run again; the files it already put back are no longer reported as changed outside (engine/night-checkpoint-restore-retry)
- agent: a request that overflows the context window is compacted and sent again once, with the line `context full: compacted N entries and retried`; a second overflow ends the run with its error; `compaction.modelOverrides.<id>.overflowRetry: false` turns it off for a model (engine/night-overflow-retry)
- subagents: the depth a spawn may reach follows the session's swarm mode: Simple lets a manager start workers (a manager was given no `subagent` tool before, so `spidair-manager` could not start anything), Leads one level more; `/swarm` and `set_swarm_mode` apply to the children started after the switch; the agent list leaves `subagent` out where its level may not spawn (engine/night-child-subagent-tool)
- session: a session whose last entry lost its newline (a power cut, a write cut short) resumes with that entry, instead of failing to load its context with "entry … not found"; the next message adds the newline (engine/night-torn-last-entry)
- models: a local OpenAI-compatible model (llama-swap on the LAN or localhost) gets 15 minutes for its response to start, a cold load and a long prefill; the five-minute silence limit within the response is kept; `responseTimeoutSecs` and `idleTimeoutSecs` in a provider's `compat` set both (engine/night-stall-limits)
- tests: no change for a user; a kill -9, a compaction and two panes on one session are tested at random points of a turn, on the real binary, for the resume path (engine/night-sessions-scenarios)
- tests: the spidair suite passes in a shell that runs a spidair session (no change for a user): a test child drops the engine's own `SPIDAIR_*` and `PI_*` variables, the in-process build reads the subagent depth, limit and budget from the environment it is given, and the resume fixture test accepts a build without the `gemini` feature (engine/spidair-hermetic-tests)

## 2026-12-12
- models: a Claude request with thinking on a small output limit sends a budget of at least 1024 tokens and below `max_tokens` (or no thinking when the limit has no room for it), and never a `max_tokens` above the model's own limit; the API refused these bodies with a 400 (engine/night-thinking-budget)
- models: a model request that goes silent for five minutes (no response, or no bytes) ends as a stall the run can report and the operator can resend, instead of waiting forever; a stalled connect is retried (engine/night-stream-stall)
- models: parallel tool calls from an OpenAI-compatible model that numbers every call 0 arrive as separate calls, not one merged call (engine/night-openai-tool-index)
- deps: PDF text in fetch_content uses lopdf 0.48 (upstream fixes to text extraction from some fonts; Dependabot #10) (engine/dep-lopdf)
- tests: the compaction numbering test (`#N` parity with pi-vcc) checks a recorded fixture instead of running node on a private checkout path, so it runs on every machine and in CI (engine/compact-numbering-fixture)
- tests: the external editor's fake-editor tests no longer fail about one run in three with "Text file busy": the scripts run as `sh <script>`, so nothing just written is exec'd (engine/external-editor-etxtbsy)
- cache: a model switch or a `/thinking` change that makes the next prompt re-read the context warns at the switch, with the re-read tokens and dollars; the idle-cache question names the dollars too (engine/cache-bust-warn)
- deps: tiny-skia 0.11 -> 0.12 (the boot animation's spider is drawn by it; the pixels are checked against a fixed checksum in the tests) (engine/dep-tiny-skia)
- plan: `propose_plan` is declared from the first request while plan mode is on (started with --plan or the setting, or turned on later), and the plan's read-only list grows: the session tools, the lookups, and `job` for wait and status only (engine/plan-mode-eager)
- deps: nix 0.31 -> 0.32 (process groups, signals and the process-tree kill; no user-visible change) (engine/dep-nix)
- deps: base64 0.22 -> 0.23 (kitty image and browser frame encoding are unchanged; no user-visible change) (engine/dep-base64)
- plan: in plan mode the model can load the plan bundle (`enable_tools`, `tool_search` pass the gate) and call the tools it loads (`use_tool` is judged by the tool it runs), so `propose_plan` is reachable and its plan opens for approval (engine/plan-mode-propose)
- tui: a mermaid fence that is still streaming shows as the line `◆ diagram: drawing…` (its source is not shown), and the Diagrams tab shows how many of its lines arrived; a fence the stream cut falls back to its source when the message ends (engine/mermaid-streaming)
- mcp: MCP support moves to rmcp 3.12.1 (upstream fixes: the SSE retry interval is kept across reconnects, a Router's requests are validated; process-wrap 11 underneath) (engine/dep-rmcp)
- steering: a message queued while a `subagent reply` waits for an active-run slot reaches the agent at once instead of after the wait; Esc sends the queued messages (it no longer drops them when the reply holds the call); interrupting a reply no longer stops its child, which stays resumable (issue y0c0ms/spidair-private#12) (engine/steer-queue)
- ci: the nightly gate runs the gemini browser tests with Chrome's sandbox off on GitHub's Linux runners, as the merge gate does: `tools/gate.sh` sets `SPIDAIR_BROWSER_NO_SANDBOX` there (it was only in ci.yml, so nightly failed 9 browser tests on 2026-12-12) (engine/nightly-sandbox)
- extensions: an optional side-panel tab is no longer in the core binary; the core shows no such tab and ignores its old settings block (engine/cluster-extension)
- release: no change for a user; the nightly run builds both archives and runs each unpacked binary through the golden path, as a release does, and zizmor and gitleaks are one required job on every pull request, push and release (engine/release-gates)
- subagents: a subagent run whose spidair process died (a crash, a kill, a power cut) no longer stays `running` forever: the next start marks it `interrupted`, with the reason in its output file and as its last activity; `subagent reply` on it revives it from its session as a finished run is revived (engine/orphan-runs)
- usage-wait: no change for a user; the 8 h wait cap and the local-time handling across a DST change are now tested at the exact millisecond and the exact offset change (engine/mutants-followups)
- session: no change for a user; session ids, the compaction projection of a context and the token sums of the session statistics are pinned by tests (engine/mutants-followups)
- provider: no change for a user; SSE events split across reads, the server's retry delay and the backoff are pinned by tests (engine/mutants-followups)
- ci: the mutation run is sized per crate, a shard whose runner was lost is retried once, and its summary lists caught, missed, timeout and unviable per file; caught mutants go from provider 79.4 % to 93.3 % and session from 95.6 % to 99.5 % (run 48972302365) (engine/mutants-followups)

- startup: spidair starts on a machine or container image with no CA certificates (an empty `SSL_CERT_FILE` or `SSL_CERT_DIR`, a minimal image): it no longer exits with "No CA certificates were loaded"; HTTPS uses the Mozilla roots bundled in the binary, one line on stderr says so, and a plain `http://` provider answers as before (engine/no-ca-certs)
- config: a `settings.json` that is not valid JSON (cut by a power cut) no longer stops spidair from starting: the defaults are used, the file is left as it is, and the reason goes to the terminal and to `spidair.log` (engine/robustness-crash)
- auth: a login or token refresh after a crash no longer fails with "auth.json is locked by another process" for up to two minutes: the lock records its holder's pid, and a lock whose process is gone is taken over at once (engine/robustness-crash)

- provider: a model run is no longer refused with "role 'system' must precede an 'assistant' message" when a tool change is anchored to a prompt that another prompt follows before the reply (a queued prompt or a compaction summary): the change goes after the run of prompts, before the reply; the request validator enforces this rule with the follow rule (engine/system-turn-precede)
- auth: signing in or storing a login on Windows waits for another process's lock on `auth.json` instead of failing with "Access is denied" when the lock is being released (engine/lock-pending)
- auth: storing a login on Windows waits for an `auth.json` another program has open (a scanner, a reader) instead of failing with "Access is denied" (engine/deflake)
- tests: the edit pane's quit-keys test and the gemini browser test no longer fail under load: the keys wait for the external editor to hand the terminal back, and the browser launch allows 60 s in the test (the product keeps 20 s); the CI runner's apt step no longer depends on the Microsoft source (engine/deflake)
- logs: a line of `spidair.log` is written in one piece, so two spidair processes (or an external provider's adapter) appending to the same log no longer interleave inside a line (engine/log-atomic)
- subagents: a subagent that has `bash` also gets `job`, so it can wait for a command that moved to the background instead of ending its run (engine/worker-job-tool)
- provider: a tool loaded mid-session (`enable_tools`, `tool_search`, an MCP bundle, a prompt that names a bundle) is placed after the turn it was loaded on, not after a message count, so it never costs a prompt-cache rebuild and a request never carries a system turn after an assistant turn (the API's 400, claude-opus-5-5, 2026-12-11); a resumed session places each load where the earlier process did, and a compaction that removes that turn moves the load once to the first user turn (engine/tool-change-anchor)
- update: an install (`install.sh --from`, `spidair update`) keeps the version folder a running spidair executes from, also when its binary was replaced while it ran; an install no longer fails when an old folder cannot be removed, and on macOS it removes no old folder (no list of running programs is read there) (engine/prune-in-use)
- subagents: a subagent started after the running spidair's binary was replaced or removed starts from the running copy instead of failing with `(deleted)` until a restart; the engine's own startup re-exec uses the same fallback (engine/prune-in-use)

## 2026-12-11
- docs: the engine's knowledge bundle (`knowledge/`, OKF v0.1): an index, 10 architecture pages, one concept per crate (49), policies, decisions and playbooks; `gate.sh fast` and CI check its format, links, one Crate concept per crate, and warn when a crate's public surface changed after its concept's `verified:` date (docs/okf-bundle)
- provider: a request whose messages would put two system turns together (a tool change next to another one, or a resumed path with a system turn) sends one system turn in place, and the API's 400 for one is logged to `spidair.log` with the error, the role of each message and the start of the body, redacted (engine/system-turn-order)
- resume: a resumed session keeps the prompt cache: the first request after a `/restart` or `--session` resume declares the tools the session loaded where the earlier process did (no re-send of the conversation); the `enable_tools` menu is the same in rpc, print and interactive mode, and loading a bundle the mode cannot serve says so (`ask_user is not available in print mode`) (engine/resume-keeps-cache)
- git tab: the commit graph is drawn as a picture by default on a terminal that shows kitty or sixel images (herdr panes included), the text lanes elsewhere; `panel.gitGraph: "text"` in settings.json or `SPIDAIR_GIT_GRAPH=text` keeps the text lanes, and `SPIDAIR_GIT_GRAPH=image` still asks for the picture (engine/git-graph-default)
- tests: the mock Anthropic checks the prompt-cache invariant of every session it serves, so every e2e test is a cache test: a request that moves the cached prefix without a declared compaction, switch or new conversation fails the test (engine/mock-cache-invariant)
- prompt cache: a replay gate runs one session in one process (a tool loaded before a compaction, the compaction, thinking turns, a provider rebuild) and fails on any request prefix that moves; every prompt-cache bust is also appended to spidair.log as `cache bust: ...` (engine/cache-replay-gate)
- build: `spidair --version` and the first line of `spidair.log` name the build: `0.2.4 (dev, <commit>[+dirty], built <date>)` for a dev build (the commit, whether the tracked tree was dirty, the build date), and the version with its commit for a release; the restart line says the same (engine/build-identity)
- startup: a dev build five or more merges behind `origin/main` shows one warning line in the transcript, naming the commit and up to three newer merges with cache, 400 or crash fixes; off with `build-identity.warn: false` in the settings (engine/build-identity)
- update: `engine/tools/install.sh --from` names a dev build's folder `<version>-<commit>`, so a later dev build of the same version does not overwrite it, and prunes the old folders by modification time, so a hash-named folder no longer stops the prune (engine/build-identity)
- tests: the gemini browser tests run one at a time with a longer fixture timeout and one retry, so a slow Chromium start on a CI runner is no longer a failure (engine/gemini-tests-serial)
- sessions: a session opened while another pane is saving it waits for the save on Windows instead of failing with "another process has locked a portion of the file" (engine/session-read-lock)
- tests: the tool e2e tests create their scratch dir first, so they also run from a nextest archive on another machine (CI's Windows partitions) (engine/ci-green-2)
- provider: no change in what is sent; the request's messages, tools and prompt-cache prefix, the tool-change placement and the cache accounting are pinned by tests the mutation run had missed (engine/mg-provider-wire)
- docs: the CI rustdoc step (`deny, docs, machete`) documents private items and builds clean under `-D warnings`: broken or ambiguous intra-doc links and unclosed HTML tags in the doc comments are fixed; only `private_intra_doc_links` stays allowed, since public items link private helpers (engine/rustdoc-links)
- ci: a change that touches no engine, extension, config, package or workflow file skips the merge gate's jobs (the required check still reports), and the Windows whole-suite tests run in three parallel partitions of one archive, so the merge gate waits less (engine/ci-speed)
- tests: the mock Anthropic answers a request body the real API would refuse (a conversation that does not start on a user turn, a system turn not after a user or assistant turn, an unanswered tool call, an empty turn, more than four cache breakpoints, thinking outside an assistant turn) with the API's 400, so every test that uses the mock checks the request shape (engine/wire-guards)
- tests: a property test sends random sessions of messages, failed requests, tool loads and unloads, compactions and edits through the request builder, and checks every body against those rules and that the cached prefix only grows (engine/wire-guards)
- types: the test suite now fails on the remaining surviving mutants in the shared types (path canonicalisation, thinking levels, subagent names, startup trace, tool availability, ids); no behaviour change (engine/mutation-gaps-types)
- edit pane: on Windows a file under a folder whose name is written in the 8.3 short form shows its path relative to the folder again, where it showed the whole path (engine/ci-green-2)
- gate: a failing test in the coverage run prints the last lines of its own output under its name, so a CI log says why it failed (engine/ci-green-2)
- ci: the gemini browser tests run Chrome without its sandbox on the Linux runner only, set by `SPIDAIR_BROWSER_NO_SANDBOX=1` in the workflow; a user's browser keeps the sandbox (engine/ci-green-2)
- tests: the agent and session suites fail on the surviving mutants of the agent-session run: the clear of the queues, the compaction schedule and count, the job deliveries and the job tool's declaration, the single-flag dispatcher mode, the usage-limit wait and its parsing, the session index, migration, saver and context projection; no behaviour change (engine/mg-agent-session)

## 2026-12-10
- cache: after compaction shortens a conversation, a tool loaded earlier stays at one place instead of moving to the end every turn, which made every turn a prompt-cache miss until the conversation grew back (engine/tool-change-shrink)
- ci: the published tree's gitleaks config allowlists the three extension test fixtures that carry key-shaped test text (engine/gitleaks-fixtures)
- ci: the published crate builds cleanly on rustdoc (three docs linked to private items) and the workspace's minimum Rust is 1.96, which its dependencies already require (engine/ci-fixes)
- gate: a failing test in the coverage run is named in the gate output again when CI colours its output (engine/ci-green)
- update: on Windows, switching or rolling back the installed version no longer fails with "Access is denied" (engine/ci-green)
- edit pane: on Windows a file in a repository gets its changes marked and its diff shown, where it said "outside the repository" (engine/ci-green)
- git tab: on Windows the repositories below the folder are listed with / between their folders (engine/ci-green)
- command guard: on Windows a device path written with forward slashes (`dd of=//dev/sda`, `mkfs.ext4 //dev/sda1`) is refused like `/dev/sda` (engine/ci-green)
- extensions: a process that an extension effect runs is ended with the processes it started when it times out, on Windows too (engine/ci-green)
- provider: two tool changes landing at the same point no longer send two system turns back to back (the API answers 400 "role 'system' must follow a 'user' message or an 'assistant' message"); they are folded into one, and a change ahead of the first message opens the request as a user turn (engine/system-adjacent-fix)
- docs: the release guide's signing step no longer names a machine-specific key store path; the seed is read from the signer's own offline store (engine/ci-doc-key)
- release: the GitHub workflows are hardened (every action pinned by commit, read-only token by default, gitleaks on the published tree, actionlint and zizmor on the workflows); nightly runs only the full gate and the audit; a release is a draft until the maintainer attaches the offline ML-DSA signature and approves the publish job; engine/docs/CI.md is the procedure (engine/github-ci)
- cache: a tool loaded mid-session is declared once; a later redefinition or a reordered tool list no longer moves it to the end of the conversation, so the cached prompt prefix stays the same from one request to the next (engine/announce-pinned).
- release: version 0.2.4 (welcome: alt+1-3 resume the row when it exists, else the side tab; plain digits type, GitHub #7; herdr: a stale pane file is replaced silently, failures reach spidair.log in every mode, nothing at startup on screen, #6).
- windows: the spidair test suite's install-script, Antigravity-notice and tool-test temp-dir checks pass on Windows as on Linux (engine/windows-test-triage)
- release: the CI runs on GitHub (`.github/workflows`): every pull request and push to main runs the gate's checks on Linux, the whole test suite natively on Windows (the gnu target the archive ships), the Windows file-I/O group and a golden-path smoke test of the built binary on both OSes; a `v*` tag builds the archives, smoke-tests each one on its own OS and drafts the release for a maintainer to publish (engine/github-ci)
- welcome: alt+1 to alt+3 on the welcome screen resume the row they name (the Resume list labels them `alt+1`…`alt+3`, the hint says `alt+1-3 resume`); when that row does not exist the key is the side panel's tab, so alt+3 opens Files with two sessions. A plain digit types into the prompt again (engine/welcome-alt-resume-2)
- herdr: starting spidair in a pane no longer prints a herdr warning or footer status: a pane file of a dead pid, or of a pid another program uses now, is replaced silently, and a live other spidair keeps its file with one line in spidair.log; a failed herdr command writes its command, exit status and stderr to spidair.log from the first command of the session, in print, line and interactive mode (engine/herdr-quiet-2)
- release: version 0.2.3 (Windows: a session save no longer fails at the end of a longer turn: one handle under the append lock, side files replaced with retries, failures logged, GitHub #5; herdr extension targets the pane's session and logs failures instead of warning, #6; welcome: 1-3 resume, alt+1..9 stay the side-panel tabs, #7).
- release: version 0.2.2 (Windows: paste an image from the clipboard, GitHub #2; the open session's file is never deleted or replaced, a failed save is said once and /clone saves to a new file, GitHub #5).
- herdr: every herdr command in a pane gets the pane's own socket (`HERDR_SOCKET_PATH`) and its named session (`HERDR_SESSION`). A failed command no longer prints `Warning: [ext] herdr: run_process failed` on the screen: its command, exit status and stderr go to spidair.log, (engine/herdr-ext-quiet); the status line that said so was removed again (engine/herdr-quiet-2, #6)
- welcome: alt+1 to alt+9 always select the side panel's tabs, the welcome included (alt+3 opens Files). The welcome's resume rows are taken with a plain `1`, `2`, `3` while the prompt is empty; the hint line says `1-3 resume`. A digit typed into a prompt that has text, or with no such row, types (engine/welcome-resume-keys)
- tui: Ctrl+V pastes an image from the Windows clipboard (a Win+Shift+S screenshot, or a PNG copied from a browser) as an `[image #N]` marker; macOS still has no clipboard image reader (engine/windows-clipboard-image)
- session: a long answer with a fenced block and a table no longer fails the save with "session not saved: Access is denied" on Windows: the session file is only appended to, and the session's index file is replaced with a few short retries when another program holds it; a failed index write never fails a save (engine/session-save-windows)
- session: a save reads the session file only through the handle that holds its lock, so a long answer no longer hits a locked range on Windows; a failed index write and a failed save of an event are written to spidair.log (engine/session-save-windows)
- session: a session file another spidair has open is never deleted, rewritten or replaced: Ctrl+D on its row in `/resume` or on the sesync tab is refused with the reason, and the format upgrade on open waits for it (engine/session-delete-guard)
- import: `/import` never overwrites a file and never touches the open session; it opens or creates the picked one (engine/session-delete-guard)
- session: when the session file was deleted or locked by another program, the save is said once ("this session is no longer being saved"), logged with its path and operation in spidair.log, and `/clone` saves the conversation to a new session file from memory (engine/session-delete-guard)
- resume: ctrl+r on the `/resume` panel renames the highlighted session inline (enter saves, esc cancels): the name is a `session_info` entry, the one `/name` writes, and the row shows a session's name as its title once it has one; sesync rows cannot be renamed there (engine/resume-rename)
- resume: the `/resume` panel shows a preview of the highlighted session beside the list when it is at least 90 columns wide: the folder, model, created and updated times and the message count, then the last messages (a tool call on one line), newest at the bottom; the read is off the UI thread, debounced while the cursor moves and kept per session (engine/resume-preview)
- tests: the chaos storm no longer reports a stalled input when the terminal emulator used by the tests panics (a wide character in a one-column grid); the reader keeps draining the app's output (engine/chaos-paste-stall)

- update: tests cover the check (newer, up to date, a named version that is not a release), the listing failures (HTTP status, private repo hint), the checkout refusals and the /update check dialog, which installs nothing without a yes (engine/coverage-1210)
- restart: tests cover the scheduled restart (once per turn, forced, blocked by running work), the restart tool's argument errors, `/restart`, and the hand-over refusals (session moved, session file gone) (engine/coverage-1210)
- google: tests cover the Google AI sign-in import failures (store, refusal), the client-less row, the expiry wording and a copy-code login that cannot be stored (engine/coverage-1210)
- login: tests cover the dialogs of a closed window, an external provider that does not start, the API key store failures and the paste exchange (refused, cancelled, unstored) (engine/coverage-1210)
- oauth: tests cover the sign-in and refresh failure messages, the store and lock folder, the refresher step and the callback server (engine/coverage-1210)
- choices: `spidair choices` tests cover the usage errors, the no-choice pickers, the session that cannot open and the native pickers (engine/coverage-1210)
- tests: mutation-gap tests for spidair-lazy (10/10 survivors killed), spidair-search (27/40; the rest are stderr-only or equivalent) and spidair-boot first_frame (20/24).
- tui: `/usage` shows its report read-only: no filter line, no highlighted row, typing changes nothing; Esc, Enter or q closes it, PageUp and PageDown scroll a long one. `/changelog` is the same read-only report (usage-readonly)
- sessions: `spidair --session <id>` opens that session (a full id or a unique prefix of six characters or more, this folder first, then every folder); an unknown id is an error and no empty session is created. Before, the id was taken as a file name and a new empty session opened on the welcome screen (session-by-id).
- cluster: no Prometheus, Grafana or GPU address is built in: with `enabled` but no `cluster.url` the tab says "Cluster not configured" and fetches nothing; `cluster.url`, `cluster.grafana_url` and `cluster.gpu_boxes` come from settings.json (public-cleanup)
- search: no SearXNG URL is built in; without one the SearXNG step is unavailable and the chain goes on to DuckDuckGo; set `searxngBaseUrl` in web-search.json or `SPIDAIR_SEARXNG_URL` (public-cleanup)
- update: the default release source is the public GitHub releases of `y0c0ms/spidair`; `update.repo` or `SPIDAIR_UPDATE_REPO` names another repository, and a Forgejo `update.baseUrl` is read through its own API; the ML-DSA-65 check of SHA384SUMS is unchanged (public-cleanup)
- browser: `spidair browser setup` names no fork repository: set `SPIDAIR_BROWSERMCP_REPO` or pass `--repo` when a checkout is missing (public-cleanup)
- skills: no cluster folder is built in; `skills.clusterPaths` names them, and the repo's example config has none (public-cleanup)
- feedback: no Forgejo URL by default; a report queues an issue only when `forgejo_url` is set (public-cleanup)
- install: `engine/tools/install.sh` installs from GitHub `y0c0ms/spidair` unless `SPIDAIR_UPDATE_URL` and `SPIDAIR_UPDATE_REPO` say otherwise (public-cleanup)

## 2026-12-09
- release: version 0.2.1 (public Windows and Linux builds of main after the 2026-12-09/10 merges: cache-bust fix after /login, Antigravity /usage, git graph image, narrow side view, native pickers).
- provider: the native mid-conversation tool record lives with the cache stats, which every provider of a run shares. A provider rebuilt after `/login` or a settings change started a record of its own, so its first request put every tool loaded so far into the `tools` array and busted the whole cached prefix (seen live: "tool list changed (added subagent, recall)", ~686k tokens, right after a sign-in). The cache gate test now rebuilds the provider mid-session.
- interactive: a prompt-cache bust is also told to the agent, as a hidden notice on its next request (the operator treats a bust as critical: the agent names the cause and proposes a fix).
- usage: `/usage` and the status line show the Google Antigravity quota per model family (Gemini, Claude, other models): each family's lowest remaining share as used percent with that model's reset time, and a row per model when the models of a family differ; the status line names the family most used (engine/usage-antigravity)
- tui: the Git tab's graph of every branch leaves stashes out: `git log --all` listed each stash and its "index on ..." commit as history.
- choices: `spidair choices --list` names the commands that need a choice when sent bare (`/model`, `/thinking`, `/swarm`, `/leads`, the panels with no native list, with the reason, and `/resume` and `/import`, which are hidden from remote clients), and `spidair choices /model [--session FILE]` prints the choices as JSON, each with the command text that applies it without a picker (engine/native-pickers)
- tui: on a screen narrower than 80 columns, an expanded side panel takes the chat's place at full width (the `<<` click, a rail icon, `alt+\` and the tab keys); `Esc`, the header's `»` or `alt+\` give the chat back, and a resize past 80 columns shows the normal column again (engine/side-narrow-takeover)
- login: `/login google-antigravity` finds the OAuth client in an installed Antigravity IDE (the first client pair of its bundle's OAuth module), after user-settings.json and before the Gemini CLI; the missing-client notice lists the IDE's install roots (engine/antigravity-ide-client)
- gate: the tab-perf idle check builds the release binary when the worktree has none; in a fresh merge worktree it ran a missing binary and reported "spidair exited at start".
- release CI: zig comes from its official tarball (pinned 0.13.0, SHA-256 checked) instead of pip, which the ci-spidair image does not have; the first v0.2.0 release run failed on it.
- guard: a write to a disk device is refused however the path is spelled: `dd of=//dev/sda` and `> /./dev/sda` now hit the same block as `/dev/sda` (engine/night-bugs-a)
- guard: a heredoc marker inside a quoted string or after `#` no longer hides the commands after it: `echo "<<EOF"` followed by `git reset --hard` is checked and refused (engine/night-bugs-a)
- guard, mcp, proctree: tests pin that every command wrapper is looked through, that `#` mid-word is not a comment, that a 4 KiB credentials file is read, that the broker's line limit accepts exactly the limit, and that a `new_session` child leads its own process group (engine/night-bugs-a)
- plan: a `>` inside double quotes is text, not a write: `rg "->" src` and `echo "a > b"` are read-only again while planning, and a real `> out` is still refused (engine/night-bugs-a)
- guard: tests pin the heredoc corners that decide which lines are checked: `<<-` strips tabs from the delimiter, a space after `<<` is still a heredoc, an input `<` and a herestring `<<<` are not, and `#` starts a comment only at a word start (engine/night-bugs-a)
- brief: a `*.env` file in the workspace is left out of the prompt like `.env`: `cloudflare.env` and `app.env` are no longer read and sent with the first message (engine/night-bugs-a)
- update: a download is read chunk by chunk and stops at its size cap. A body without a length (chunked) was read whole before the check, so a server that never ended it kept the updater reading and growing.
- update: a release install under a home that is a symlink (`/home` -> `/var/home` on an ostree system) counts as managed. The layout root was compared only as given, so `/update` refused it as a development build.
- update: a version switch writes the rollback link first and `current` last. When the rollback link could not be written, the active version had already changed and the install still reported a failure.
- update: `spidair update --to <version>` installs the version it names, a downgrade included; it no longer answers "up to date" when the running version is the newest release, and the prompt and the notes name the requested version instead of the newest one (engine/night-bugs-b).
- session: the model and the thinking level picked with `/model` and `/thinking` in the terminal UI are recorded in the session, so a resume keeps them instead of reverting to the configured ones (engine/night-bugs-b).

## 2026-12-08
- subagents: a child's MCP broker goes under `XDG_RUNTIME_DIR` only when that directory exists, else the temp dir. A runtime dir that was set but missing (WSL without a login session, `su`) made every bind fail, and subagents ran without their MCP servers.
- release: 0.2.0, the first versioned release (the updater only installs a version above the running one, and every build so far was 0.1.0): hermetic tests, the gate that names failing tests, the wait fix (an operator message ends a waiting tool call), the cache warnings and idle question, welcome alt+1..3, the opt-in Browser tab, the mutation-gap tests.
- deps: serde 1.0.229 -> 1.0.230 (1.0.229 was yanked on crates.io on 2026-12-09; the gate's audit step denies a yanked version).
- gate: a test that finds a free port by binding and releasing it is retried (it lost the race to a mutation run on the same machine); the tab-perf render timings are skipped above a 1-min load of 4 instead of 8 (merge gates on a machine that also ran mutants failed them at load 6-8: the numbers were noise).
- fuzz: five cargo-fuzz targets (session JSONL, guard command, markdown and wrap, SSE decoders, settings) in engine/fuzz, a separate workspace the gate does not build (engine/fuzz-targets).
- welcome: alt+1, alt+2 and alt+3 on the welcome screen resume the three most recent sessions of this folder (the Resume list labels each row with its key); a missing session does nothing, and alt+4 to alt+9 still switch the side tabs (engine/welcome-alt-resume)
- side tabs: the Browser tab is off by default; `panel.browserTab: true` in settings.json shows it after the built-in tabs (alt+9). The built-in numbers move up one: Files alt+3, Git alt+4, Notes alt+5, Todo alt+6, Jobs alt+7, Inbox alt+8 (engine/welcome-alt-resume)
- compact: tests only (mutation gaps 4b): a failed read leaves the working set as the call alone leaves it, a blank todo result is no list, a cut entry keeps its marker and a turn keeps its head plus eight items (engine/mutation-gaps-4b).
- models: tests only (mutation gaps 4): the process list names a live child's argument, an unreadable favourites or saved config path is an error, a trailing backslash and the cache-age hours, model limits, names and api mapping are pinned (engine/mutation-gaps-4b).

## 2026-12-08
- thinking-guard: a number in the guard's messages is written as JavaScript writes it: `1e+21` and `1.5e-7` in exponent form, `Infinity` (not `inf`) (engine/mutation-gaps-4).
- away: JS number text fixed: a count of 1e21 or more, or below 1e-6, is written in exponent form (`1e+21`, `1.5e-7`) as JavaScript writes it, not in full digits (away) (engine/mutation-gaps-4).
- session: tests only (mutation gaps 4): a write whose own entry is missing errors, the pending header is written by `flush_pending`, a failed first write drops only its own line, the compaction's kept entries and their system message, the context start, the path reader's parent-cycle stop, and the named tool results, customs and compactions are pinned by tests (engine/mutation-gaps-4).
- compact: tests only (mutation gaps 4): recall's own calls and results stay out of the recall index and the model still reads them in full, varints decode across the 7-bit boundary and refuse eleven bytes, a bash result is an error only for a non-zero exit, a cancelled run is no item, and a negative exit code in the old `exited with code` form is read (engine/mutation-gaps-4).
- guard: tests only (mutation gaps 3): `#` inside a word is not a comment, `nice`/`ionice`/`exec`/`time` wrappers, redaction labels, URL and JSON forms, 4 KiB credential files, FIFOs and dotted CF tokens are pinned by tests (engine/mutation-gaps-3).
- approve: tests only (mutation gaps 3): `git branch --delete/--move/--copy/--edit-description` and `git tag -d` without a name are not read-only (engine/mutation-gaps-3).
- config: tests only (mutation gaps 3): `!command` keys that fail or hang give no key, every builtin provider reads its env key, a credential or settings path that cannot be read is an error, `reload_auth` picks up a changed key (engine/mutation-gaps-3).
- update: tests only (mutation gaps 3): a release list of exactly its size limit is read and one byte more is refused; `spidair-release-key generate` writes the seed owner-only and never overwrites (engine/mutation-gaps-3).
- mcp: tests only (mutation gaps 3): a request line over the broker's cap is refused and one at the cap is read; a tool error reply says `is_error` (engine/mutation-gaps-3).
- proctree: tests only (mutation gaps 3): a child started through `new_session` leads its own process group, so a group kill of a cancelled run reaches it (engine/mutation-gaps-3).
- session: tests only (mutation gaps 3): `find` returns the file of the session id it is given when a directory holds several (engine/mutation-gaps-3).
## 2026-12-08
- tui: the Git tab's image graph no longer re-sends its picture when the selection moves one row: the selected row is highlighted by its cells, and only a scroll sends a new picture (engine/git-graph-image)
- tui: the Git tab's image graph is drawn again at the new size when the terminal's font size changes (engine/git-graph-image)

## 2026-12-07

- provider: a prompt-cache warning for a model switch is sent when the model switched TO has a billed input, read from the request's model. It was frozen when the provider was built, so a provider kept across a switch (`Agent::set_model`) stayed silent on a switch to a paid model (found by the cache gate test, 2026-12-09).
- cache: a model switch is reported as a prompt-cache bust, with its cause (`request settings changed (model: ...)`, or `switched from A to B` across API families), and only when the new model bills its input (engine/cache-safeguards)
- tui: a prompt-cache bust also leaves a warning line in the transcript, not only the toast (engine/cache-safeguards)
- interactive: a prompt after an idle period longer than the provider cache, on a context of 40k tokens or more, asks before it is sent: send as is, compact first, or cancel and keep the prompt; `cache-control.askAfterIdle: false` turns it off (engine/cache-safeguards)

- tests: chaos_pty::chaos_smoke_all_sizes joins the pty test group (two at a time, one retry) like the other terminal tests: it ran beside the whole suite, took 24 s under that load and failed a merge gate, while alone it passes in 9 s every time.
- tests: five tests no longer depend on the machine they run on (it was a desktop terminal, a normal user and a fast CPU): the session write-failure test no longer relies on a read-only directory (root ignores it), the key-paging test hides the side column (its async load landed between two frames), the web-bundle test declares a browser instead of needing Chrome, nextest pins SPIDAIR_GLYPHS (the welcome-logo snapshot differed between a Ghostty terminal and a service or ssh session: the cause of the first night's unexplained coverage failure), and the 50k-session first-frame budget scales with how fast the machine starts a tiny session. The full suite now passes on node00win (WSL, root).
- gate: the coverage step keeps the nextest output, runs with --no-fail-fast and names the failing tests; a failed test used to stop the run early and show up as 39 crates below their coverage threshold.
- gate: the tab-perf render timings are skipped (loudly, and logged to ~/works/logs/tab-perf-skipped.log) above a 1-min load of 8; at load 18 they failed 14 numbers that pass at load 3 and blocked a merge.
- agent: an operator's steer no longer waits for a long tool call: a foreground command moves to the background, `job wait` returns with the job still running (its result arrives as a message), and a synchronous subagent detaches into a background run; the steer is answered at the next batch boundary as before (engine/steer-ends-waits).
- inbox: question options are readable: one per line as radio marks in the text colours (the picked one bold in accent, the recommended one tagged), instead of dim text on coloured button backgrounds.
- ui: the idle screen no longer redraws about twice a second: a timer draws only when the value it shows changed (the prompt's git branch, the git tab's poll, the notes list's ages at minute precision), so an idle rail or tab stays quiet (engine/idle-redraw)
- cluster: the feed polls Prometheus every refresh interval only while its tab is shown, and every five minutes while hidden, so the badge stays current (engine/idle-redraw)
- tabs: a saved side tab that a view registers later (Cluster) starts shown; an operator's pick before that wins (engine/side-tab-restore)
- tests: mutation gaps closed in the session inbox, index and catch-up, guard kill checks, agent job exit codes and compact exit status; no behaviour change (engine/mutation-gaps-2)
- side tabs: Inbox redraws in about 80 µs a frame at 200 threads (was 11 ms: the body was re-wrapped every frame) and Todo in about 50 µs at 300 items (was 1.1 ms); a key press or a new snapshot still rebuilds them (engine/tab-perf-baseline).
- side tabs: every tab has a render bench fixture (`tools/tab-perf.py render`); `gate.sh full` fails when a tab's render or idle cost goes over its budget in tools/budgets.toml [perf] (engine/tab-perf-baseline).
- inbox: a selected thread taller than the panel no longer shakes (the scroll flipped between its top and bottom on every frame); the body follows the selection only when it changes, so the wheel scrolls a long thread freely.
- cluster: nodes and the GPU are no longer selectable or clickable (their details only repeated the row's numbers and added the IP); the selection and details stay for unhealthy pods and alerts.
- inbox: the progress log is readable: seen milestones keep the plain text colour (they were dim, and showing the list marks all seen), unread ones are bold with an accent time, the track is a muted tag, and a blank line separates items.
- cluster: a node's cpu, memory and disk are numbers in fixed columns (the bars are gone; a value with no sample shows `–`, and the letters or the worst one only when the panel is narrow); a btrfs root counts for the disk, so node00main shows its values instead of `no exporter` (engine/side-tabs-mouse)
- side panel: the Inbox and Cluster tabs take the mouse: a click on a list name in the Inbox strip shows that list; a click on an option picks it, and the [send], [write], [dismiss], [reply] and [done] buttons do what their keys do; a click on a Cluster row opens its details, and a second click on it closes them (engine/side-tabs-mouse)
- resume: a long session opens on its newest messages; the older history is turned into transcript blocks only when the view scrolls up to it, and Home, search and find go to the first entry through the whole history (engine/lazy-transcript)
- deps: serde_json 1.0.154 -> 1.0.157 (RUSTSEC-2026-0649: RawValue from Map skipped validation).
- gate: the coverage step drops profraw files with a corrupt header (a test child killed mid-exit) before the report, instead of failing a green test run.
- herdr: a pane file that a live process other than this one wrote is kept, with a warning in the chat and spidair.log; a test run inside herdr no longer replaces the operator's pane file (engine/test-env-herdr)
- resume: a resumed session's branch is read once for both its context and its transcript; the first frame of a 50k-entry session comes about 0.2 s sooner (release, 1.14 s to 0.94 s) (engine/big-session-load-3)
- resume: the todo list, the bundle restore and the verify settings read only their own lines of a big session (the session index keeps tool results and custom entries by name; index rebuilt once) (engine/big-session-load-2)
- tui: no change for the user; the app's message types and the Jobs and `/restart` host glue moved into their own modules to keep the files in budget (followups-1207).
- tools: the MAP.md generator runs rust-analyzer from the engine root, so it works outside git (followups-1207).
- tests: queue_app's steering-wrap snapshot fixes the draw clock (App::fix_draw_clock is public, hidden) instead of reading the wall clock (followups-1207).
- inbox: an answer to one of the agent's questions goes to a run in progress as a steer (the agent reads it in that run), and starts a run when idle (followups-1207).
- resume: a big session reaches its first frame sooner: the verify hook reads the branch one entry at a time and stops at the first prompt, instead of parsing the whole branch twice (about 0.4 s less on 50k entries, release) (engine/big-session-load)
- startup: `SPIDAIR_STARTUP_TRACE=<file>` writes the time of each startup step and the first frame, for finding what a resume costs (engine/big-session-load)
- tests: cli line_mode_shows_job_results_that_arrive_while_idle waits for the printed answer instead of a fixed 1.5 s sleep.
- agent: a steer an extension sends when the model's last answer ends (loop-guard's refusal) always reaches the model before the run ends: the run waits, bounded at 2 s, for the events of that turn to be handled, so no extra request is made for it (settle-effects)
- tests: guard, session, subagent-env and text tests from the overnight survivor report (no user-visible change) (engine/overnight-tests)
- tui: a long unbroken word in the prompt no longer slows every key press (the `/command` completion walked the whole word each time, so typing after a big paste lagged and the quit keys came late) (engine/chaos-quit)
- tui: the edit pane no longer crashes the app when Tab follows a Right at the end of a file without a final newline (the cursor stays on the last line), and the cursor stays on the new text after an external editor reloads the file (edit-tab-panic)
- print and rpc: a resumed session reads only the entries from its last compaction on, so `-p` on a long compacted session starts in half the time and with 40% less memory (engine/print-compacted)

## 2026-12-06
- tui: a running job or subagent run shows its process tree's use on its Jobs row, at the right of the title: `cpu 340% · 2.1G · gpu 12%` (cpu as a percentage of one core, resident memory, the busiest GPU engine when the driver reports one), refreshed every 2 s and dimmed while idle; `s` sorts the rows by start time, cpu or memory; Linux only (jobs-usage)
- tui: a Cluster side tab (the tenth, reached by its strip icon or the wheel: no alt+N key) shows the nodes' cpu, memory and disk, the unhealthy pods (a failed CronJob pod only as its newest, dimmed, within a day), the firing alerts grouped by name, the GPU and the PVCs, refreshed every 30 s; `o` opens Grafana; it appears only when `cluster.enabled` is true (cluster-tab)
- tui: SIGTERM and SIGHUP end the interactive UI the way Ctrl+C quits: the terminal is restored, the session is shut down cleanly, and the process exits 143 or 129 (was: killed mid-frame, leaving the terminal in its modes) (engine/scenario-tests)
- tests: scenario suite in the pty group (flows, /rename with hostile names, /restart, queued messages with Esc abort, 50k-entry session, 200 side-tab cycles, Files tab on a hostile tree, file and diff views under resize, key storms in the ask, plan, confirm and side-filter surfaces) (engine/scenario-tests)
- tui: a new Inbox side tab (alt+9, icon 󰇮 / ✉ / @): answers as threads with the agent's replies, questions with option buttons (← → pick, enter sends, e writes, d dismisses), a dated progress log; enter on a thread puts a reply chip in the prompt, and the send links the thread (engine/inbox-tab)
- inbox: the `answer` tool says "no open thread" and sends nothing when no thread is open (it used to report "sent"); it reads the session the run saves to (engine/inbox-tab)
- session: two panes that open a session while the other is appending no longer miss its entries and fork the resumed path (a race at open, found by the merge gate) (session-lock-flake)
- herdr: a subagent no longer reports to or releases its parent's pane, so the parent's sidebar state and phone link stay put; the pane file is removed only by the process that wrote it (subagent-herdr-env).
- inbox: a busy message (sent while the agent runs) opens an answer thread with the agent's reply; the agent can answer, ask (without blocking, with a default) or report progress through `answer`, `ask` and `progress`; the items are kept in the session file and counted as unread (inbox-core).
- tui: a double Ctrl+C quits when the second press comes within the window of the first, even if the screen was being drawn in between (a long transcript): the window does not count the time spent drawing (engine/bug-hunt-dynamic-2)
- tui: a new Jobs tab in the side panel lists what the session has running, background bash jobs and subagent runs in one list (id, command or task, state, elapsed, last output line or activity, log path); enter opens the log or output, x stops after a confirm, r sends a reply or steer to a run, / filters, f shows the finished rows; a row with no new output for ten minutes is marked stale, the strip badge counts the running rows and the dot marks a job or run that ended unseen (jobs-tab)
- cluster: the `cluster` settings block (`enabled`, off by default; `url`; `refreshSecs`) and a data layer for a Cluster side-panel tab: one Prometheus round per refresh (nodes, unhealthy pods, firing alerts, usage, PVCs, GPUs) on a worker thread, "Prometheus unreachable" when it does not answer (cluster-tab)
- herdr: the sidebar shows the real model ("spidair: provider/id") instead of "no model", and the state is sent again at each tool call during a run, so herdr gets it back after it drops the agent's status (herdr-status-steady).
- session: a line that is not JSON (garbage, a torn write, including a torn line sealed by the next append) is skipped and no longer makes a session read-only; every other line keeps its earlier meaning, and unknown kinds stay writable tree nodes (session-tail-lock)
- session: a torn last line (a crash mid-write) no longer makes the session read-only: the next append seals it with a newline, the torn bytes stay in the file and nothing is truncated; two panes appending at once take turns under a file lock, so the resumed path keeps every entry in one line (session-tail-lock)
- tests: restart_away_pty waits for the continuation request instead of checking once (the screen can be ahead of the mock).
- session: two panes resuming one session no longer drop each other's entries from the resumed path: a pane reads what the other appended before it writes, and each write reads back its own offset (bug-hunt-static-2)
- session: a damaged session index (a record length past the end of its file) makes the resume report an error instead of aborting the process (bug-hunt-static-2)
- docs: `docs/engine/MAP.md` is a generated per-crate map (doc summary, source lines, pub items, workspace deps, most referenced items) written by `tools/gen_map.py` from cargo metadata and a rust-analyzer SCIP index (engine/agent-map)
- tui: a line wrapped next to an escape or a control character no longer comes out one or two cells wider than the room, and a ZWJ emoji counts 2 cells there as everywhere else (bh-static)
- prompt: a wrapped line never runs past its width when a wide character follows a space at a narrow width (a word that breaks after a space now re-checks the character that caused the break) (engine/bug-hunt-dynamic-2)
- tui: a queued message whose first character is wider than the room (a CJK or emoji character in a narrow column) no longer hangs the draw: each such character gets its own row (engine/bug-hunt-dynamic-2)
- tui: keys and resizes that have already arrived are applied before the next frame, so a burst costs one draw at the last size, and input is not left unread behind a slow draw (engine/bug-hunt-dynamic-2)
- tui: `SPIDAIR_INPUT_TRACE=<file>` appends the UI loop's timings (each wait and what it returned, each terminal event applied, each draw) for finding a slow frame or a late key; off unless set (engine/bug-hunt-dynamic-2)
- settings: the settings panel no longer panics when a short terminal leaves its body fewer rows than it draws, or when a filter matches no setting and Enter, Space, the arrows or `s` is pressed (the cursor is on an empty list); found by the chaos run (engine/bug-hunt-dynamic)
- tui: input that arrives in one write with nothing after it is read in full: a burst of about 1 KB or more, or a large paste, with its Enter no longer waits for the next key press; a resize that arrives with input no longer leaves the input unread. Fixed in a vendored crossterm 0.29.0 (`engine/vendor/VENDORED.md`); regression tests `tty_input_pty` (engine/bug-hunt-dynamic)
- guard: a `find -exec` is checked in every `-exec` it has, so a recursive `rm` or `git reset --hard` in a second `-exec` is blocked too; `mkswap` on a device is blocked like the other mkfs tools (engine/mutation-pass-1)
- tests: every test fails at 60 s instead of hanging the run; panel_perf, boot_player and boot_scene keep 3 minutes like the pty and cli tests (nextest slow-timeout).
- build: the mutation run on a TUI file is faster (the lib-only test run and a mutants profile without debug info; the night script runs cargo-mutants in place, since copies cannot build) (engine/build-speed-1206)
- welcome, tui: text cut to a width (Resume titles, the wide header, the Files, Git and Notes rows, titles and badges, queued prompts) never draws wider than its room, and a title with an emoji and a variation selector no longer panics at startup; the cutting code measures what it cuts. Property tests over hostile text and a PTY startup smoke at four sizes guard it; the `string_slice` lint is on for spidair-tui and spidair-boot (unicode-panic-tests)
- tui: the slash-command completion no longer panics when a multi-byte character such as `»` sits right before a word (it stepped back one byte into the character); regression test.
- sessions: a session that has no transcript yet gets no checkpoints directory at startup (the directory is made by its first turn), so a fresh start or a restart never leaves a stray session folder with only `checkpoints/` (engine/restart-session-file)
- sessions: /resume, the Resume row, /new, /fork, /clone and /tree in the running engine move recall, the checkpoints, the todo list and the herdr pane file to the session now in place (engine/restart-session-file)
- welcome: a Resume title with a variation selector (an emoji followed by U+FE0F) no longer panics the UI thread at startup (`spidair: io: the UI thread stopped`): the cut is measured as a whole string, as the padding after it is, so it is never wider than its room (engine/capacity-overflow)
- release: the release binary keeps its function names (`strip = "debuginfo"`, not stripped to symbols), so a panic backtrace names its functions; ~77 MB instead of the ~66 MB stripped build (engine/capacity-overflow)
- herdr: a spidair started in print (`-p`) or line mode now reports its session id and file to herdr and writes the pane file at start; before, only the interactive TUI did (report-session-fix)

- tests: the cache-gate hang was a race in the test, not a hang in the engine: the job-result wait read the request count after the job's delivery run had already sent its request, so it waited for one more request that never came (60 s, merge gate). The wait now fails only after 60 s with no new request, and reports the count and the last request (`CACHE_GATE_VERBOSE` prints the timeline) (engine/cache-gate-hang)
- tui: Esc goes back toward the prompt from the side panel, its fields, the edit pane and dialogs, and that press never stops the run; at the prompt, an empty editor needs two Esc within a second to stop a run, and the frame says `esc again to stop the run` after the first. Ctrl+C keeps its double press and does not stop a run. A `/` in the side column goes to the prompt when the tab has no filter or the word after it names a command, else it opens the tab's filter. The prompt frame names the owner of the keys on its left, in the accent colour (esc-focus)
- bash: a command that fails shows its output as the result, then one line `exit N (last command)`, with no blank lines; it is still an error, as in Node (bash-status)
- transcript: thinking is collapsed to its one-line label by default (dim, the first sentence cut at a word with `…`); ctrl+t expands it, in italics, never as answer prose (thinking-prose)
- tui: the side panel's Browser tab shows its unseen dot only when a page arrives (a bare connect no longer marks it); a drive or a takeover still opens the tab (engine/followups-1206)
- side panel: the Git tab shows its own glyph (the Material-range `nf-md-git`, blank before in some fonts); the strip's trailing chevron is dim, and alt+8 collapses the panel like it (polish-1206)
- files tab: the footer range and the header count agree (both leave `..` out); the cursor starts on the first entry; h, backspace and enter on `..` go up; the path bar is a framed field with a caret (polish-1206)
- prompt: `?` on an empty prompt shows a one-line legend of the frame's glyphs (⛁ context, ↑ input, ↓ output, ⟲ cache hit, ↯ speed, ◷ last run, ✦ thinking); it is not typed (polish-1206)
- tui: a proposed plan opens in the main area as a Plan tab, in full and scrollable (wheel, j/k, PgUp/PgDn, g/G), with the decision in the prompt area: Accept, Deny or Comment (a, d, c). A comment goes back to the model as its feedback; the tab stays after the decision (accepted HH:MM, denied, revision requested) and a revised plan replaces it as revision 2 (engine/plan-view)
- edit pane: `b` in the diff and marked views cycles the base (HEAD, the default branch, the merge-base with it); a clean branch opens on the merge-base, and the title names the base (engine/git-repo-follow)
- git tab: follows the repository of the file open in the main view, else the Files tab's folder, else the session's; the header names the repository and shows its full path under the branch; a picked repository is remembered for the session (engine/git-repo-follow)
- git tab: outside any repository it shows one wrapped line with the full path, the `I` init (behind a confirm) and the repositories one or two levels below the folder (`enter` picks, `R` reopens the list) instead of the repository's sections and hints (engine/git-repo-follow)
- tests: the spidair-tui lib tests no longer depend on timing: the external editor's script retries past `ETXTBSY`, the slot burst waits for its first job, the title row waits for the file's load, the inbox wake repeats an interrupted wait, and the streamed-frame tests paint both draws at one instant (followups-1206b)
- rpc: `agent_settled` is decided once by the agent, right after each `agent_end`, so every run's settle is written exactly once and in order, also when an away follow-up starts the next run (engine/followups-1206b)
- guard: `pkill -f`, `pkill` by name, `killall -r` and `pgrep -f ... | xargs kill` are blocked (`kill.self-match`) when the pattern would hit the shell running the command, the harness, or one of this session's background jobs; the message names the PID and the fix (`pgrep -af`, `kill <PID>`, or a bracketed pattern such as `[r]sync`) (engine/kill-self-match)
- bash: the tool description tells the model that `pkill -f` and `pgrep -f` match whole command lines and not to kill and start the same process in one batch (engine/kill-self-match)
- queue: the queued `Steering:` / `Follow-up:` lines and the Alt+Up hint stay in the transcript's column beside the side panel; a long one wraps (at most 3 lines, then an ellipsis) and the hint truncates (queue-width)
- tests: the inbox wake test no longer fails when another test in the same process sends SIGWINCH, and its wake deadline is 5 s under load (engine/flaky-gates)
- tests: the afk tool e2e test accepts away's one-time todo-list request, which may or may not arrive before stdin closes; the cache-gate wait is 60 s under load (engine/flaky-gates)
- side panel: diagrams are cached per UI thread, not process-wide, so a diagram's first render opens its tab only once per session (engine/flaky-gates)
- tests: the browser frame-budget test measures the draw's thread CPU time and the perf tests take one shared timing lock, so parallel tests do not fail the budget (engine/flaky-gates)
- spidair: a crash on the UI thread restores the terminal and writes its location and a backtrace to spidair.log; the startup splash's welcome and usage rows no longer wrap a narrow width (engine/startup-panic-away)
- away: an inline `/afk` runs only from a typed single-line prompt, never from pasted or multi-line text; each activation is recorded in the session and in spidair.log with its source (engine/startup-panic-away)
- side panel: images in the Diagrams tab draw when the terminal has kitty graphics, herdr panes included (herdr's `TERM_PROGRAM=herdr` counts as kitty when the terminal query gets no reply); a tab whose terminal cannot draw images says so on its first row, and `o` or Enter opens the image in the system viewer (herdr-images)
- engine: ten unused functions and constants removed, and three test-only helpers moved behind `cfg(test)`; no change in behaviour (cleanup-text-split)
- tui: no visible change; the text helpers (display width, ANSI spans, truncation, word wrap) moved to their own crate spidair-text, so an edit to them rebuilds that crate alone (cleanup-text-split)

## 2026-12-05
- tui: the background-jobs count is a segment of the prompt frame's bottom row (`⚙ 5 jobs`, hidden at 0), dropped before the usage window when narrow; the line under the frame is gone (engine/jobs-in-frame)

- side panel: the divider is a double line (`║`) in its left column with a blank right column (`|` and a blank in ascii); the drag lights it in the accent blue (engine/rename-divider)
- tui: `/rename <title>` replaces `/name` (the old name is gone, not an alias: the command table has no aliases). Sets the session display name as `/name` did. (engine/rename-divider)
- herdr: a spidair pane reports its session id, session file and resume command to herdr at start and on every session switch (`/new`, `/fork`, `/clone`, `/resume`, `/tree`), and keeps the pane file the sesync bridge reads current; the record of a session with no file is removed, and a quit releases the pane (herdr-session-report)
- restart: `/restart` and `restart_engine` resume the session the engine is in now, with its current model and thinking level, not the launch's (after a `/resume`, `/new` or `/fork`, or a `/model` change); the restart writes the live session's first lines and refuses a session file that was removed while the engine runs; it never starts a fresh session (restart-live-session)

- side panel: the divider is one solid bar (a left and a right half block; `|` in ascii) instead of two separate lines; the drag still lights it in the accent blue (restart-live-session)
- transcript: the collapsed thinking line (ctrl+t hides thinking) shows a three-dot wave while the model thinks: one bright dot travels across the dots every 300 ms, then pauses; ASCII uses `.` on a space, low motion keeps three still dots. The finished line starts with a small `·` marker in place of the old wheel glyph (thinking-dots)
- TUI prompt: `/loop` and `/afk` run from the middle of a prompt too (`use /loop until you are done` loops with `use until you are done`); `\/loop` keeps the token as text; `/plan` mid-prompt turns plan mode on and sends the rest in it. Alt+Enter follow-ups take the same route as Enter. The command that will run is drawn in the accent colour, and the completion list opens after a space mid-line (inline commands only). (engine/inline-commands)
- prompt: a big paste is no longer in the prompt while its Attach / Send inline question is open; Esc cancels the paste (nothing inserted, no file written), Attach inserts the reference line at the cursor, Send inline inserts the text (engine/tabs-paste-esc)
- main view tab strip: the current tab is filled with the main view's background and joins it, its icon in blue with a `×`; the other tabs are dim on a darker band, one column apart; a run's tab shows a dot for running (yellow), done (green) or failed (red) (engine/tabs-paste-esc)
- run tabs and the Agents rows: a run's token figure counts what it costs (output, fresh input, cache writes); its cache
  reads are shown apart on the run tab's status row (followups-1205)
- prompt frame: while a run's tab is in front the frame shows that run's model, thinking level, cost and context (the
  context percentage only when the run uses the main model); a prompt typed on a run's tab is not sent and stays in the
  editor with a notice to send it from the Agent's tab (followups-1205)
- away: the stall notice counts a running background job as progress while its output grows, and lists the running jobs
  before any restart; a model provider that keeps failing is named in the notice (its error and since when) instead of
  "no progress"; a watch path or repo added to the config during a session counts from the next watchdog look
  (followups-1205)
- subagents: a subagent child runs in its own session with no controlling terminal, as the bash tool's commands do; a
  stop still ends the child and everything it started (followups-1205)
- prompt: a clipboard image shows as an `[image #N]` marker in the prompt, not its file's path; the send attaches the image,
  and deleting the marker drops it (followups-1205)
- browser: a Browser tab with no page requested shows the idle hint (`Type a URL above (F6)…`), not the loading skeleton;
  the skeleton shows only while a navigation is in flight (followups-1205)
- main tab strip: the Agent's tab shows a spider (run tabs keep the robot), in the Nerd, unicode and ascii sets
  (followups-1205)
- run tabs: a run's tab opens with a status row: its state, elapsed time and model, then the question of a waiting run or
  the failure line of a failed one (followups-1205)
- run tabs: a run's tab is named by its task (`run <task>`), not by its agent, so two runs of one agent are told apart;
  when the task is the same too, the end of the run id is added (followups-1205)

- tui: one mouse wheel event moves one row in the lists (Files, Git, notes, todo, resume, agents, the run tree) and one
  line in the text views (the transcript, the edit and file view, diagrams, the run log, the browser page), not three.
  A smooth wheel that sends several events per notch no longer skips entries. `panel.wheelLines` (1 to 10, default 1)
  and `panel.wheelRows` (1 to 10, default 1) in `settings.json` set the steps (wheel-step)
- tui: the side panel's divider is two columns wide (both grab the drag, the column left of it too), and it is drawn lit in the accent blue as a heavy line while you drag it (engine/card-divider)
- tui: a running bash or write card is a closed box from the start: its live time ("running 12s · ctrl+o to expand") is on the bottom border, and the box keeps its bottom when the result comes in (engine/card-divider)
- git tab: `tab` moves the focus between the side tab and the open file view; `x` discards a file, a group or the untracked files after a confirm box (`y` or `enter` runs, `n` or `esc` drops); `f` fetches; `S` switches branch (`g` is reserved for the graph); `home`/`end` jump; the commit box has `alt+a` amend, `alt+s` sign-off, a 72-column subject counter and `ctrl+enter` to commit and push (engine/git-tab)
- git tab: a branch row opens its compare view (commits ahead and behind, the combined diff stat; enter opens a commit's diff or a file marked against the branch, `m` merges and `r` rebases behind a confirm); `S` or a double click checks it out (a dirty tree asks: stash and switch, or carry); `m` or a right click opens the branch menu, `B` the branch picker; the STASHES group lists the stashes with apply, pop and drop (git-tab)
- git tab: a commit graph at the foot of the tab (lanes, colours, branch, remote and tag badges, author and age): `g` focuses it, `enter` opens a commit's diff, `m` offers checkout detached, branch here, cherry-pick, revert and copy hash; `F` filters all, current or mine, `/` searches the loaded commits, `+` and `-` (or a drag of the rule) size it; a page is 200 commits, more on scroll (git-tab)
- git tab: a click on a branch row dims the graph's commits that are not on that branch (a second click on it clears the dim); `F` still cycles all, current and mine (git-tab)
- git tab: a file with only staged changes shows its marks against HEAD in the whole-file view (read-only: unstage it in the tab); the tab, the graph and the compare view draw in the ASCII icon set too (git-tab)
- git tab: `enter`, `o` and a double click on a file open the whole file in the main view with its unstaged changes marked (green added, orange replaced, red removed lines), scrolled to the first change; `]`/`[` (`]c`/`[c`) jump between changes, `d` shows only the changed lines, `s` stages the change under the cursor and `x` discards it (a second `x` confirms); an untracked file is all new (engine/git-tab)
- away: the "while you were away" report puts the reminder count on its own line, not on the line of the last event it
  follows: a prompt's line breaks are kept in the transcript, so a list item no longer swallows the line after it
  (dogfood-night)
- recall: `expand` and `range` take the forms the model sends: a list of numbers or numeric strings, a string such as
  `"[18542, 2312]"`, `"18542,2312"` or `"#18542"`; one entry in `range` reads that entry alone. Garbage is still refused
  with the same message (dogfood-night)
- tests: the copy-over-the-prompt pty test waits for the OSC 52 copy instead of reading it once, and the git-tab
  snapshot waits for the pane's reload stamp as well as its diff, so both hold under a loaded gate (dogfood-night)
- tui: a message sent while the agent runs shows above the prompt as `Steering:` or `Follow-up:` (Node's lines), with the
  hint that Alt+Up takes the queued messages back into the editor to edit them; Alt+Up restores them (engine/tui-dogfood-fixes)
- tui: Esc during a long tool call aborts that run and then sends the queued message as the next turn; the queued message
  no longer shows as the aborted turn's (engine/tui-dogfood-fixes)
- tui: the Browser tab's icon no longer draws a white underline while the browser waits for its first frame; the body
  keeps its skeleton (engine/tui-dogfood-fixes)
- tui: Ctrl+V with an image on the clipboard (`wl-paste` under Wayland, `xclip` under X11) puts the image's file into the
  prompt, and the message sends the image with its text when the model takes images; an image file's path in the prompt
  is sent as an image the same way (engine/tui-dogfood-fixes)
- agents: the Agents tab is the run tree at full height, the runs that have not finished on top and the finished ones
  below a `── finished ──` line, most recent first; a run that finishes moves below the line. The activity log under the
  tree is gone (with its PgUp/PgDn keys). Enter, or a click on a run's row, opens that run's transcript in the main area
  as a tab: the same transcript the main session draws (markdown, tool blocks, diffs, thinking, images), read from the
  child's session file and kept up to date while the run goes on. Space folds a run (agents-main-view)
- subagent: a run whose working directory does not exist fails at once with `working directory does not exist: <cwd>`,
  where it used to say `cannot start <binary>: No such file or directory` and blame the binary (agents-main-view)
- bash: a command still running after 30 s moves to the background like Node's: the call returns `Moved to background as job …` with its output log and deadline, and the result arrives as a message when it ends; a command with a `timeout` shorter than that moves at once, and still gets killed at its timeout (engine/bash-autobg-away)
- bash: a message you send while a command runs moves that command to the background at once, so the agent answers you meanwhile (engine/bash-autobg-away)
- bash: each command runs in its own session with no controlling terminal, as Node does: a command that reads the terminal (a sudo or ssh passphrase prompt) fails at once instead of taking your keystrokes; the whole command still ends together on timeout or abort (engine/bash-autobg-away)
- away mode: any message you type ends away mode, a steer or a follow-up included, with the "Away mode off" report sent once and ahead of your message (engine/bash-autobg-away)
- subagent: every spawn (a single task, each `tasks` entry, each `chain` step) names its `model` and `thinking`; the call
  is refused without either. `model` offers only the models marked `[sub]` in `/model` (the list follows Ctrl+D), and
  a model the mark does not cover is refused with the marked ones. `thinking` is one of off, minimal, low, medium,
  high, xhigh, max; a level the model does not support is refused with the levels it has, never clamped. An agent's
  `model:` and `thinking:` no longer decide for a call (engine/subagent-model-thinking)
- subagent: the child runs with the call's thinking level (`--thinking`), and its run record keeps the model and the
  level, shown on the run tab's header line (engine/subagent-model-thinking)
- transcript: a run tab labels the supervisor exchange: the task and each steer or reply as `from supervisor`, each
  question as `<agent> asks:`, and the report of an ended run as `<agent> done:`. The main transcript adds a line per
  exchange under a subagent call: `asked <agent>:`, `steer to` / `reply to <run id>:`, `<agent> asks:`, `<agent> done:`
  (engine/subagent-model-thinking)

## 2026-12-04

- engine: a plain `/restart` (or `restart_engine` with no path) on a release install runs the version the `current`
  link points at, so `/update` followed by `/restart` carries the session into the version just installed; a checkout's
  build still restarts into itself (engine/update)
- tui: Alt+Left/Right are the prompt's word movement again (the side panel no longer steps its tabs on them; views past
  the ninth are a click on the header icon or the wheel over the header); the todo list is shown once, in the Todo tab,
  every item word-wrapped to the tab's width with a hanging indent (no copy above the prompt, no 6-item window, no
  "… more" line) (engine/todo-tab-keys)
- subagent: the pi-subagents built-in agents are in the engine — `worker` (and `developer`, `coder`,
  `implementer`, `develop`), `scout`, `reviewer`, `researcher`, `oracle` (`advisor`), `delegate` and
  `evidence-auditor`, with Node's prompts, descriptions, thinking levels and settings, compiled into the binary
  and overridable by agent files in the user, agent-dir, scan and project folders; a `subagent` call by one of
  those names no longer says the agent does not exist, and the tool description names them all. The six
  external-CLI agents (claude-code, codex-exec, cursor-agent and their -writer modes) are not offered: the
  engine has no adapter for those CLIs (engine/builtin-agents)
- update: the engine updates itself from signed release binaries instead of a git checkout: `spidair update` and
  `/update` fetch the newest stable release from Forgejo, verify an ML-DSA-65 signature over `SHA384SUMS` with a key
  compiled into the binary and then the SHA-384 of the archive, install it under `~/.local/lib/spidair/versions/<v>`,
  swap the `current` symlink atomically and keep the previous version for `--rollback`; a development build is told to
  run `engine/tools/install.sh` (engine/update)
- update: `release.yml` publishes a `v<version>` tag on main as a signed release (Linux built with cargo-zigbuild
  against glibc 2.35, Windows gnu, `SHA384SUMS` and `SHA384SUMS.mldsa`), and `spidair --version` prints the version and
  the commit it was built from (engine/update)
- search: the default search endpoint is a cluster search-gateway (SearXNG's JSON contract from 4get's ranking, SearXNG
  as its fallback; its URL is set by the operator, see the 2026-12-10 entry) instead of SearXNG itself: a blind grading of 54 real agent
  queries gave 4get 2.22 top-5 relevance and a direct hit in the top 3 for 80% vs SearXNG's 1.16 and 59%
  (harness/search-gateway-default)
- search: `searxngHeaders` from `web-search.json` is sent with every SearXNG request, so a work PC can search a keyed
  `https://search.example.test` with its bearer token (the token is never printed); when the local browser search server
  named in `searxngBaseUrl` refuses the connection, `searxngFallbackUrl` (the real SearXNG, headers included) answers
  instead, so a stale local port no longer leaves a session with no search (harness/search-robust)
- engine: the self-restart works while the operator is away (`/afk`): away mode is carried into the new engine (the
  same `since`, the same events, the same stall and watchdog counters, so the "while you were away" report counts both
  engines and lists the restart itself), so the question tool stays refused and the settle nudges keep coming after the
  run has restarted; the approval mode and the "always this session" grants travel with it, a restart start never asks
  about an external provider (as the preflight does not), the preflight child has no terminal to read from, and a
  hand-over that fails is an event in that report that also wakes the agent, which goes on instead of stopping; the
  run a restart was asked for ends right after that turn's tool results, so the hand-over cuts off no model request in
  flight and starts no new work (engine/restart-away)
- engine: `/restart [path]` and the `restart_engine` tool restart the engine into a rebuilt binary and keep working in
  the same session and terminal: the candidate passes a preflight (it starts, loads the session and prints its
  version) before anything is handed over, a running background job or async subagent refuses the restart (the tool's
  `force` overrides), the terminal is restored and the new binary resumes the same session with this run's
  arguments, and an agent-requested restart continues the run by itself with the line and the reason (engine/restart)
- tools: the extensions' own tools now reach the model, so `afk` (away mode) and `feedback` are callable in the Rust
  engine with the name, description and schema the model already knows from the Node harness; both are declared on every
  request like Node declares them (so a direct `afk` call is not "tool not found"), their one-line snippets are in the
  system prompt, `nativeExtensions.disabled` takes the tool with its extension, and `--tools` filters them like any
  other tool (engine/switch-tools)
- tools: away mode works while the engine runs: `afk` (or `/afk [note]`, `/afk off`) turns it on, `ask_user_question` is
  refused with the reason to decide alone, the run is nudged to keep going through the session's todo list when it
  settles, a five-minute watchdog reminds a stalled run, and typing anything when the user is back turns it off with the
  summary of what happened (engine/switch-tools)
- tools: `swarm_status` shows the subagent runs of the session — state, activity, own and subtree age, tokens — for the
  active runs by default, or the problems, or all of them, and one run's subtree by id or unique prefix (engine/switch-tools)
- prompt: the system prompt tells the model that the subagent topology can be switched with `set_swarm_mode`, that the
  current session is Simple or Leads, and to confirm a leads switch with the user first (Node's `SWARM_MODE_HINT`)
  (engine/switch-tools)
- test: the flows the operator's session relies on are checked end to end — an async child that finishes after the parent's turn ended and wakes it, a child that asks its supervisor and continues with the answer, steering and interrupting/stopping a running child, and `enable_tools`/`use_tool` with a background job that ends later (engine/switch-e2e)
- session: opening a big session shows its conversation as it is read instead of after the whole file has been parsed
  and replayed: the branch is read one entry at a time, the todo list and the loaded tool bundles come back from the
  entries as they are read, and history is drawn without the streamed deltas a live answer needs (a 64 MB session
  replayed as 975,910 events; it is about 27,000 now) (engine/resume-load)
- session: a resumed session no longer re-reads the working directory for the Files tab and runs `git status` for every
  `bash` call it replays, nor renders and decodes the diagrams and images of every old assistant message, which is
  where 53 s and 1.2 GB went before the first frame; the operator's 64 MB session now opens in ~1.5 s with a ~350 MB
  peak (engine/resume-load)
- search: every `web_search` provider has its own toggle in `/settings` (group "Web search"), and both engines route
  through one list, `searchRouting.providers` in `web-search.json`, so a provider that is turned off is never called
  (engine/search-providers)
- search: Parallel's free, keyless search is a provider, off by default; its settings row and the first search it
  answers carry the warning that Parallel may train its models on queries, so it is not for sensitive data, and the
  `web_search` description names the providers that are on (engine/search-providers)
- search: `web_search` reaches Parallel through its MCP server (`https://mcp.parallel.ai/mcp`) with no key, and fails
  over to the providers after it (engine/search-providers)
- subagents: the merged-worktree sweep runs at most once a minute and skips a folder that is not a repo without a git
  process, so a busy run no longer spawns git 3 times a second on job changes; a change inside the minute sweeps at the
  next allowed slot, and a `~/src/...` cwd is read as the home folder (node/worktree-sweep)

- tools: re-blessing the patched packages records "patched by tools/patch-pi" once, instead of wrapping the reviewer
  line again on every bless (node/worktree-sweep)

- mcp: a finished `spidair mcp auth` sign-in answers the browser with the same page as the Node engine instead of a
  line of plain text: "spidair — Authorization Successful" with the spider logo, and a refusal or a stray request gets
  a matching failure or 404 page (the authorization server's error is shown, escaped) (engine/oauth-page)
- subagents: the side rail and the swarm watcher no longer re-read the status of finished subagent runs: a run that
  is complete or failed and is not listed in pi-subagents' active-run index is taken from the cache, and a resumed run
  is read again on the next tick, so an idle session stops stats-ing every run it ever made (460 folders, ~1.5k syscalls
  a second) (node/idle-cpu)
- tui: the status line's animation ticker sleeps to the mascot's next frame instead of 8 times a second, so a pose the
  idle clip holds for 3.2 s costs a couple of wakes a second rather than 8, with the same frames on screen
  (node/idle-cpu)

- subagents: a supervisor reply is deleted once the child reads it, and a reply older than 10 minutes counts as
  consumed, so a session stops re-reading the channel folder of every subagent it ever ran (281 folders, ~13.5% idle
  CPU on a 3-day session) (node/subagent-channel-leak)
- subagents: a killed or crashed run's worktree lock is recognised as stale and pruned on Windows too, instead of
  every lock counting as a live run and the worktree being kept for good (engine/windows-1204)
- tests: the engine suite passes on real Windows as it does on Linux — the welcome snapshot, the icon mode, the skill
  paths, the git and search fixtures and the hook command now state the terminal, the path or the shell they expect
  instead of reading the test runner's (engine/windows-1204)

- skills: a session finds the same skills as the Node harness again, the checkout's or install's `skills/` (and
  `skills-cluster/` in cluster mode) instead of folders next to the agent config, and with skill injection off the
  system prompt lists them (`<available_skills>`) as Pi does, so a session in a cluster folder no longer runs with no
  skill list at all (engine/skills-root-null-args)
- tools: a `null` for an optional argument is read as absent, so a model that fills every property of a strict schema
  runs its call instead of being told the arguments are invalid (a `subagent` call with `action: null` was refused)
  (engine/skills-root-null-args)
- tui: a new session's welcome screen opens with the side panel collapsed to its icon rail, whatever layout was saved;
  the saved layout is kept and the column comes back with the first message, and `alt+\` opens it on the welcome screen
  as ever (engine/tui-welcome-collapsed)
- guard: the environment-dump rule no longer reads a word printed by interpreter code as a command, so printing a
  JSON/TOML/YAML file or a dict (`python3 -c "print(json.load(open('settings.json')))"`, `cat config.json | jq .`,
  `print({'env': 1})`) runs; the dumps that matter are blocked as before, `declare -x` and a one-liner printing
  `os.environ` or `process.env` whole included (engine/guard-dump-env-fp)
- cache: a prompt loaded during a session no longer reprocesses the whole conversation on a model with native
  mid-conversation tool changes (Claude 5.x): the tool list a session starts with stays as it is and a later tool
  (`enable_tools`, `tool_search`, an MCP server that connects late) arrives as a tool addition in the conversation,
  behind Anthropic's `inline-tools` beta (engine/native-tool-changes)
- cache: background jobs no longer touch the system prompt, so a job starting or ending leaves the cached prefix
  alone; the receipt of a job and its result message carry what the prompt note used to say
  (engine/native-tool-changes)
- cache: `enable_tools` keeps the bundle menu of its first request, so an MCP server that registers its tools late no
  longer changes that tool's schema mid-session (engine/native-tool-changes)
- recall: `#N` is now the entry's place among the session's message entries, the numbering Node's pi-vcc writes into
  its compaction summaries, so `recall` opens the entry a summary cites whether this engine or Node wrote it, and the
  summaries written here cite the same numbers (engine/recall-numbering)
- recall: a session compacted by Node's pi-vcc works on resume: a `vcc_recall` call (pi-tuck's rename:
  `tuck_recall`) runs `recall`, and a resumed context that holds a compaction declares it as the compaction did
  (engine/recall-numbering)

- tools: a tool that cannot run on this machine is no longer offered: `codex_answer` without an OpenAI Codex login is
  absent from the `web` bundle (not declared, not listed, not announced) until a `.spidair` restart after the login is
  stored, and `gemini_answer` is left out when no Chrome/Chromium is installed; the error the tool would have given now
  says what to use instead and no longer points at another product's login (engine/opus-fixes-e)
- gemini_answer: the pages an answer cites come back again (from the citation chips' own metadata, since the real page
  keeps its sources list empty) and the chip titles no longer leak into the answer text as stray lines
  (engine/opus-fixes-e)
- get_search_content: one excerpt per match, about 150 characters on each side, instead of one long excerpt with
  several hits run together (engine/opus-fixes-e)
- agent: a background job's pushed result starts the result on a new line and no longer carries the raw tool-call id;
  the subscription prompt starts a new paragraph after the "You are Claude Code" identity sentence, so the model no
  longer reads "Claude.You" (engine/opus-fixes-e)
- lazy tools: `set_swarm_mode`, `browser_view` and `job` have a one-line summary in `enable_tools`, a load names its new
  tools apart from those already loaded, `tool_search` says when a matched tool was already loaded, and the result says
  which bundles the session has loaded (the description cannot: it is part of the cached prefix) (engine/opus-fixes-e)
- tui: a find bar (ctrl+f, and ctrl+shift+f) over the agent transcript or the file open in the edit pane: every match
  highlighted with the current one stronger, a `1/25` counter, `^`/`v`/`Done`, Up/Down/Enter stepping that wraps, Esc
  to close. Smart case, plain text; a match inside collapsed tool output opens that block while it is current. The
  prompt's emacs ctrl+f (cursor right) is gone: Right still does it (engine/tui-find)

## 2026-12-03

- memory: a long resumed session holds about half the memory (595 -> ~250 MB for a 71 MB session) on Linux; the binary
  restarts itself once with glibc tuned (`MALLOC_ARENA_MAX=2`, `MALLOC_MMAP_THRESHOLD_=65536`); values you set are kept,
  `SPIDAIR_MALLOC_TUNED=1` opts out (engine/malloc-tune)
- guard: `*.env` files (`cloudflare.env`) count as secret files, a `NAME=value` assignment on the same line is
  resolved before the path check (`F=~/x/cloudflare.env; cat $F`), and Cloudflare API tokens (`cfat_`/`cfut_`, or a
  40-character value under a `CF_*`/`CLOUDFLARE_*` name) are redacted (engine/guard-secret-fixes)
- guard: a word is a secret path only where a command reads one: a heredoc body, text printed by `echo`/`printf` and
  a `git commit -m` message no longer block a call that mentions "credentials" (engine/guard-secret-fixes)
- guard: redaction leaves a shell reference or a placeholder as it was written (`Bearer $TOKEN`, `Bearer $(cmd)`,
  `<token>`, `xxx`), so a command it touches still runs; a marker it already finds is also kept, which keeps the
  precise label of a known value (engine/guard-secret-fixes)

- search: a new `codex_answer` tool, a grounded web answer with its sources from OpenAI Codex through the ChatGPT
  subscription login Pi stores, searched by OpenAI's own web search (no local browser); it refuses an answer that ran
  no search, and says how to log in when the `openai-codex` login is missing (engine/codex-answer)
- process: this changelog, and the `changelog` gate step that makes a line here mandatory for every merge touching
  `engine/` (docs/engine-changelog)
- welcome screen: stays while a prompt is typed; it goes when the transcript gets its first entry (a prompt sent, a
  session resumed), and it is not drawn behind an open panel. Before, the first key hid it
  (engine/welcome-and-omp-blobs)
- prompt cache: the main session keeps the 1 h cache by default, chosen in `/settings` ("Prompt cache", `long` or
  `short`, Node's `cache-control.retention`); subagents always use 5 min, since their turns come seconds apart; never
  switched mid-session (engine/windows-fixes-1203)
- start: the "tool reuse_scout is not in the Rust engine; dropped" lines go to `spidair.log` only; a broken agent file
  still shows (engine/windows-fixes-1203)
- welcome screen: a restored side panel too wide for it shows as the rail until you act or the first message, so the
  welcome is whole; Alt+\ opens it at once (engine/windows-fixes-1203)
- edit pane: long lines wrap at word boundaries to the pane's width (VIEW and EDIT, numbers on a line's first row);
  the diff wraps too. Before, they were cut at the edge and a wider side panel hid more (engine/windows-fixes-1203)
- /resume sesync tab: lists only sessions spidair can open (sesync's state also holds deleted files, OpenCode database
  sessions and `.db` files: 314 of 422 rows on the work PC); Ctrl+D asks, then deletes the other tool's session file
  and its runs folder (engine/windows-fixes-1203)
- /scoped-models: removed; the `/model` panel's favourites already choose the Ctrl+P cycle (engine/windows-fixes-1203)
- /settings: typing a filter highlights the first group with a match; before, the highlight stayed on a group with
  none and the page said "No setting matches the filter." (engine/windows-fixes-1203)
- MCP: the sign-in tool is `mcp__spidair__login` (was `mcp_login`). On the Anthropic subscription the old name made
  every request of a session fail with "Third-party apps now draw from your extra usage" once a prompt mentioning
  MCP loaded the tool (fix/mcp-login-name)
- /resume sesync tab: importing an omp session with `developer` messages (its in-conversation reminders) no longer
  fails with "a message spidair cannot hold"; they come over as custom messages the model reads in place
  (fix/import-omp-developer)
- /import: no longer runs sesync's `--pick` picker or installs sesync (a spidair-only sesync option, and a GitHub
  release that is not sesync's home). `/import` opens the `/resume` panel on its sesync tab, which reads what sesync
  already publishes, and the "Import from sesync" setting is gone (engine/drop-sesync-pick)
- MCP: ask the model to connect an MCP server that needs a login (e.g. Atlassian): it calls `mcp_login`, you confirm,
  your browser opens the sign-in page, and the server's tools load in the same session; `spidair mcp auth` opens the
  browser too (engine/mcp-login)
- /resume: the sesync tab shows on Windows. The engine looked for sesync's state in `%LOCALAPPDATA%`/`%APPDATA%`;
  sesync keeps `~/.local/share/sesync` and `~/.config/sesync` on every OS (fix/sesync-windows-paths)
- Files tab: content search lists hits in name order on every filesystem; the in-process walk followed the raw
  directory order, and its test failed on every Linux run, blocking merges since 2026-12-02 (fix/files-search-order)
- TUI idle: the tab-dot pulse is drawn twice per pulse instead of 20 times a second, and the footer git read backs
  off when idle; idle CPU 2.1 % -> 0.3-0.4 % (a640e9a7)
- agent feedback batches A-C: job results reach the model once, fast jobs answer inline, `enable_tools` on a loaded
  bundle says nothing changed, todo ids start at 1, the lazy-tools notice follows the model's mode on the first prompt
- tests on Windows: 251 -> 18 failures of 4981 (fixture paths, JSON escaping, run-time binary paths)
- search: `web_search` follows the local browser search server when it restarts, on another port or after a brief
  outage (it re-reads `browser-search/server.json` before each search and retries once when nothing answers); when
  every backend fails, the error names each one and its reason at once instead of after the timeouts
  (engine/search-robust)
- gemini answers: `gemini_answer`, and `web_search`'s answer mode, list the sources the answer cited (title and URL)
  and say plainly when none came back; the tool promised sources and showed none (engine/search-robust)
- loop: `--until` / `--while` conditions on Windows run in Git Bash, the shell the bash tool runs, so a condition reads
  the command line a bash tool call does; `cmd /C` only where Git Bash is missing (engine/windows-paths)
- tool discovery: `tool_search` loads only the tools the query names well enough, and answers "no good match" with
  the nearest names when none does; a query like "browser plan ask user" no longer loads an MCP server's unrelated
  tools (engine/opus-fixes-d)
- `enable_tools`: its description lists every bundle with the tools it adds and one line on what they are for, so
  `vcc_recall`, `job` and `set_swarm_mode` say what loading them brings (engine/opus-fixes-d)
- `todo`: a change (add, update, remove, set, clear) answers with the changed item and `3/7 done` instead of the whole
  list; `list` still shows every item (engine/opus-fixes-d)
- `recall`: a query found by a `path:`, `cmd:`, `tool:` or `role:` filter shows the part of the entry that matched,
  not the start of it (engine/opus-fixes-d)

## 2026-12-02

- /loop: repeat a prompt until a condition holds (`--until`/`--while` command, bounds, stall detection); a timed-out
  condition ends its whole process group (engine/loop)
- side panel: main-area tab strip with one buffer per open file, collapsed rail bottom stack, empty tabs that name
  what fills them, legends for Agents and Todo, keys go to the tab that was chosen (engine/side-ux, engine/integrate)
- edit pane: syntax colours in view and edit mode; asks before dropping a dirty buffer (engine/edit-highlight)
- models: models.dev fills itself in the background when there is no usable cache; offline shows one footer line
- subagents: a worker gets every tool its agent file names; todo reaches children; one rule decides which model may
  run a subagent
- fixes: approval timeout closes only its own dialog, auth.json lock staleness, `/resume` Ctrl+D deletes the right
  file, transcript scrollbar takes the mouse, collapsed rail answers every icon (engine/stabilize)
- auto-verify: the note says the harness ran the tests, not the model

## 2026-12-01

- edit view (`ctrl+alt+e`, `F7`, `/edit`): a file pane in place of the transcript, with undo/redo and atomic save
- side panel: Files tab is a tree with folder folding and language colours; Notes holds many notes
  (`.spidair/notes/`), grouped today / this week / older; Agents shows a role glyph per run; Todo follows the agent
- /resume: a panel of three tabs (this folder, all spidair sessions, sesync)
- model panel: `ctrl+d` marks a model subagent-capable; the mark travels with the model
- tools: core set of read, bash, edit and write; everything else dormant behind `tool_search`/`use_tool`
- workspace brief: smaller; print runs (`-p`) send none, as Node
- login: Antigravity finds its OAuth client and an existing login to import; llama-swap set up through `/login`
- Windows: every child process runs in a Job Object, so a cancelled run takes its whole process tree
- approvals and secret-guard dialogs nobody answers in 30 s are denied
- usage: the footer names the window that resets soonest; OpenCode Go percentages read correctly

## 2026-11-30

- wave UI-1 (#28-#36): Nerd icons by default, Diagrams horizontal scroll, collapsible side panel (`Alt+\`), Files tab
  outside git, workspace brief once per conversation as a chip, browser URL bar and `spidair browser setup`, external
  provider processes, `/import-providers` and `spidair providers import`, Google providers (Antigravity, Vertex,
  Gemini Enterprise adapter). Details: `docs/engine/waves/2026-11-30-ui-1-REPORT.md`
- deps: sha2 0.11.2 (yanked) -> 0.11.3
- provider: OpenCode requests carry the session header (every call failed with 400 without it)
- headless compaction as Node; run profiles (`--profile`, `SPIDAIR_PROFILE`)
- Windows build checked on every merge (`windows` gate step); Windows fixes from the Wine run; MCP broker over a
  named pipe
- crate split 1: spidair-boot, spidair-theme, spidair-config
- `/import` via sesync, browser side-panel view and element picker

## 2026-11-28 to 2026-11-29

- the engine lands in `engine/`: types, agent loop, tools (read/write/edit/bash/grep/find/ls), Pi-compatible
  sessions, TUI (editor, markdown, dialogs, footer, side panel), RPC mode, subagents with worktrees, web search,
  compaction with recall, secret and command guards, MCP client, approvals and checkpoints, plan mode and hooks,
  extension registry, Claude Pro/Max login, quality gates (`gate.sh fast`/`full`, budgets, coverage, mutants)

## 2026-12-08
- tui: Git tab commit graph can be drawn as a raster image (graph_image.rs, git-graph-trial example with --png; no UI switch yet) (engine/git-graph-image)
- tui: git-graph-trial opens the Git tab's commit graph on a repository in the terminal: image column (kitty, sixel or half blocks) or text lanes, j/k scroll, q quits (engine/git-graph-image)
- tui: images with alpha keep it on kitty terminals (transparent pictures in the Diagrams tab too, RGBA instead of RGB) (engine/git-graph-image)
- tui: SPIDAIR_GIT_GRAPH=image draws the Git tab's commit graph as a picture beside the commit rows on kitty and sixel terminals; the default and terminals without pictures keep the text lanes (engine/git-graph-image)
