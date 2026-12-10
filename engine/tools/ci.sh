#!/usr/bin/env bash
# ci.sh: the engine CI, three legs in parallel from this worktree's committed HEAD.
#   ci.sh [full|nightly]          gate   eb tools/gate.sh <level> on node00main
#                                 wsl    ebw cargo nextest on node00win WSL, only while winvm1 is idle (teaching PC)
#                                 windows tools/wintest.sh (Windows tests on winvm1; it checks idleness itself)
#   ci.sh nightly --main          same, on origin/main in the worktree ~/src/dev/engine_nightly (the nightly timer)
# Logs: ~/works/engine-ci/<timestamp>/<leg>.log. Prints one line per leg; exits 1 if a leg failed (skipped is not).
set -euo pipefail
LEVEL=${1:-full}
case "$LEVEL" in full|nightly) ;; *) echo "usage: ci.sh [full|nightly] [--main]" >&2; exit 2 ;; esac
if [ "${2:-}" = --main ]; then
  nw="$HOME/src/dev/engine_nightly"; repo=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
  git -C "$repo" fetch -q origin
  [ -d "$nw" ] || git -C "$repo" worktree add -q --detach "$nw" origin/main
  git -C "$nw" checkout -q --detach origin/main
  exec "$nw/engine/tools/ci.sh" "$LEVEL"
fi
tools=$(cd "$(dirname "$0")" && pwd); cd "$tools/.."
if [ -n "$(git status --porcelain -- .)" ]; then
  echo "ci.sh: uncommitted changes under engine/ (the remote legs ship HEAD); commit first" >&2; exit 2
fi
logs="$HOME/build/engine-ci/$(date +%Y%m%d-%H%M%S)"; mkdir -p "$logs"
echo "ci.sh $LEVEL at $(git rev-parse --short HEAD), logs in $logs"

# leg <name> <function>: runs it with output in <name>.log; the function prints its result word to fd 3.
leg() { local t=$SECONDS r
  r=$("$2" 3>&1 >"$logs/$1.log" 2>&1) || r=${r:-FAIL}
  printf '%-7s  %s  %ss  %s\n' "$1" "${r:-ok}" "$((SECONDS - t))" "$logs/$1.log" >"$logs/$1.result"; }

gate() { "$tools/eb" "$tools/gate.sh" "$LEVEL" || { echo FAIL >&3; return 0; }; }

wsl() {
  [ -x "$tools/winvm1-idle.sh" ] || { echo "skipped (not on this branch)" >&3; return 0; }
  local why rc=0; why=$("$tools/winvm1-idle.sh") || rc=$?; echo "winvm1-idle: $why"
  case $rc in 0) ;; 1|3) echo "skipped ($why)" >&3; return 0 ;; *) echo FAIL >&3; return 0 ;; esac
  "$tools/ebw" cargo nextest run --workspace --locked --features spidair/gemini || echo FAIL >&3
}

windows() {
  [ -x "$tools/wintest.sh" ] || { echo "skipped (not on this branch)" >&3; return 0; }
  local rc=0; "$tools/wintest.sh" || rc=$?
  case $rc in
    0) ;;
    3) echo "skipped ($(sed -n 's/^wintest: skipped (\(.*\))$/\1/p' "$logs/windows.log" | tail -1))" >&3 ;;
    *) echo FAIL >&3 ;;
  esac
}

for l in gate wsl windows; do leg "$l" "$l" & done
wait
cat "$logs"/{gate,wsl,windows}.result
! grep -q '^[a-z]* *FAIL ' "$logs"/*.result
