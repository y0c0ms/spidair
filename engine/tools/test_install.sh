#!/usr/bin/env bash
# Tests of install.sh's `--from` path (place and prune) in a temp HOME, with fake binaries that print the version line a
# build prints. Run: bash engine/tools/test_install.sh (exit 0 when every check passes).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
install="$here/install.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fail() { echo "test_install: FAIL: $*" >&2; exit 1; }

# fake <path> <version line>: an executable whose `--version` prints the line.
fake() {
  printf '#!/bin/sh\necho "%s"\n' "$2" >"$1"
  chmod 755 "$1"
}
# names <dir>: the entries of a folder, one line, sorted.
names() { ls -1 "$1" | sort | paste -sd' ' -; }

# A dev install over old versions: a numeric and a hash-named folder, a previous link, and an old staging folder.
home="$work/dev-home"
lib="$home/.local/lib/spidair"
mkdir -p "$lib/versions"
for spec in "0.2.1:2025-12-01" "0.1.0:2026-01-01" "4cc5dadc4fa2:2026-01-02" "0.2.3:2026-01-03" "0.2.5:2026-01-05" ".install-old.1:2026-01-01"; do
  name=${spec%%:*}
  mkdir -p "$lib/versions/$name"
  echo "$name" >"$lib/versions/$name/spidair"
  touch -d "${spec#*:}" "$lib/versions/$name"
done
ln -s versions/0.1.0 "$lib/current"
ln -s versions/4cc5dadc4fa2 "$lib/previous"

fake "$work/spidair-dev" "spidair 0.2.4 (dev, 4cc5dadc4fa2+dirty, built 2026-12-11)"
HOME="$home" bash "$install" --from "$work/spidair-dev" >"$work/out" 2>"$work/err" || fail "dev install: $(cat "$work/err")"

[ "$(readlink "$lib/current")" = "versions/0.2.4-4cc5dadc4fa2" ] || fail "current is $(readlink "$lib/current")"
[ "$(readlink "$lib/previous")" = "versions/0.1.0" ] || fail "previous is $(readlink "$lib/previous")"
# Kept: the three newest by mtime (the new one, 0.2.5, 0.2.3) plus current and previous (0.1.0). Pruned: 0.2.1 and the
# hash-named 4cc5dadc4fa2. The staging folder is not a version and stays.
[ "$(names "$lib/versions")" = "0.1.0 0.2.3 0.2.4-4cc5dadc4fa2 0.2.5" ] || fail "versions left: $(names "$lib/versions")"
[ -d "$lib/versions/.install-old.1" ] || fail "the staging folder was removed"
grep -q "removing old version 4cc5dadc4fa2" "$work/err" || fail "the hash-named version was not reported as removed: $(cat "$work/err")"
grep -q "removing old version 0.2.1" "$work/err" || fail "0.2.1 was not reported as removed: $(cat "$work/err")"
line=$(HOME="$home" "$home/.local/bin/spidair" --version)
[ "$line" = "spidair 0.2.4 (dev, 4cc5dadc4fa2+dirty, built 2026-12-11)" ] || fail "the installed binary says: $line"

# A release-form binary is named by its version alone.
release_home="$work/release-home"
fake "$work/spidair-release" "spidair 0.2.4 (4cc5dadc4fa2)"
HOME="$release_home" bash "$install" --from "$work/spidair-release" >/dev/null 2>&1 || fail "release install"
[ "$(readlink "$release_home/.local/lib/spidair/current")" = "versions/0.2.4" ] || fail "a release is named by its version"

# A folder a process runs from is kept though it is older than the newest three: also one whose binary was removed while
# the process ran (the kernel names it `... (deleted)`). This is the 2026-12-12 incident. It needs /proc (Linux).
if [ -d /proc/self ]; then
  run_home="$work/running-home"
  run_lib="$run_home/.local/lib/spidair"
  mkdir -p "$run_lib/versions"
  sleep_bin=$(command -v sleep)
  for spec in "0.1.0:2026-01-01" "0.2.1:2025-12-01" "0.2.3:2026-01-03" "0.2.5:2026-01-05"; do
    name=${spec%%:*}
    mkdir -p "$run_lib/versions/$name"
    cp "$sleep_bin" "$run_lib/versions/$name/spidair"
    touch -d "${spec#*:}" "$run_lib/versions/$name"
  done
  ln -s versions/0.2.5 "$run_lib/current"
  "$run_lib/versions/0.2.1/spidair" 30 &
  kept_pid=$!
  "$run_lib/versions/0.1.0/spidair" 30 &
  gone_pid=$!
  # Wait until the second process has exec'd the copy (its /proc/<pid>/exe names it), then remove the binary.
  for _ in $(seq 100); do
    [[ "$(readlink /proc/$gone_pid/exe)" == */versions/0.1.0/spidair ]] && break
    sleep 0.05
  done
  rm -f "$run_lib/versions/0.1.0/spidair"
  HOME="$run_home" bash "$install" --from "$work/spidair-dev" >/dev/null 2>"$work/running-err" || fail "install over running versions: $(cat "$work/running-err")"
  kill "$kept_pid" "$gone_pid" 2>/dev/null || true
  [ -d "$run_lib/versions/0.2.1" ] || fail "the folder a process runs from was pruned"
  [ -d "$run_lib/versions/0.1.0" ] || fail "the folder of a process whose binary was removed was pruned"
else
  echo "test_install: the running-process check needs /proc: skipped"
fi

# --no-prune keeps every old folder.
keep_home="$work/keep-home"
mkdir -p "$keep_home/.local/lib/spidair/versions/0.2.1"
HOME="$keep_home" bash "$install" --from "$work/spidair-dev" --no-prune >/dev/null 2>&1 || fail "--no-prune install"
[ -d "$keep_home/.local/lib/spidair/versions/0.2.1" ] || fail "--no-prune removed a version"

echo "test_install: ok"
