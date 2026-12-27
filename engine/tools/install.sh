#!/usr/bin/env bash
# Install the spidair Rust engine as a **release install**: the layout `spidair update` maintains, created here once so
# there is a managed binary to update from. No toolchain is needed.
#
#   engine/tools/install.sh                     # the newest stable release of y0c0ms/spidair on GitHub
#   engine/tools/install.sh --version 0.1.1     # one release
#   engine/tools/install.sh --from dist/spidair-0.1.1-x86_64-unknown-linux-gnu.tar.gz
#   engine/tools/install.sh --from target/release          # a build's binary (a directory or the file)
#
# Layout (docs/engine/UPDATE.md):
#   ~/.local/lib/spidair/versions/<version>/spidair   the real binaries (a dev build: versions/<version>-<commit>/)
#   ~/.local/lib/spidair/versions/<version>/spidair-pdf the PDF helper, when the archive or build directory has one
#   ~/.local/lib/spidair/versions/<version>/spidair-voice-io the voice helper, when the archive or build directory has one
#   ~/.local/lib/spidair/current -> versions/<version> the active one (swapped by rename)
#   ~/.local/lib/spidair/previous -> versions/<version> the rollback target, kept for `spidair update --rollback`
#   ~/.local/bin/spidair -> ../lib/spidair/current/spidair
#
# On Windows (Git Bash) the links are directory junctions (`New-Item -ItemType Junction`, which needs neither Developer
# Mode nor admin, where a directory symlink does), and the launchers are `.cmd` shims (`spidair.cmd`)
# that run `current\spidair.exe`; the archive is the zip, and the binaries are `spidair.exe`, `spidair-pdf.exe` and
# `spidair-voice-io.exe`. No Python is needed there: PowerShell, which every Windows has, reads the settings, the release
# list, the zip and the junctions (`python3` on a Windows without Python is a stub that opens the Microsoft Store).
#
# A dev build (its `--version` says `(dev, <commit>, built <date>)`) is named `<version>-<commit>`, so a later dev build
# of the same version does not overwrite it. The prune keeps the newest versions by modification time, plus whatever
# `current` and `previous` point to, plus every version a running process executes from (Linux: `/proc/<pid>/exe`; a
# binary replaced while it ran counts too). Without /proc nothing is pruned.
#
# Verification: a download is checked against SHA384SUMS from the same server (sha384sum). The ML-DSA-65 signature over
# SHA384SUMS is verified by the engine (`spidair update` and every later install), which has the release public key
# compiled in; this script cannot check it, so a bootstrap trusts the server it reads (GitHub over TLS, or the Forgejo named by SPIDAIR_UPDATE_URL).
# The private repository needs a token: SPIDAIR_UPDATE_TOKEN, or `update.token` in the engine's settings.json.
set -euo pipefail

BASE_URL=${SPIDAIR_UPDATE_URL:-}   # empty: the settings' server, else GitHub (below)
REPO=${SPIDAIR_UPDATE_REPO:-}
VERSION=
FROM=
PRUNE=1
KEEP=3

usage() { sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; }
die() { echo "install.sh: $*" >&2; exit 1; }

while [ $# -gt 0 ]; do
  case "$1" in
    --from) FROM=${2:?--from needs a path}; shift 2 ;;
    --version) VERSION=${2:?--version needs a version}; shift 2 ;;
    --base-url) BASE_URL=${2:?--base-url needs a URL}; shift 2 ;;
    --no-prune) PRUNE=0; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument $1 (--from, --version, --base-url, --no-prune)" ;;
  esac
done

home=${HOME:?HOME is not set}
lib="$home/.local/lib/spidair"
bin="$home/.local/bin"
mkdir -p "$lib/versions" "$bin"

is_windows() { case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) return 0 ;; *) return 1 ;; esac; }
if is_windows; then
  binary=spidair.exe; helper=spidair-pdf.exe; voice_helper=spidair-voice-io.exe; archive_suffix=.zip
