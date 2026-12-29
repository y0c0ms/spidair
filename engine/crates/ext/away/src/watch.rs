//! Port of `away/watch.ts`: the watchdog's reads of git and of the disk. Bounded as in the TypeScript: walk depth 4,
//! 5000 entries, a 10 s git timeout. A read that fails gives "no value" (`None`, or an empty list or string), so it
//! counts as no change. Read-only.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

/// A file found under a watched directory (`WatchFile`). `mtime` is epoch milliseconds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WatchFile {
    pub(crate) path: PathBuf,
    pub(crate) name: String,
    pub(crate) mtime: f64,
}

const WALK_MAX_DEPTH: u32 = 4;
const WALK_MAX_ENTRIES: u32 = 5000;
const GIT_TIMEOUT: Duration = Duration::from_secs(10);

/// `gitHeads`: the sorted object ids of a repo's branch heads, joined with `,`. `None` when the path is not a readable
/// repo, or git fails or times out.
pub(crate) fn git_heads(repo: &str) -> Option<String> {
    let mut child = Command::new("git")
        .args(["-C", repo, "for-each-ref", "--format=%(objectname)", "refs/heads"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // The output is read on its own thread, so a large listing cannot fill the pipe and stall the wait below.
    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().ok()? {
            break status;
        }
        if started.elapsed() >= GIT_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let bytes = reader.join().ok()?.ok()?;
    if !status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut ids: Vec<&str> = text.split('\n').filter(|l| !l.is_empty()).collect();
    ids.sort_unstable();
    Some(ids.join(","))
}

/// `files`: the files under `root` (up to `WALK_MAX_DEPTH` levels), filtered by name when `keep` is given.
pub(crate) fn files(root: &Path, keep: Option<fn(&str) -> bool>) -> Vec<WatchFile> {
    let mut out = Vec::new();
    let mut visited = 0;
    walk(root, 0, keep, &mut visited, &mut out);
    out
}

fn walk(dir: &Path, depth: u32, keep: Option<fn(&str) -> bool>, visited: &mut u32, out: &mut Vec<WatchFile>) {
    if depth > WALK_MAX_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        *visited += 1;
        if *visited > WALK_MAX_ENTRIES {
            return;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        // The entry type is taken without following links, like a Dirent.
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            walk(&path, depth + 1, keep, visited, out);
        } else if kind.is_file() && keep.is_none_or(|k| k(&name)) {
            // A file that vanishes during the walk is no signal.
            if let Some(mtime) = mtime_ms(&path) {
                out.push(WatchFile { path, name, mtime });
            }
        }
    }
}

fn mtime_ms(path: &Path) -> Option<f64> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    modified
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs_f64() * 1000.0)
}

/// `tail`: the last `bytes` of a file as text, or "" when it cannot be read. From the middle of a file the first
/// (cut) line is dropped.
pub(crate) fn tail(path: &Path, bytes: u64) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let Ok(size) = file.metadata().map(|m| m.len()) else {
        return String::new();
    };
    let start = size.saturating_sub(bytes);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if (&mut file).take(size - start).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    if start == 0 {
        return text;
    }
    match text.find('\n') {
        Some(at) => text[at + 1..].to_string(),
        None => text,
    }
}

#[cfg(test)]
mod tests;
