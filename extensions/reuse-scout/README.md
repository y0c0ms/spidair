# reuse_scout

A tool for agents that asks: before I write this, what already exists? For each part of a task it returns one verdict:

- **BORROW**: use an existing package as is (license allowed, well maintained).
- **KITBASH**: combine or adapt existing pieces, with the glue written by us.
- **WRITE**: nothing good enough exists, or the part is a hard domain where we write our own code.

## Sources

- crates.io, npm and PyPI registries (metadata, license, recent activity).
- GitHub through the `gh` CLI (repo health, stars, license).
- Gemini repo hints (`gemini_answer` in `extensions/gemini-search`), used as suggestions only; a Gemini failure gives no hints and never fails the call.

## License policy

The allow list is read from `engine/deny.toml` (`[licenses] allow`). A candidate with an SPDX expression outside that list is never BORROW. `OR` needs one allowed alternative, `AND` needs all terms, and `X WITH Y` is allowed when `X` is allowed. A missing license means not allowed.

## Cache

Replies are cached for 24 h, one JSON file per request under `<agent dir>/reuse-scout/cache`. An expired, corrupt or missing file is a miss. Cache errors never fail a call.

## Call pattern

1. **Step 1, no `parts`.** Give `goal` and `stack`. The tool returns a split instruction: how to cut the goal into 3 to 6 parts with a name and role for each.
2. **Step 2, with `parts`.** Send 3 to 6 parts (name and role each). The tool returns one verdict per part and a short report.

Put the verdict of each part in the commit message when you add a dependency or more than about 100 lines of new logic (see `docs/engine/SWARM-BRIEF.md`).

## Tests

```sh
node --test --experimental-strip-types extensions/reuse-scout/*.test.ts extensions/reuse-scout/sources/*.test.ts
```

The default run uses recorded fixtures and an injected fetch; it does not touch the network.

Live test (opt-in, needs network and `gh`):

```sh
REUSE_SCOUT_LIVE=1 node --test --experimental-strip-types extensions/reuse-scout/*.test.ts
```

## Credits

The KITBASH design (how to combine existing parts) was learned from Kitbash, which is GPL-2.0. No code was copied from it, so this extension stays under the project license.
