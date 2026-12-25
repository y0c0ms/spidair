#!/bin/sh
# Test double for Piper. Plays no audio and loads no model.
#   stdin is appended byte for byte to $FAKE_PIPER_LOG (the sentence and the newline Piper needs).
#   the arguments are appended to $FAKE_PIPER_ARGS, one line per call.
#   a sentence that contains FAKE_FAIL_MARKER (default FAILME) makes it exit 3 without output.
#   $FAKE_PIPER_SLEEP seconds are waited before the wav is written (for interrupt tests).
#   the output is $FAKE_PIPER_SOURCE copied to the -f path when that is set (a fixture render, for effects tests).
#   otherwise it is a valid 0.1 s silent WAV (22050 Hz, mono, 16 bit) at the -f path.
out=""
if [ -n "$FAKE_PIPER_ARGS" ]; then printf '%s\n' "$*" >> "$FAKE_PIPER_ARGS"; fi
while [ $# -gt 0 ]; do
  case "$1" in
    -f) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
input="$out.stdin"
cat > "$input"
if grep -q "${FAKE_FAIL_MARKER:-FAILME}" "$input"; then
  rm -f "$input"
  echo "fake piper: refused" >&2
  exit 3
fi
if [ -n "$FAKE_PIPER_LOG" ]; then cat "$input" >> "$FAKE_PIPER_LOG"; fi
rm -f "$input"
if [ -n "$FAKE_PIPER_SLEEP" ]; then sleep "$FAKE_PIPER_SLEEP"; fi
if [ -n "$FAKE_PIPER_SOURCE" ]; then
  cp "$FAKE_PIPER_SOURCE" "$out"
  exit 0
fi
printf 'RIFF\136\021\000\000WAVEfmt \020\000\000\000\001\000\001\000\042\126\000\000\104\254\000\000\002\000\020\000data\072\021\000\000' > "$out"
head -c 4410 /dev/zero >> "$out"
