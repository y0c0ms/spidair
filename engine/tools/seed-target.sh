#!/usr/bin/env bash
# seed-target.sh <from> <to>: give a new worktree its own copy of another worktree's ./target, so its first build reuses
# the compiled dependencies. The copy is `cp -a --reflink=always` (copy-on-write on btrfs/xfs: near instant, no shared
# files afterwards). Refuses to overwrite an existing target and refuses when reflinks are not supported (a plain copy
# of several GB is not worth it; build cold instead).
# <from> and <to> are either a worktree root (its cargo workspace is <root>/engine/) or the engine/ dir itself:
#   <dir>/engine/Cargo.toml exists -> the workspace is <dir>/engine (worktree root);
#   <dir>/Cargo.toml exists        -> the workspace is <dir> (engine/ dir).
set -euo pipefail
[ $# -eq 2 ] || { echo "usage: seed-target.sh <from> <to>   (each: a worktree root or its engine/ dir)" >&2; exit 2; }
workspace() {  # <arg> -> the engine/ dir (cargo workspace root) or an error
  local d
  [ -d "$1" ] || { echo "seed-target: no such directory: $1" >&2; exit 1; }
  d=$(realpath -- "$1")
  if [ -f "$d/engine/Cargo.toml" ]; then echo "$d/engine"
  elif [ -f "$d/Cargo.toml" ]; then echo "$d"
  else echo "seed-target: $1 is neither a worktree root (no engine/Cargo.toml) nor an engine/ dir (no Cargo.toml)" >&2; exit 1
  fi
}
from_ws=$(workspace "$1")
to_ws=$(workspace "$2")
from="$from_ws/target"
to="$to_ws/target"
[ -d "$from" ] || { echo "seed-target: no target at $from" >&2; exit 1; }
[ -e "$to" ] && { echo "seed-target: $to exists; remove it first" >&2; exit 1; }
cp -a --reflink=always "$from" "$to" || { echo "seed-target: reflink copy failed (filesystem without reflinks?)" >&2; rm -rf "$to"; exit 1; }
echo "seed-target: $from -> $to"
