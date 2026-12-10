//! `test.unfiltered-suite`: a child agent may not start a whole test suite (`npm test`, `vitest`, `jest`, `cargo test`,
//! `pytest`, `go test ./...`) with no file, package, name or pattern. Port of the Node `test-scope-guard` extension.

use super::{Cmd, strs};

/// (runner words, a flag that narrows the run to some tests). Longer runner words come first: the first runner that
/// matches is the one whose flags count.
#[rustfmt::skip]
const RUNS: &[(&str, &str)] = &[
    ("npm run test", "-t"), ("npm run test", "--testNamePattern"),
    ("npm test", "-t"), ("npm test", "--testNamePattern"),
    ("npm t", "-t"), ("npm t", "--testNamePattern"),
    ("vitest run", "-t"), ("vitest run", "--testNamePattern"), ("vitest run", "--changed"), ("vitest run", "--related"),
    ("vitest", "-t"), ("vitest", "--testNamePattern"), ("vitest", "--changed"), ("vitest", "--related"),
    ("jest", "-t"), ("jest", "--testNamePattern"), ("jest", "--testPathPattern"), ("jest", "-o"), ("jest", "--changedSince"),
    ("pytest", "-k"), ("pytest", "-m"), ("pytest", "--lf"), ("pytest", "--last-failed"),
    ("py.test", "-k"), ("py.test", "-m"), ("py.test", "--lf"), ("py.test", "--last-failed"),
    ("cargo test", "--test"), ("cargo test", "--bin"), ("cargo test", "--example"),
    ("cargo t", "--test"), ("cargo t", "--bin"), ("cargo t", "--example"),
    ("go test", "-run"),
];

/// Options that take their value in the next word (the value is not a file, name or pattern).
#[rustfmt::skip]
const VALUE: &[&str] = &[
    "-c", "--config", "-p", "--package", "-w", "--project", "--reporter", "--root", "--dir", "--maxWorkers", "--rootDir",
    "--features", "-F", "--target", "-j", "--profile", "--exclude", "--color", "-Z", "-C", "--test-threads", "--format",
    "--target-dir", "-o", "-n", "--ignore", "--maxfail", "-W", "-tags", "-timeout", "-count", "-parallel", "-skip",
];

/// True when `cmd` runs a whole suite: a runner with no narrowing flag and no file, name or pattern after it.
pub(super) fn unfiltered(cmd: &Cmd<'_>) -> bool {
    let words = run_words(cmd);
    let Some(key) = RUNS.iter().map(|r| r.0).find(|k| starts(&words, k)) else {
        return false;
    };
    let go = words[0] == "go";
    // A bare runner runs every test; a bare `go test` runs only the package in the directory.
    let mut whole = !go;
    let mut it = words[key.split(' ').count()..].iter();
    while let Some(w) = it.next() {
        let narrows = |f: &str| *w == f || w.strip_prefix(f).is_some_and(|s| s.starts_with('='));
        if RUNS.iter().any(|(k, f)| *k == key && narrows(f)) {
            return false;
        }
        if go && w.ends_with("...") {
            whole = true;
        } else if VALUE.contains(w) {
            it.next();
        } else if !w.starts_with('-') {
            return false;
        }
    }
    whole
}

/// The words of a run, program first: `npx -y vitest run x` is `vitest run x`; `pnpm exec`, `uv run`, `python -m` are
/// looked through, and a program path is cut to its file name.
fn run_words<'a>(cmd: &Cmd<'a>) -> Vec<&'a str> {
    let args: Vec<&'a str> = strs(cmd.args).collect();
    let skip = match cmd.head {
        "npx" | "bunx" | "pnpx" => args.iter().take_while(|a| a.starts_with('-')).count(),
        "pnpm" | "uv" | "poetry" | "python" | "python3" if matches!(args.first(), Some(&("exec" | "run" | "-m"))) => 1,
        _ => return std::iter::once(cmd.head).chain(args).collect(),
    };
    args.get(skip..)
        .unwrap_or_default()
        .iter()
        .map(|w| w.rsplit(['/', '\\']).next().unwrap_or(w))
        .collect()
}

/// True when the words start with `key` (words separated by spaces).
fn starts(words: &[&str], key: &str) -> bool {
    let k: Vec<&str> = key.split(' ').collect();
    words.len() >= k.len() && words[..k.len()] == k[..]
}
