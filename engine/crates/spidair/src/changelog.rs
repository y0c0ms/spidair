//! `/changelog`: the changelog entries, as Pi's `handleChangelogCommand` shows them. Entries are parsed and their links
//! normalized as Pi's `utils/changelog.js` does; they show oldest first, the file lists them newest first.
//!
//! The file is Pi's `CHANGELOG.md`: `SPIDAIR_CHANGELOG` when set, else the copy in the checkout's
//! `node_modules/@earendil-works/pi-coding-agent/` (the engine has no installed Pi package). A missing or unreadable
//! file has no entries, and the notice says so, as Pi does.

use std::fmt::Write;
use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;
use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use tokio::sync::mpsc::UnboundedSender;

use crate::config::Env;

/// The env var that names the changelog file to show instead of the default.
pub(crate) const PATH_VAR: &str = "SPIDAIR_CHANGELOG";
/// Pi's notice when there is nothing to show.
const NO_ENTRIES: &str = "No changelog entries found.";
/// The viewer's title: Pi's "What's New" header, with the close key (the viewer is a read-only report).
const TITLE: &str = "What's New (esc to close)";
/// The default file, under the checkout: Pi's package copy of the changelog.
const DEFAULT_PATH: &str = "node_modules/@earendil-works/pi-coding-agent/CHANGELOG.md";
const GITHUB_REPO: &str = "earendil-works/pi";
/// Relative link targets resolve against the package's directory in the repository.
const LINK_BASE: &str = "packages/coding-agent";

/// One release's notes: its version and its markdown, from the `## ` heading to the next one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    /// Major, minor and patch numbers from the heading.
    pub(crate) version: (u64, u64, u64),
    /// The section's markdown, trimmed.
    pub(crate) content: String,
}

// The patterns are constants covered by the tests.
#[expect(clippy::expect_used, reason = "constant patterns covered by the tests")]
static HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"##\s+\[?(\d+)\.(\d+)\.(\d+)\]?").expect("heading pattern"));
#[expect(clippy::expect_used, reason = "constant patterns covered by the tests")]
static INLINE_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(!?\[[^\]\n]+\]\()([^\s)]+)((?:\s+[^)]*)?\))").expect("link pattern"));
#[expect(clippy::expect_used, reason = "constant patterns covered by the tests")]
static URL_SCHEME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[a-z][a-z0-9+.-]*:").expect("scheme pattern"));

/// Parses the entries of a changelog, in file order. A `## ` line without a version starts no entry.
pub(crate) fn parse_entries(text: &str) -> Vec<Entry> {
    /// A section being read: its version and its lines so far.
    type Section<'a> = ((u64, u64, u64), Vec<&'a str>);
    let mut entries = Vec::new();
    let mut current: Option<Section<'_>> = None;
    for line in text.split('\n') {
        if line.starts_with("## ") {
            if let Some((version, lines)) = current.take() {
                entries.push(entry(version, &lines));
            }
            current = version_heading(line).map(|version| (version, vec![line]));
        } else if let Some((_, lines)) = current.as_mut() {
            lines.push(line);
        }
    }
    if let Some((version, lines)) = current {
        entries.push(entry(version, &lines));
    }
    entries
}

fn entry(version: (u64, u64, u64), lines: &[&str]) -> Entry {
    Entry {
        version,
        content: lines.join("\n").trim().to_owned(),
    }
}

fn version_heading(line: &str) -> Option<(u64, u64, u64)> {
    let caps = HEADING.captures(line)?;
    let part = |i: usize| caps[i].parse::<u64>().ok();
    Some((part(1)?, part(2)?, part(3)?))
}

/// The entries' markdown as the viewer shows it: the links point at the release's tag, oldest entry first.
pub(crate) fn display_text(entries: &[Entry]) -> String {
    entries
        .iter()
        .rev()
        .map(|e| normalize_links(&e.content, e.version))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Rewrites the inline links of `markdown` so they point at the release `version`'s tag on GitHub.
pub(crate) fn normalize_links(markdown: &str, version: (u64, u64, u64)) -> String {
    let tag = format!("v{}.{}.{}", version.0, version.1, version.2);
    INLINE_LINK
        .replace_all(markdown, |caps: &regex::Captures<'_>| {
            format!("{}{}{}", &caps[1], link_target(&caps[2], &tag), &caps[3])
        })
        .into_owned()
}

