# Vendored: crossterm 0.29.0 (one patch)

- **Upstream:** crossterm 0.29.0, crates.io, `crossterm-0.29.0.crate`
- **Upstream checksum (sha256 of the .crate):** `d8b9f2e4c67f833b660cdb0a3523065869fb35570177239812ed4c905aeff87b`
  (the same value as the `checksum` in `engine/Cargo.lock`; the tree in `vendor/crossterm/` is that .crate, unpacked, unchanged except for the patch below)
- **Patch:** `vendor/crossterm.patch`. It touches three files:
  - `src/event/source/unix/mio.rs`: the tty reader and the event batch (below).
  - `src/event/source/windows.rs`: the console's records are read many at a time ("Windows" below).
  - `Cargo.toml`: adds the rustix `event` feature (already in the lock file's rustix package; no new crate).
  - Reproduce the patched tree from the published crate: unpack the `.crate` into `vendor/crossterm` of a scratch
    directory, run `patch -p1 < engine/vendor/crossterm.patch` in that scratch directory, and compare with `engine/vendor/crossterm`
    (checked 2026-12-06: identical apart from `Cargo.lock`, `.orig` and `.cargo_vcs_info.json`; checked again 2026-12-28 with
    `diff -r --strip-trailing-cr`, as most files are in git with LF line ends).
- **Bytes:** the crate's files have CRLF line endings; they are kept as published. `vendor/.gitattributes` (`* -text`) stops git from converting them. The one file the patch changes keeps CRLF too, so the patch touches only the changed lines.
- **Wiring:** `engine/Cargo.toml` `[patch.crates-io] crossterm = { path = "vendor/crossterm" }`, and `exclude = ["vendor"]` so the copy is not a workspace member.

## Why

crossterm's unix event source is edge-triggered (mio), and it had three ways to lose input or a resize:

1. The tty reader read one 1024-byte chunk and returned as soon as one event parsed. The rest stayed in the kernel, and
   no new edge came for data already there: a 3000-byte burst with its Enter never submitted, and a 64 KB paste could
   block the terminal writer until the next key press.
2. The batch loop returned on the first token it handled. A SIGWINCH earlier in a batch returned before the tty token
   was read, so the tty edge was consumed and its input stayed unread (the same stall, with a resize).
3. A resize returned before the tty token of the same batch was handled, and the tty token of a batch that ended with a
   key event was never drained either.

The fix:

- Every read of the tty first asks the kernel whether input is ready (`tty_has_input`, a zero-timeout poll), then reads.
  This is needed because the tty fd is blocking (crossterm never makes it non-blocking): an unconditional
  read-until-`WouldBlock` would wait forever on an empty tty. The same check also stops a hung-up tty (EOF) from looping.
- `try_read` reads the tty directly before it waits, so input is found even when its edge was consumed earlier.
- The batch loop handles every token: a resize is queued in the parser and returned after the batch, not returned early.

A later fix in the same file (2026-12-23, `docs/engine/changes/2026-12-23-split-escape.md`): an input that ends in a lone ESC
byte was the Esc key at once, so an escape sequence that a network split there became Esc and its other bytes as text (a
paste then sent its first line). `read_tty` now waits up to 50 ms (`ESCAPE_WAIT`) for the rest. Two ESC bytes in one read are
two Esc keys; upstream makes one of them.

Windows does not compile this file (`#[cfg(unix)]` module).

### Windows

`WindowsEventSource::try_read` asked the console for one key record at a time, with three calls to the console's process for each
(open `CONIN$`, count, read): 0.13 ms per record, and a pasted character is two records, so 100 KB took 28 s. It now takes every
record that waits in one call and hands them out one by one (2026-12-28, `docs/engine/changes/2026-12-28-win-paste-speed.md`).
The rule that must stay: when `try_read` returns `None`, no record is held back. Spidair stops reading only then (a restart, an
external editor), so the next reader of the console gets every later key.

## Local changes outside the patch

- 2026-12-18, `src/terminal/sys/unix.rs:87` (`window_size`, the `not(feature = "libc")` branch): the parentheses around
  the closure body `(FileDesc::Owned(file.into()))` are removed. Reason: rustc's `unused_parens` fails `cargo doc` with
  `-D warnings` (CI job `deny, docs, machete`) on every branch. No behaviour change. It is not in `vendor/crossterm.patch`,
  so the reproduction check above also differs at that line.

- 2026-12-30, `src/event/sys/unix/parse.rs` and `src/event.rs` (`InternalEvent::Ignored`): an APC sequence
  (`ESC _ ... ESC \`, e.g. a kitty graphics reply) is consumed whole and ignored instead of becoming Alt+`_` and typed
  characters when it arrives late at the prompt (`docs/engine/changes/2026-12-30-fix-m-ext.md`). Not in
  `vendor/crossterm.patch`, so the reproduction check differs at that file too.

## How to drop it

When an upstream crossterm release contains the fix (a release after 0.29.0 whose tty reader reads until empty before
returning an event):

1. Bump the `crossterm` version in `engine/Cargo.toml` `[workspace.dependencies]` (the pin is line 71) to that release.
2. Delete `engine/vendor/`, the `[patch.crates-io]` entry and the `exclude = ["vendor"]` line in `engine/Cargo.toml`, and the `vendor/**` entry in `engine/_typos.toml`.
3. Run `cargo update -p crossterm` and the regression tests `tty_input_pty` (`input_burst_of_3000_bytes_arrives_in_full_without_more_keys`, `bracketed_paste_of_64k_arrives_in_full_without_more_keys`, `an_arrow_key_split_after_its_escape_is_the_arrow`, `a_paste_split_after_its_first_escape_is_one_paste`), and on Windows, by hand, `a_100_kb_paste_is_in_the_editor_within_its_budget` (`windows_conpty.rs`, ignored in CI): upstream must read the console in batches too.
4. Update the CHANGELOG line and `docs/engine/SWITCH-READINESS.md` if it mentions the vendored copy.

Upstream issue text: `/home/user/build/briefs/crossterm-upstream-issue.md` (not posted).