else
  binary=spidair; helper=spidair-pdf; voice_helper=spidair-voice-io; archive_suffix=.tar.gz
fi

# Windows helpers: PowerShell does the link work (`cmd`'s quoting of a path with spaces does not survive Git Bash).
# A path is given to it in single quotes, so a quote in it (a user called O'Brien) is doubled.
winpath() { cygpath -w "$1" | sed "s/'/''/g"; }
# ps_out <command>: what it prints, as UTF-8 and without the CR of every line. The first error ends it, with exit code 1.
ps_out() {
  powershell.exe -NoProfile -NonInteractive -Command "\$ErrorActionPreference = 'Stop'; \$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding \$false
$1" | tr -d '\r'
}
ps_run() { ps_out "$1" >/dev/null; }
# link_dir <target> <link>: a directory link. <target> is relative to the link's directory, as `ln -s` takes it.
link_dir() {
  if is_windows; then
    ps_run "New-Item -ItemType Junction -Path '$(winpath "$2")' -Target '$(winpath "$(dirname "$2")/$1")' | Out-Null" \
      || die "cannot make the junction $2"
  else
    ln -s "$1" "$2"
  fi
}
# unlink_dir <link>: removes a directory link and not what it points to (a junction, by .NET's non-recursive delete).
unlink_dir() {
  if is_windows; then ps_run "[System.IO.Directory]::Delete('$(winpath "$1")')" 2>/dev/null || true; fi
}
# replace_link <target> <link>: points <link> at <target> through a temporary link renamed over it. Windows cannot rename
# over a junction, so the old one is removed first: a crash between the two leaves no `current` until this script runs
# again (it points `current` at the version it installs).
replace_link() {
  local tmp="$2.tmp.$$"
  link_dir "$1" "$tmp"
  if is_windows; then unlink_dir "$2"; fi
  mv -T "$tmp" "$2"
}
# link_version <link>: the version folder a link names, nothing when it is not a link.
link_version() {
  if is_windows; then
    # Git Bash's readlink does not read every junction; PowerShell does.
    ps_out "\$link = Get-Item -LiteralPath '$(winpath "$1")' -Force -ErrorAction SilentlyContinue
if (\$link -and \$link.LinkType) { Split-Path -Leaf @(\$link.Target)[0] }
exit 0"
  else
    readlink "$1" 2>/dev/null | sed 's#^versions/##' || true
  fi
}
# write_shim <name> <command line>: the Windows launcher `<bin>/<name>.cmd` (CRLF, as cmd reads it).
write_shim() { printf '@echo off\r\n%s %%*\r\n' "$2" > "$bin/$1.cmd"; }

# The server, the repository and the token belong together (`update` in the engine's settings.json), as in the engine's own updater. The
# settings' token goes to the settings' server only: with another one (SPIDAIR_UPDATE_URL, --base-url) the settings are not used. The
# environment's token is for the server in use. A token is never printed, and never an argument of a program: any local user can read those.
token=${SPIDAIR_UPDATE_TOKEN:-}
set_url='' set_repo='' set_token=''
# read_update_settings <settings.json>: the server, the repository and the token, one per line, empty when not set.
read_update_settings() {
  if is_windows; then
    ps_out "try { \$block = (Get-Content -Raw -Encoding UTF8 -LiteralPath '$(winpath "$1")' | ConvertFrom-Json).update } catch { \$block = \$null }
foreach (\$key in 'baseUrl', 'repo', 'token') {
  \$value = if (\$block) { \$block.\$key } else { \$null }
  if (\$value -is [string]) { \$value.Trim() -replace '\n', '' } else { '' }
}"
    return
  fi
  python3 - "$1" <<'PY'
import json, sys
try:
    block = dict(json.load(open(sys.argv[1])).get("update") or {})
except Exception:
    block = {}
for key in ("baseUrl", "repo", "token"):
    value = block.get(key)
    print(value.strip().replace("\n", "") if isinstance(value, str) else "")
PY
}
if [ -f "$home/.config/spidair/agent/settings.json" ]; then
  { IFS= read -r set_url; IFS= read -r set_repo; IFS= read -r set_token; } \
    < <(read_update_settings "$home/.config/spidair/agent/settings.json") || true
