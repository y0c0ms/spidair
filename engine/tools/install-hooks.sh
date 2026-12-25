#!/usr/bin/env bash
# Install engine/tools/pre-commit as the repo's pre-commit hook (shared by all worktrees; respects core.hooksPath).
# Copies (worktrees come and go); idempotent; refuses to replace a different existing hook.
#   install-hooks.sh            run from any worktree of the repo
set -euo pipefail
src="$(cd "$(dirname "$0")" && pwd)/pre-commit"
if hp=$(git config core.hooksPath); then
  case $hp in /*) dir=$hp ;; *) dir="$(git rev-parse --show-toplevel)/$hp" ;; esac
else
  dir="$(cd "$(git rev-parse --git-common-dir)" && pwd)/hooks"
fi
dst="$dir/pre-commit"
if [ -e "$dst" ] || [ -L "$dst" ]; then
  if [ ! -L "$dst" ] && cmp -s "$src" "$dst" && [ -x "$dst" ]; then echo "up to date: $dst"; exit 0; fi
  if ! grep -q '^# spidair pre-commit hook' "$dst" 2>/dev/null; then
    echo "refusing: a different pre-commit hook exists at $dst (merge it by hand or remove it)" >&2; exit 1
  fi
  rm -f "$dst"   # older version of our own hook: replace
fi
mkdir -p "$dir"
cp "$src" "$dst"; chmod +x "$dst"
echo "installed: $dst"
