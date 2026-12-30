#!/usr/bin/env bash
# tui-perf-quiet.sh: the full TUI perf round (tools/tui-bench.py) for a quiet window. Refuses on a busy box.
#   tools/tui-perf-quiet.sh [LOG_FILE]     (run from anywhere; default log under docs/engine/)
# Refuses unless the 1-minute load (/proc/loadavg field 1) is below 2.0 and this shell is at nice 0.
# Builds the release binary through eb; the bench itself never runs through eb.
# Round: IDLE x5 (--only echo --match streaming --samples 200), then BUSY x5 (same, plus --busy 12 at nice 10).
set -uo pipefail
ENGINE=$(cd "$(dirname "$0")/.." && pwd)
REPO=$(cd "$ENGINE/.." && pwd)
LOG=${1:-$REPO/docs/engine/tui-perf-quiet-$(date +%Y%m%d-%H%M%S).txt}
BIN=$ENGINE/target/release/spidair

L=$(cut -d' ' -f1 /proc/loadavg)
if ! awk -v l="$L" 'BEGIN { exit !(l < 2.0) }'; then
  echo "REFUSED: 1-minute load $L is not below 2.0 (shared box). Re-run in a quiet window."
  exit 1
fi
if [ "$(nice)" != 0 ]; then
  echo "REFUSED: this shell runs at nice $(nice); the bench must run at nice 0."
  exit 1
fi

(cd "$ENGINE" && eb cargo build --release -p spidair) || { echo "BUILD FAILED"; exit 1; }
mkdir -p "$(dirname "$LOG")"
: > "$LOG"

run() {  # run NAME [extra bench args]
  local name=$1; shift
  {
    echo "=== $name ==="
    echo "load-before: $(cat /proc/loadavg)"
    echo "bench-nice: $(nice)"
    python3 "$ENGINE/tools/tui-bench.py" --app "$BIN" --only echo --match streaming --samples 200 "$@"
    echo "exit=$?"
    echo "load-after: $(cat /proc/loadavg)"
  } 2>&1 | tee -a "$LOG"
}

for i in 1 2 3 4 5; do run "IDLE $i"; done
for i in 1 2 3 4 5; do run "BUSY $i" --busy 12; done
echo "log: $LOG"
