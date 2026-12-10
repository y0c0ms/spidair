#!/usr/bin/env bash
# winvm1-idle.sh: is the teaching PC (winvm1) free for heavy jobs? Prints one line why.
#   winvm1-idle.sh     exit 0 idle, 1 user active, 3 winvm1 unreachable
# Idle = no interactive Windows session, or every session locked for >= winvm1_IDLE_MIN (default 15) minutes.
# winvm1 runs Windows 11 Home: no quser, and WTS reports no last-input time for the console session. The lock screen
# (LogonUI.exe in the session) is the signal; it starts at lock time. An unlocked session counts as active.
set -euo pipefail
min=${winvm1_IDLE_MIN:-15}
ps=$(cat <<EOF
\$s = @(Get-Process explorer -ErrorAction SilentlyContinue | Where-Object SessionId -gt 0 | ForEach-Object SessionId | Sort-Object -Unique)
if (-not \$s) { 'idle: no interactive session'; exit }
foreach (\$id in \$s) {
  \$l = Get-Process LogonUI -ErrorAction SilentlyContinue | Where-Object SessionId -eq \$id | Select-Object -First 1
  if (-not \$l) { "active: session \$id unlocked"; exit }
  \$m = [int]((Get-Date) - \$l.StartTime).TotalMinutes
  if (\$m -lt $min) { "active: session \$id locked \$m min ago (< $min)"; exit }
}
"idle: all sessions locked >= $min min"
EOF
)
# Windows OpenSSH runs the command through PowerShell; -EncodedCommand (UTF-16LE base64) sidesteps its quoting.
enc=$(printf '%s' "$ps" | iconv -t UTF-16LE | base64 -w0)
if ! out=$(ssh -o BatchMode=yes -o ConnectTimeout=5 winvm1 "powershell -NoProfile -EncodedCommand $enc" 2>&1); then
  echo "unreachable: ${out##*$'\n'}"; exit 3
fi
out=$(printf '%s' "$out" | tr -d '\r' | grep -E '^(idle|active):' | head -1) || true
echo "${out:-unreachable: unexpected answer}"
case $out in idle:*) exit 0 ;; active:*) exit 1 ;; *) exit 3 ;; esac
