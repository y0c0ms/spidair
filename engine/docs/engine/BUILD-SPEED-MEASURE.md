# Build speed: edit-to-test and mutants, measured 2026-12-06

Host: 12 cores, load 12-18 from other agents, btrfs /home, mold through `eb`, sccache shared. Every number is one run
unless marked; the cold outliers are noted. Commands run from `engine/` through `~/scr/eb` with `EB_MIN_DISK_GB=30`.

## Edit-to-test (incremental, after `touch crates/spidair-tui/src/text.rs`)

| step | command | wall time |
|---|---|---|
| (a) lib test binary | `cargo test -p spidair-tui --lib --no-run` | 12.6, 12.7, 12.7 s (cold outlier 36.9 s on the first run) |
| (b) integration binary | `cargo test -p spidair-tui --test it --no-run` | 5.8, 5.6, 5.7 s |
| dev `debug = "line-tables-only"` (kept) vs `debug = 0` | (a) and (b) | 12.7 / 5.7 s vs 12.1 / 5.5 s: within noise, rejected |
| small leaf: touch `spidair-testkit/src/lib.rs` | (a) | 8.8, 8.7 s, 2 crates recompiled |

The brief's ~200 s before a test runs is not reproduced on a warm target. Cold first builds after a profile change
(the `debug = 0` run) took 79 s for the lib. `CARGO_INCREMENTAL=0` is set by `eb`, so each touched crate recompiles
whole; a split of spidair-tui (below) bounds that.

Linker: mold 2.40.4 via `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS` set in `eb`. No `.cargo/config.toml` in the
engine. Compile/link split (c) not measured: no `-Wl,--stats` run was done in this pass.

## Mutants (text.rs, shard 0/23 = 5 of 115 mutants, all caught in every run)

| run | command | unmutated baseline | total wall time |
|---|---|---|---|
| before: dev, all targets | `cargo mutants --in-place --test-tool nextest -p spidair-tui -f text.rs --shard 0/23` | build + 38 s test | 116 s |
| dev, `-- --lib` | same + `-- --lib` | 10 s test | 97 s |
| mutants profile, all targets | same + `--profile mutants` | 29 s build + 38 s test | 143 s |
| mutants profile, `-- --lib` (kept) | same + `--profile mutants -- --lib` | 9 s build + 10 s test | 91 s |

Per mutant (total minus baseline, over 5): about 16 s dev all targets, about 14 s for the kept setup. The night estimate
for text.rs (115 mutants) is about 27 min, not 6 h. For the editor (735 mutants) the estimate is about 3 h, extrapolated
from this sample. It is not measured on the editor files.

Findings: `--in-place` rejects `-j` in cargo-mutants 27.1, so the old night script (`--in-place -j 1`) would fail at the
first build. Copies cannot build: spidair-tui `include_str!`s `config/login-providers.json` outside `engine/`.

## Split proposal (not implemented)

spidair-tui `src/` is about 79,900 lines including tests (wc, not the budget count). Leaf modules with no crate-internal dependency:
- `text.rs` (574 lines): depends only on the widget crate's Line and Span types, unicode-width, unicode-segmentation and `spidair_anim::FrameBuilder`. Best first
  candidate for a `spidair-text` crate, after `FrameBuilder` moves or is re-exported.
- `markdown.rs` (921 lines) is not a leaf: it uses `highlight`, `panel::diagram`, `panel::viewer` and `text`.
- `commands/complete.rs` (669 lines) is not a leaf: it uses `component` and `theme`.

Rebuild value: a change in `text.rs` would rebuild `spidair-text` plus its dependents, not the whole tui crate. The
measured number for a leaf is the testkit row above (8.8 s). A `spidair-text` crate would be expected at that order.
This is an estimate, not a measurement.
