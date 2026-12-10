# sccache across worktrees (round 3 build-speed, item 2)

Make workspace crates hit the shared sccache (0.20.1) in a new worktree. Measured on a loaded machine (loadavg 28-30, 12 cores); one run per row (walls +-10%).

## Result

- B after A (new worktree): Rust 326/416 hits (78.4%, 88 misses) -> 406/416 (97.6%, 10 misses).
- Overall (Rust + C/asm, 830 compiles): 89.2% -> 98.8%; C/asm always hit.

## Findings (evidence)

1. Arguments are path-free for workspace crates: sources are relative to the workspace root
   (`crates/spidair-lazy/src/lib.rs`), `-C metadata` is workspace-relative, and sccache drops `-L`, `--extern`,
   `--out-dir` (rust.rs ~2165). serde_core args differ only in `--out-dir`.
2. The break is dep-info `env-dep:OUT_DIR` (a value under `<wt>/engine/target`), hashed in full. Crates with
   `include!(concat!(env!("OUT_DIR"),...))`: serde, serde_core, thiserror, ref_cast, web_atoms, tree-sitter,
   unicode-general-category, rustversion. Crates linking them miss too (extern content hashes cascade).
3. `SCCACHE_BASEDIRS` exists in 0.20.1 and covers Rust: cwd (rust.rs item 9), CARGO_* values and env-deps go
   through `strip_basedirs_os` (docs/Rust.md). The server reads it at start, so use one server per root.
   `SCCACHE_SERVER_UDS` is honoured (commands.rs get_addr).
4. `SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS` applies only to dep-info env-deps; the `CARGO_*` loop (rust.rs ~2243)
   always strips. So `CARGO_MANIFEST_DIR` is listed as verbatim too. Without that, a cached rlib would carry A's
   `CARGO_MANIFEST_DIR` into B (`spidair` ext_build/ext_port read `../../tools`): stale input in B.
5. Restored `.d` files are rewritten to the local root (718 of 718 mention w3, none w2): cargo's freshness check
   sees B's paths. Do not add `--remap-path-prefix` to RUSTFLAGS: it would change every dependency key.

## Chosen env (eb change)

Per-worktree basedir and server; verbatim `CARGO_MANIFEST_DIR`. Patch: `~/works/build-speed-3/eb-sccache.patch`.
Inline (tested as `eb-exp`, same block, private dirs), added after the `export CARGO_INCREMENTAL=0` line:

```diff
+wt=$(git rev-parse --show-toplevel 2>/dev/null || pwd -P)   # one sccache server per worktree root
+mkdir -p "$HOME/.cache/sccache-engine-srv"
+export SCCACHE_BASEDIRS="$wt" SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS=CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH,CARGO_TARGET_TMPDIR,INSTA_WORKSPACE_ROOT
+export SCCACHE_SERVER_UDS="$HOME/.cache/sccache-engine-srv/$(printf %s "$wt" | sha1sum | cut -c1-16).sock"
```


## Before / after (fresh target each build; private cache seeded from the shared one)

| run | eb | Rust hit / miss | Rust | overall | wall | load start -> end |
|---|---|---|---|---|---|---|
| A cold | old | 326 / 90 | 78.4% | 89.2% | 88 s | 20.6 -> 28.4 |
| B after A | old | 326 / 90 | 78.4% | 89.2% | 112 s | 27.5 -> n/r |
| A cold | new | 319 / 97 | 76.7% | 88.3% | 103 s | 30.2 -> 28.6 |
| B after A | new | 406 / 10 | 97.6% | 98.8% | 70 s | 28.6 -> 30.4 |

A cold is not faster: its seeded entries use the old raw-path keys (97 misses, one-time repopulation).
The win is B after A: 78% -> 98% Rust, 112 s -> 70 s.

## Proof steps (new eb-exp)

- A cold, then B after A: table above. B misses: castaway, compact_str, 4 TUI crates, spidair,
  spidair_anim, spidair_tui, spidair_userexts.
- One-line edit in B: `crates/spidair-budget/src/limits.rs:59` and its assertion `tests/it/limits.rs:24`,
  "max turns" -> "max turn limit". Build: 134 hits, 4 misses = spidair_budget, spidair, spidair_subagents,
  spidair_tui (its reverse deps). `cargo nextest run -p spidair-budget`: 52/52 pass with the new literal.
- Revert (Edit; `git checkout` was blocked): B `git diff` empty; build 167/167 hits; nextest 52/52.

## Correctness

(a) Content and macros (grep of engine/, src and tests):
- `include_str!`/`include_bytes!`: 12 in src, 44 in tests. Content is in dep-info, so it is hashed. Proof: +1 byte
  in `crates/spidair-theme/assets/spidair-minimal.json` -> spidair_theme misses; touch only -> hits; file restored.
- `env!("CARGO_MANIFEST_DIR")`: 23 files. Library source: spidair (changelog, ext_build, ext_port) and
  spidair-userexts (lib.rs); verbatim, so per checkout. Others are tests/examples (never cached).
- `env!("CARGO_PKG_*")`: 9, same across checkouts. `file!()`, `module_path!`: 0 uses.
- `OUT_DIR` via `include!`: content hashed; generated files come from B's own build script.

(b) Path-asserting tests: fixtures via `CARGO_MANIFEST_DIR` in spidair-compact, spidair-guard, spidair-session,
spidair-skills, spidair-tui, spidair-userexts, spidair, ext/away, ext/loop-guard, ext/thinking-guard. Test
binaries are linked and never cached, so no cross-checkout artifact is reused. No panic-message path
assertions found by grep. The full suite was not run for this item.

(c) B rebuilds after an edit (above): spidair_budget and its reverse deps miss; the test sees the new literal.

## Still missing and why

- castaway, compact_str, the TUI crates, spidair, spidair_anim, spidair_tui: they depend on rustversion, a
  proc-macro. Proc-macros are never cached, and its `.so` differs between A and B (34 bytes in build-id and
  `.rustc` metadata; no path strings). Its extern hash then differs. Not root-caused further.
- spidair_userexts: `env!("CARGO_MANIFEST_DIR")`, verbatim by design.

## Residual risks

- Restored rlibs carry A's source-map paths in debug metadata (debugger/backtrace only). Keys rely on rustc
  listing `env!` reads in dep-info; `std::env::var` in proc-macros is not covered.
- One server per worktree root; symlinked worktree paths give misses, not stale hits. Old raw-path entries are
  orphaned (10 GB cap may evict). ebw overflow is unaffected. The eb change is not applied yet.
