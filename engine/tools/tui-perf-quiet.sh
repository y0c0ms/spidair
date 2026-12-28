#!/usr/bin/env bash
# tui-perf-quiet.sh: the full TUI perf round (tools/tui-bench.py) for a quiet window. Refuses on a busy box.
#   tools/tui-perf-quiet.sh [LOG_FILE]     (run from anywhere; default log under docs/engine/)
# Refuses unless the 1-minute load (/proc/loadavg field 1) is below 2.0 and this shell is at nice 0.
# Builds the release binary through eb and measures that file, wherever eb puts it; the bench itself never runs through eb.
# After the build it waits until the load is below 2.0 again (at most 15 minutes, then it refuses).
# Round: IDLE x5 (--only echo --match streaming --samples 200), then BUSY x5 (same, plus --busy 12 at nice 10).
set -uo pipefail
ENGINE=$(cd "$(dirname "$0")/.." && pwd)
REPO=$(cd "$ENGINE/.." && pwd)
LOG=${1:-$REPO/docs/engine/tui-perf-quiet-$(date +%Y%m%d-%H%M%S).txt}

quiet() { L=$(cut -d' ' -f1 /proc/loadavg); awk -v l="$L" 'BEGIN { exit !(l < 2.0) }'; }
if ! quiet; then
  echo "REFUSED: 1-minute load $L is not below 2.0 (shared box). Re-run in a quiet window."
  exit 1
fi
if [ "$(nice)" != 0 ]; then
  echo "REFUSED: this shell runs at nice $(nice); the bench must run at nice 0."
  exit 1
fi

(cd "$ENGINE" && eb cargo build --release -p spidair) || { echo "BUILD FAILED"; exit 1; }
TARGET=$(cd "$ENGINE" && eb cargo metadata --format-version 1 --no-deps | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
BIN=$TARGET/release/spidair
[ -n "$TARGET" ] && [ -x "$BIN" ] || { echo "NO BINARY: the build left none at $BIN"; exit 1; }
waited=0
until quiet; do
  if [ $waited -ge 900 ]; then echo "REFUSED: 1-minute load $L did not fall below 2.0 within 15 minutes of the build."; exit 1; fi
  sleep 5; waited=$((waited + 5))
done
mkdir -p "$(dirname "$LOG")"
echo "binary: $BIN ($(date -r "$BIN" '+%F %T'))" | tee "$LOG"
FAILED=0

run() {  # run NAME [extra bench args]
  local name=$1; shift
  {
    echo "=== $name ==="
    echo "load-before: $(cat /proc/loadavg)"
    echo "bench-nice: $(nice)"
    python3 "$ENGINE/tools/tui-bench.py" --app "$BIN" --only echo --match streaming --samples 200 "$@"
    rc=$?
    echo "exit=$rc"
    echo "load-after: $(cat /proc/loadavg)"
    [ "$rc" = 0 ]
  } 2>&1 | tee -a "$LOG" || FAILED=$((FAILED + 1))
}

for i in 1 2 3 4 5; do run "IDLE $i"; done
for i in 1 2 3 4 5; do run "BUSY $i" --busy 12; done
echo "log: $LOG"
[ "$FAILED" = 0 ] || { echo "FAILED: $FAILED of 10 runs measured nothing or not everything (see the log)"; exit 1; }
