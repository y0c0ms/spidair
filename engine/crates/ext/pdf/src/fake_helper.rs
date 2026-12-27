//! A helper for the tests that records what it is asked: `testdata/fake-helper.sh`, run through a link in a test's folder.
//! The script is a file of the repository and is never written by a test, so starting it cannot fail as a busy text file.

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

/// A link to the script in `dir`.
pub(crate) fn link_in(dir: &Path) -> PathBuf {
    let link = dir.join("helper");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/fake-helper.sh");
    std::os::unix::fs::symlink(script, &link).expect("linked");
    link
}

/// How often the helper at `link` was started.
pub(crate) fn starts(link: &Path) -> usize {
    lines(link, "starts").len()
}

/// The request lines the helper at `link` got, once there is one that holds `part`.
pub(crate) fn requests_with(link: &Path, part: &str) -> Vec<String> {
    let start = Instant::now();
    loop {
        let lines = lines(link, "requests");
        if lines.iter().any(|line| line.contains(part)) {
            return lines;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "no {part:?} in {lines:?}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn lines(link: &Path, kind: &str) -> Vec<String> {
    let mut path = link.as_os_str().to_owned();
    path.push(format!(".{kind}"));
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}
