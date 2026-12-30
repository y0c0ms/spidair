#!/usr/bin/env bash
# Tests of install.sh on Windows, in Git Bash, in a temp HOME: the zip, the junctions, the `.cmd` launcher, the settings and
# the release list, with every Python on PATH answering as the Microsoft Store stub does (a PC without Python; before
# 27 Dec 2026 the script needed `python3` there and stopped with "no release was found"). ci.yml runs it on GitHub's
# Windows; by hand: bash engine/tools/test_install_windows.sh (exit 0 when every check passes).
set -euo pipefail
case "$(uname -s)" in MINGW*|MSYS*) ;; *) echo "test_install_windows: needs Git Bash on Windows" >&2; exit 2 ;; esac
here=$(cd "$(dirname "$0")" && pwd)
install="$here/install.sh"
work=$(mktemp -d)
server=''
trap '[ -z "$server" ] || kill "$server" 2>/dev/null || true; rm -rf "$work"' EXIT
fail() { echo "test_install_windows: FAIL: $*" >&2; exit 1; }
win() { cygpath -w "$1" | sed "s/'/''/g"; }   # for a PowerShell string in single quotes
ps1() { powershell.exe -NoProfile -NonInteractive -Command "$1" | tr -d '\r'; }

real_python=$(command -v python || true)
mkdir "$work/stubs"
for name in python python3 py; do
  printf '#!/bin/sh\necho "Python was not found; run without arguments to install from the Microsoft Store" >&2\nexit 49\n' >"$work/stubs/$name"