fn link_target(target: &str, tag: &str) -> String {
    let repo = format!("https://github.com/{GITHUB_REPO}");
    let mut canonical = strip_legacy_repo(target);
    for route in ["blob", "tree"] {
        for branch in ["main", "master"] {
            let floating = format!("{repo}/{route}/{branch}/");
            if let Some(rest) = canonical.strip_prefix(&floating) {
                canonical = format!("{repo}/{route}/{tag}/{rest}");
            }
        }
    }
    if canonical.starts_with('#') || canonical.starts_with("//") || URL_SCHEME.is_match(&canonical) {
        return canonical;
    }
    // The local target without its fragment and query.
    let (before_hash, fragment) = match canonical.find('#') {
        Some(i) => (&canonical[..i], &canonical[i..]),
        None => (canonical.as_str(), ""),
    };
    let (path, query) = match before_hash.find('?') {
        Some(i) => (&before_hash[..i], &before_hash[i..]),
        None => (before_hash, ""),
    };
    if path.is_empty() {
        return canonical;
    }
    let Some(repo_path) = repository_path(path) else {
        return canonical;
    };
    let is_dir = path.ends_with('/') || !posix_basename(&repo_path).contains('.');
    let route = if is_dir { "tree" } else { "blob" };
    format!("{repo}/{route}/{tag}/{}{query}{fragment}", encode_uri(&repo_path))
}

/// `https://github.com/badlogic/pi-mono` and `earendil-works/pi-mono` become this repository (the path ends there).
fn strip_legacy_repo(target: &str) -> String {
    for old in ["badlogic", "earendil-works"] {
        let prefix = format!("https://github.com/{old}/pi-mono");
        if let Some(rest) = target
            .strip_prefix(&prefix)
            .filter(|rest| rest.is_empty() || rest.starts_with('/'))
        {
            return format!("https://github.com/{GITHUB_REPO}{rest}");
        }
    }
    target.to_owned()
}

/// The repository path of a local link, `None` when it leaves the repository.
fn repository_path(target: &str) -> Option<String> {
    let target = target.replace('\\', "/");
    let joined = match target.strip_prefix('/') {
        Some(rooted) => posix_normalize(rooted.trim_start_matches('/')),
        None => posix_normalize(&format!("{LINK_BASE}/{target}")),
    };
    (joined != "." && !joined.starts_with("../") && joined != "..").then_some(joined)
}

/// `path.posix.normalize` for relative paths: `.` and empty segments go, `..` climbs where it can, a trailing slash stays.
fn posix_normalize(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => match out.last() {
                Some(last) if *last != ".." => {
                    out.pop();
                }
                _ => out.push(".."),
            },
            other => out.push(other),
        }
    }
    if out.is_empty() {
        return ".".to_owned();
    }
    let joined = out.join("/");
    if path.ends_with('/') {
        format!("{joined}/")
    } else {
        joined
    }
}

