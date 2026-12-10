#!/bin/sh
# Test double for sox. Appends its arguments to $FAKE_SOX_LOG, one line per call. It copies the first .wav argument
# to the last .wav argument, so trims, pitch passes, joins and the final pass produce a file without real processing.
# Real sox behaviour is checked by effects.test.ts, which runs only when sox is installed.
if [ -n "$FAKE_SOX_LOG" ]; then printf '%s\n' "$*" >> "$FAKE_SOX_LOG"; fi
first=""
last=""
for arg in "$@"; do
  case "$arg" in
    *.wav)
      if [ -z "$first" ]; then first="$arg"; fi
      last="$arg"
      ;;
  esac
done
cp "$first" "$last"