fi
set_url=${set_url:-https://github.com}
BASE_URL=${BASE_URL:-$set_url}; BASE_URL=${BASE_URL%/}
if [ "$BASE_URL" = "${set_url%/}" ]; then
  REPO=${REPO:-$set_repo}; token=${token:-$set_token}
fi
REPO=${REPO:-y0c0ms/spidair}

# What an install that stops half way leaves behind is removed.
work='' staging=''
trap 'rm -rf ${work:+"$work"} ${staging:+"$staging"}' EXIT

# place <archive-or-binary> <version>: stage, preflight, place, swap. The archive is already verified. An empty version takes the one the
# binary reports.
place() {
  local source=$1 version=$2 line reported dirname commit
  staging="$lib/versions/.install-${version:-new}.$$"
  rm -rf "$staging"; mkdir -p "$staging"
  case "$source" in
    *.tar.gz) tar -xzf "$source" -C "$staging" ;;
    *.zip)
      if is_windows; then
        ps_run "Add-Type -AssemblyName System.IO.Compression.FileSystem
[System.IO.Compression.ZipFile]::ExtractToDirectory('$(winpath "$source")', '$(winpath "$staging")')" || die "cannot unpack $source"
      else
        python3 -m zipfile -e "$source" "$staging"
      fi ;;
    *) cp "$source" "$staging/$binary"
       # A build's directory holds the PDF and voice helpers beside the binary (cargo build -p spidair-pdf
       # -p spidair-voice-io): they go along.
       if [ -f "$(dirname "$source")/$helper" ]; then cp "$(dirname "$source")/$helper" "$staging/$helper"; fi
       if [ -f "$(dirname "$source")/$voice_helper" ]; then cp "$(dirname "$source")/$voice_helper" "$staging/$voice_helper"; fi ;;
  esac
  # The archive holds the binary at its root (release.yml builds it so); a directory build is found too.
  local candidate
  candidate=$(find "$staging" -type f -name "$binary" -perm -u+x | head -1)
  [ -n "$candidate" ] || candidate=$(find "$staging" -type f -name "$binary" | head -1)
  [ -n "$candidate" ] || die "the archive has no spidair binary"
  chmod 755 "$candidate"
  line=$("$candidate" --version 2>/dev/null | awk 'NR==1') || die "the new binary does not run"
  reported=$(printf '%s\n' "$line" | awk '{print $2}')
  version=${version:-$reported}
  # It names a folder, so it has to be a version.
  [[ "$reported" =~ ^[0-9][0-9A-Za-z.+-]*$ ]] || die "the new binary reports no version: $line"
  [ "$reported" = "$version" ] || die "the archive reports spidair $reported, expected $version"
  dirname=$version
  commit=$(printf '%s\n' "$line" | sed -n 's/^spidair [^ ]* (dev, \([^,+ )]*\).*/\1/p')
  [ -z "$commit" ] || dirname="$version-$commit"
  local target="$lib/versions/$dirname"
  if [ -e "$target" ]; then
    # Replacing an installed version (a repair): it must not be the one running.
    rm -rf "$target"
  fi
  mv "$staging" "$target"; staging=''
  local old
  old=$(link_version "$lib/current")
  replace_link "versions/$dirname" "$lib/current"
  if [ -n "$old" ] && [ "$old" != "$dirname" ] && [ -d "$lib/versions/$old" ]; then
    replace_link "versions/$old" "$lib/previous"
  fi
  if is_windows; then
    write_shim spidair "\"%~dp0..\\lib\\spidair\\current\\$binary\""
  else
    ln -sfn ../lib/spidair/current/spidair "$bin/spidair"
  fi
  if [ "$old" = "$dirname" ]; then
    echo "reinstalled spidair $dirname"
  else
    echo "installed spidair $dirname (previous: ${old:-none})"
  fi
  echo "  $lib/versions/$dirname/$binary"
  if [ -f "$lib/versions/$dirname/$helper" ]; then echo "  $lib/versions/$dirname/$helper"; fi
  if [ -f "$lib/versions/$dirname/$voice_helper" ]; then echo "  $lib/versions/$dirname/$voice_helper"; fi
  echo "  $bin/spidair -> current"
  case ":$PATH:" in
    *":$bin:"*) ;;
    *) echo "note: $bin is not on PATH; add it to use \`spidair\`" ;;
  esac
}