done
chmod 755 "$work/stubs"/*
export PATH="$work/stubs:$PATH"

# exe <path> <version>: a real program that prints the version line, as the launcher (cmd) can only start a real one.
exe() {
  ps1 "Add-Type -OutputType ConsoleApplication -OutputAssembly '$(win "$1")' -TypeDefinition 'public static class P { public static void Main(string[] a) { System.Console.WriteLine(\"spidair $2 (0123456789ab) \" + string.Join(\"|\", a)); } }'"
}
# archive <version>: the release's zip with the engine and its two helpers at its root; prints its name.
archive() {
  local dir="$work/zip-$1" name="spidair-$1-x86_64-pc-windows-gnu.zip"
  mkdir -p "$dir"; exe "$dir/spidair.exe" "$1"; echo pdf >"$dir/spidair-pdf.exe"; echo voice >"$dir/spidair-voice-io.exe"
  ps1 "Compress-Archive -Path '$(win "$dir")\\*' -DestinationPath '$(win "$work/$name")'" >/dev/null
  echo "$name"
}
# points <link>: the folder a junction names; "no junction" for anything else.
points() { ps1 "\$i = Get-Item -LiteralPath '$(win "$1")' -Force; if (\$i.LinkType -eq 'Junction') { Split-Path -Leaf @(\$i.Target)[0] } else { 'no junction' }"; }

first=$(archive 0.2.11); second=$(archive 0.2.12)
# A space and a quote in the user's folder: C:\Users\Rose O'Brien.
home="$work/Rose O'Brien"; lib="$home/.local/lib/spidair"; mkdir -p "$home"

HOME="$home" bash "$install" --from "$work/$first" >"$work/out" 2>&1 || fail "first install: $(cat "$work/out")"
grep -q "installed spidair 0.2.11 (previous: none)" "$work/out" || fail "first install says: $(cat "$work/out")"
[ "$(points "$lib/current")" = 0.2.11 ] || fail "current is $(points "$lib/current")"
[ ! -e "$lib/previous" ] || fail "a first install has a previous version"
for file in spidair.exe spidair-pdf.exe spidair-voice-io.exe; do [ -f "$lib/current/$file" ] || fail "$file is not installed"; done

HOME="$home" bash "$install" --from "$work/$second" >"$work/out" 2>&1 || fail "second install: $(cat "$work/out")"
[ "$(points "$lib/current")" = 0.2.12 ] || fail "current is $(points "$lib/current")"
[ "$(points "$lib/previous")" = 0.2.11 ] || fail "previous is $(points "$lib/previous")"
[ -f "$lib/versions/0.2.11/spidair.exe" ] || fail "the old version was emptied through its junction"
[ -z "$(find "$lib" -maxdepth 1 -name '*.tmp.*')" ] || fail "a temporary link is left"

# The launcher, from cmd, with arguments.
said=$(ps1 "& '$(win "$home/.local/bin/spidair.cmd")' --version 'two words'")
[ "$said" = "spidair 0.2.12 (0123456789ab) --version|two words" ] || fail "the launcher says: $said"

# The same version again is a repair.
rm "$lib/versions/0.2.12/spidair-pdf.exe"
HOME="$home" bash "$install" --from "$work/$second" >"$work/out" 2>&1 || fail "repair: $(cat "$work/out")"
grep -q "reinstalled spidair 0.2.12" "$work/out" || fail "a repair says: $(cat "$work/out")"
[ -f "$lib/current/spidair-pdf.exe" ] || fail "a repair did not bring the helper back"

# A build's folder: the helpers go along under their Windows names.
HOME="$work/build-home" bash "$install" --from "$work/zip-0.2.12" >"$work/out" 2>&1 || fail "a build: $(cat "$work/out")"
[ -f "$work/build-home/.local/lib/spidair/current/spidair-voice-io.exe" ] || fail "the voice helper of a build is not installed"

# From a server: the settings name it, its repository and the token; drafts and prereleases are passed over.
if [ -n "$real_python" ]; then
  www="$work/www"; files="$www/me/spidair/releases/download"
  for name in "$first" "$second"; do
    version=${name#spidair-}; version=${version%%-*}
    mkdir -p "$files/v$version"; cp "$work/$name" "$files/v$version/"
    (cd "$files/v$version" && sha384sum --text "$name" >SHA384SUMS)
  done
  mkdir -p "$www/api/v1/repos/me/spidair"
  asset() { printf '{"tag_name":"v%s","draft":%s,"prerelease":%s,"assets":[{"name":"SHA384SUMS","browser_download_url":"http://x.test/s"},{"name":"spidair-%s-x86_64-pc-windows-gnu.zip","browser_download_url":"http://x.test/me/spidair/releases/download/v%s/spidair-%s-x86_64-pc-windows-gnu.zip"}]}' "$1" "$2" "$3" "$1" "$1" "$1"; }
  printf '[%s,%s,%s,%s]' "$(asset 0.2.11 false false)" "$(asset 0.10.0 true false)" "$(asset 0.2.13 false true)" "$(asset 0.2.12 false false)" \
    >"$www/api/v1/repos/me/spidair/releases"
  "$real_python" -u -m http.server 0 --bind 127.0.0.1 --directory "$(win "$www")" >"$work/server" 2>&1 &
  server=$!
  for _ in $(seq 100); do grep -qs 'port [0-9]' "$work/server" && break; sleep 0.1; done
  port=$(sed -n 's/.* port \([0-9]*\).*/\1/p' "$work/server" | head -1)
  net="$work/net-home"; mkdir -p "$net/.config/spidair/agent"
  printf '{"update":{"baseUrl":"http://127.0.0.1:%s","repo":"me/spidair","token":"tok-settings"}}' "$port" >"$net/.config/spidair/agent/settings.json"
  HOME="$net" bash "$install" >"$work/out" 2>&1 || fail "install from a server: $(cat "$work/out")"
  [ "$(points "$net/.local/lib/spidair/current")" = 0.2.12 ] || fail "the newest stable release is $(points "$net/.local/lib/spidair/current")"
  HOME="$net" bash "$install" --version 0.2.11 >"$work/out" 2>&1 || fail "a named release: $(cat "$work/out")"
  [ "$(points "$net/.local/lib/spidair/current")" = 0.2.11 ] || fail "the named release is $(points "$net/.local/lib/spidair/current")"
  if HOME="$net" bash "$install" --version 0.9.9 >"$work/out" 2>&1; then fail "a release that does not exist was installed"; fi
  grep -q "no stable release v0.9.9" "$work/out" || fail "a missing release says: $(cat "$work/out")"
  echo broken >>"$files/v0.2.12/$second"
  if HOME="$net" bash "$install" >"$work/out" 2>&1; then fail "an archive that does not match its sum was installed"; fi
  [ "$(points "$net/.local/lib/spidair/current")" = 0.2.11 ] || fail "a refused archive changed the install"
else
  echo "test_install_windows: no python for the test's server: the download is not tested" >&2
fi
echo "test_install_windows: ok"
