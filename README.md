# spidair

A terminal coding agent, written in Rust (`engine/`). Linux x86_64 (glibc 2.35 or newer) and Windows x86_64.

## Install

No script, no admin rights, no Developer Mode. This is also the way for a PC that blocks install scripts.

1. From the [releases](https://github.com/y0c0ms/spidair/releases), download the archive for your system and `SHA384SUMS`.
   - Windows: `spidair-<version>-x86_64-pc-windows-gnu.zip`
   - Linux: `spidair-<version>-x86_64-unknown-linux-gnu.tar.gz`
2. Compare the archive with its line in `SHA384SUMS`.
   - Windows (PowerShell): `Get-FileHash -Algorithm SHA384 <the zip>`
   - Linux: `sha384sum <the archive>`
3. Unpack the whole archive into a new folder and open a terminal in that folder.
4. Install:
   - Windows: `.\spidair.exe install`
   - Linux: `./spidair install`

The command copies the programs to `.local/lib/spidair` in your user folder and makes the `spidair` command in
`.local/bin`. If that folder is not on your PATH yet, it says how to add it. The unpacked folder can be deleted afterwards.

**spidair was copied by hand before?** Do the same. The old program is kept as `spidair.exe.old` (Linux: `spidair.old`), and
your settings, keys and sessions stay as they are.

Releases up to 0.2.12 have no `install` command.

### With a script

`engine/tools/install.sh` downloads the newest release, compares it with `SHA384SUMS` and installs it (Linux, or Git Bash on
Windows).

## Update and go back

```sh
spidair update              # the newest release; its signature is checked before anything is installed
spidair update --rollback   # the version before
```

## Build

```sh
cd engine && cargo build --release -p spidair --features gemini
```