prune() {
  [ "$PRUNE" = 1 ] || return 0
  # Windows has no /proc to tell which versions are running (and refuses to delete a running one): `spidair update` prunes.
  if is_windows; then return 0; fi
  # The newest $KEEP version folders by modification time (a numeric or a hash-named dev folder alike), plus whatever
  # `current` and `previous` point to, plus the folders a running process executes from: a running spidair whose folder
  # was pruned cannot start its subagents (its own path is then `... (deleted)`, 2026-12-12). A `.install-*` staging
  # folder is not a version. A folder that cannot be removed is kept, not an error.
  python3 - "$lib" "$KEEP" <<'PY'
import os, shutil, sys
lib, keep = sys.argv[1], int(sys.argv[2])
versions = os.path.join(lib, "versions")
DELETED = " (deleted)"

def running_names():
    # The version folders the running executables are in (the kernel's " (deleted)" suffix is not part of a path).
    # None without /proc: nothing is known about the running processes.
    if not os.path.isdir("/proc/self"):
        return None
    bases = {versions, os.path.realpath(versions)}
    names = set()
    for pid in os.listdir("/proc"):
        if not pid.isdigit():
            continue
        try:
            exe = os.readlink(os.path.join("/proc", pid, "exe"))
        except OSError:
            continue  # gone, a kernel thread, or another user's process
        if exe.endswith(DELETED):
            exe = exe[:-len(DELETED)]
        for base in bases:
            if exe.startswith(base + os.sep):
                names.add(exe[len(base) + 1:].split(os.sep)[0])
    return names

in_use = running_names()
if in_use is None:
    print("note: prune skipped: no /proc to tell which versions are running", file=sys.stderr)
    sys.exit(0)
linked = {os.path.basename(os.path.realpath(os.path.join(lib, link))) for link in ("current", "previous")}
names = [n for n in os.listdir(versions) if not n.startswith(".") and os.path.isdir(os.path.join(versions, n))]
names.sort(key=lambda n: os.stat(os.path.join(versions, n)).st_mtime, reverse=True)
kept = set(names[:keep]) | linked | in_use
for name in names:
    if name in kept:
        continue
    print("removing old version " + name, file=sys.stderr)
    try:
        shutil.rmtree(os.path.join(versions, name))
    except OSError as error:
        print("kept version " + name + ": " + str(error), file=sys.stderr)
PY
}