fn posix_basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `encodeURI`: percent-encodes what a URI may not carry, keeping reserved characters and `#`.
fn encode_uri(text: &str) -> String {
    const KEPT: &str = ";,/?:@&=+$-_.!~*'()#";
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || KEPT.contains(c) {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for byte in c.encode_utf8(&mut buf).bytes() {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

/// The changelog file to show: `SPIDAIR_CHANGELOG`, else the checkout's copy of Pi's changelog.
pub(crate) fn path(env: &Env) -> PathBuf {
    match env.get(PATH_VAR) {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .join(DEFAULT_PATH),
    }
}

/// `/changelog`: the entries in a read-only report (Esc closes it). Nothing to show is a notice.
pub(crate) fn show(ui: &UnboundedSender<UiRequest>) {
    show_with(ui, &Env::process());
}

fn show_with(ui: &UnboundedSender<UiRequest>, env: &Env) {
    let text = std::fs::read_to_string(path(env)).unwrap_or_default();
    let entries = parse_entries(&text);
    if entries.is_empty() {
        return notify(ui, NO_ENTRIES, Level::Info);
    }
    let lines = display_text(&entries).lines().map(str::to_owned).collect();
    ui.send(UiRequest::Report {
        title: TITLE.into(),
        lines,
    })
    .ok();
}

fn notify(ui: &UnboundedSender<UiRequest>, text: &str, level: Level) {
    ui.send(UiRequest::Notify {
        text: text.into(),
        level,
    })
    .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "# Changelog\n\nintro\n\n## [1.2.0] - 2026-01-02\n\n- new [docs](docs/a.md) and [x](#frag)\n\n\
## Unreleased\n\nnot an entry\n\n## [1.1.0] - 2026-01-01\n\n- old [src](src/)\n";

    #[test]
    fn parses_versioned_sections_in_file_order() {
        let entries = parse_entries(SAMPLE);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].version, (1, 2, 0));
        assert!(entries[0].content.starts_with("## [1.2.0] - 2026-01-02"));
        assert!(entries[0].content.ends_with("[x](#frag)"));
        assert_eq!(entries[1].version, (1, 1, 0));
        assert_eq!(entries[1].content, "## [1.1.0] - 2026-01-01\n\n- old [src](src/)");
    }

    #[test]
    fn shows_oldest_first_with_links_on_the_tag() {
        let text = display_text(&parse_entries(SAMPLE));
        let old = text.find("## [1.1.0]").expect("old entry");
        let new = text.find("## [1.2.0]").expect("new entry");
        assert!(old < new, "{text}");
        assert!(text.contains("[src](https://github.com/earendil-works/pi/tree/v1.1.0/packages/coding-agent/src/)"));
        assert!(
            text.contains("[docs](https://github.com/earendil-works/pi/blob/v1.2.0/packages/coding-agent/docs/a.md)")
        );
        assert!(text.contains("[x](#frag)"), "same-page anchors stay");
    }

    #[test]
    fn links_keep_external_urls_and_move_floating_refs_to_the_tag() {
        let md = "[a](https://example.com/x) [b](https://github.com/earendil-works/pi/blob/main/README.md) \
[c](https://github.com/badlogic/pi-mono/issues/1) ![d](img/x.png?raw=1#top) [e](../../escape)";
        let out = normalize_links(md, (2, 0, 1));
        assert!(out.contains("[a](https://example.com/x)"), "{out}");
        assert!(
            out.contains("https://github.com/earendil-works/pi/blob/v2.0.1/README.md)"),
            "{out}"
        );
        assert!(out.contains("https://github.com/earendil-works/pi/issues/1)"), "{out}");
        assert!(
            out.contains(
                "![d](https://github.com/earendil-works/pi/blob/v2.0.1/packages/coding-agent/img/x.png?raw=1#top)"
            ),
            "{out}"
        );
        assert!(
            out.contains("[e](https://github.com/earendil-works/pi/tree/v2.0.1/escape)"),
            "{out}"
        );
        let out = normalize_links("[f](../../../../x.md)", (2, 0, 1));
        assert_eq!(out, "[f](../../../../x.md)", "a target leaving the repo is kept");
    }

    #[test]
    fn encodes_spaces_and_non_ascii_in_repo_paths() {
        assert_eq!(encode_uri("a b/é.md"), "a%20b/%C3%A9.md");
        assert_eq!(
            posix_normalize("packages/coding-agent/./x/../y//z"),
            "packages/coding-agent/y/z"
        );
        assert_eq!(posix_normalize("../../a"), "../../a");
        assert_eq!(
            posix_normalize("packages/coding-agent/src/"),
            "packages/coding-agent/src/"
        );
    }

    #[test]
    fn missing_file_has_no_entries_and_says_so() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = Env::fixed([(PATH_VAR, dir.path().join("nope.md").display().to_string())]);
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        show_with(&ui, &env);
        match rx.try_recv().expect("a notice") {
            UiRequest::Notify { text, level } => assert_eq!((text.as_str(), level), (NO_ENTRIES, Level::Info)),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn shows_the_entries_in_a_report_from_the_named_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("CHANGELOG.md");
        std::fs::write(&file, SAMPLE).expect("write");
        let env = Env::fixed([(PATH_VAR, file.display().to_string())]);
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        show_with(&ui, &env);
        match rx.try_recv().expect("a report") {
            UiRequest::Report { title, lines } => {
                assert_eq!(title, TITLE);
                assert_eq!(lines.first().map(String::as_str), Some("## [1.1.0] - 2026-01-01"));
                assert!(lines.iter().any(|l| l.starts_with("- new [docs]")));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn the_default_file_is_the_checkouts_package_copy() {
        let path = path(&Env::fixed::<&str, &str>([]));
        assert!(path.ends_with(DEFAULT_PATH), "{}", path.display());
    }
}
