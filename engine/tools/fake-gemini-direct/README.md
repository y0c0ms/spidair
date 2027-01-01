# fake-gemini-direct

A stand-in for the local gemini-direct core (`~/.gemini-direct`) for the adapter tests: the same files and exports
`extensions/gemini-direct/engine-adapter.mjs` loads, with no network and no sign-in. Point `GEMINI_DIRECT_DIR` at this
directory. TypeScript with erasable types only (Node strips them; see the adapter header).

`generate()` answers by the last message, like `engine/tools/fake-external-provider.mjs`: `call <tool> <json>` a tool
call, `fail` an error, `slow` a tick every 100 ms until aborted, `crash` exit code 3, a tool result `tool result: <text>`,
else `echo: <text>`. A model id with `@<level>` (what `modelFor` makes of an effort level) adds a thought
`thinking about: <text>`. Env: `FAKE_CORE_LOG` (file; `stream <model>` per request, `cancel <model>` on abort).