# The newest stable release (or the named one) of the list <file>: prints "<version> <asset name> <asset path>".
pick_release() {
  if is_windows; then
    ps_out "\$suffix = '$archive_suffix'; \$wanted = '${VERSION#v}'
\$stable = @((Get-Content -Raw -Encoding UTF8 -LiteralPath '$(winpath "$1")' | ConvertFrom-Json) | ForEach-Object { \$_ } |
  Where-Object { -not \$_.draft -and -not \$_.prerelease -and \$_.tag_name -match '^v?\d+(\.\d+){1,3}\$' } |
  Sort-Object { [version](\$_.tag_name -replace '^v', '') } -Descending)
if (-not \$stable) { [Console]::Error.WriteLine('no stable release'); exit 1 }
\$release = \$stable[0]
if (\$wanted) {
  \$release = \$stable | Where-Object { (\$_.tag_name -replace '^v', '') -eq \$wanted } | Select-Object -First 1
  if (-not \$release) { [Console]::Error.WriteLine('no stable release v' + \$wanted); exit 1 }
}
\$version = \$release.tag_name -replace '^v', ''
\$asset = \$release.assets | Where-Object { \$_.name.StartsWith('spidair-' + \$version + '-') -and \$_.name.EndsWith(\$suffix) } | Select-Object -First 1
if (-not \$asset) { [Console]::Error.WriteLine('release v' + \$version + ' has no spidair-' + \$version + '-*' + \$suffix); exit 1 }
\$version + ' ' + \$asset.name + ' ' + ([uri]\$asset.browser_download_url).AbsolutePath"
    return
  fi
  python3 - "$REPO" "$VERSION" "$archive_suffix" "$1" <<'PY'
import json, sys
repo, wanted, suffix, listing = sys.argv[1:5]
releases = json.load(open(listing, encoding="utf-8"))
def version_of(release):
    tag = (release.get("tag_name") or "").removeprefix("v")
    try:
        return tuple(int(part) for part in tag.split("."))
    except ValueError:
        return None
stable = [r for r in releases if not r.get("draft") and not r.get("prerelease") and version_of(r)]
if not stable:
    sys.exit("no stable release in " + repo)
release = max(stable, key=version_of)
if wanted:
    wanted_key = tuple(int(part) for part in wanted.removeprefix("v").split("."))
    matches = [r for r in stable if version_of(r) == wanted_key]
    if not matches:
        sys.exit("no stable release v" + wanted)
    release = matches[0]
version = release["tag_name"].removeprefix("v")
assets = {asset["name"]: asset for asset in release.get("assets") or []}
name = next((n for n in assets if n.startswith(f"spidair-{version}-") and n.endswith(suffix)), None)
if not name:
    sys.exit(f"release v{version} has no spidair-{version}-*{suffix}")
# The API answers with the instance's ROOT_URL host; the caller asked this base URL, so only the path is used.
path = assets[name]["browser_download_url"].split("://", 1)[-1]
path = "/" + path.split("/", 1)[1] if "/" in path else path
print(version, name, path)
PY
}

if [ -n "$FROM" ]; then
  # A directory is the binary it holds: `--from dist` and `--from target/release`.
  [ -d "$FROM" ] && FROM="$FROM/$binary"
  [ -f "$FROM" ] || die "no such file: $FROM"
  place "$FROM" "$VERSION"
  prune
  exit 0
fi

work=$(mktemp -d)
# -L: GitHub answers a release download with a redirect to its asset host (without it the file is empty).
fetch() {  # <url> <file>; the token's header comes on stdin
  if [ -n "$token" ]; then curl -fsSL --proto '=http,https' -H @- -o "$2" "$1" <<<"Authorization: token $token"
  else curl -fsSL --proto '=http,https' -o "$2" "$1"; fi
}
if [ "$BASE_URL" = https://github.com ]; then listing="https://api.github.com/repos/$REPO/releases?per_page=50"
else listing="$BASE_URL/api/v1/repos/$REPO/releases?limit=50"; fi
fetch "$listing" "$work/releases.json" || die "the releases of $REPO cannot be read from $BASE_URL"
release=$(pick_release "$work/releases.json") || die "no release was found at $BASE_URL ($REPO)"
read -r version asset path <<<"$release"
echo "downloading spidair $version from $BASE_URL"
fetch "$BASE_URL$path" "$work/$asset"
fetch "$BASE_URL$(dirname "$path")/SHA384SUMS" "$work/SHA384SUMS"
( cd "$work" && grep "  $asset\$" SHA384SUMS | sha384sum -c - ) || die "the archive does not match SHA384SUMS"
place "$work/$asset" "$version"
prune
