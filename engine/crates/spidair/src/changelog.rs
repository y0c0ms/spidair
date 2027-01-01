//! `/changelog`: what changed in the engine, newest first, from `engine/CHANGELOG.md`.
//!
//! The file is built into the binary, so an installed release shows its own notes; `SPIDAIR_CHANGELOG` names another
//! one. An entry is a `## ` section whose heading starts with a date or a version number; what stands before the first
//! one (the rules for writing the file) is not shown. A missing or unreadable file has no entries, and the notice says so.

use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use tokio::sync::mpsc::UnboundedSender;

use crate::config::Env;

/// The env var that names a changelog file to show instead of the built-in one.
pub(crate) const PATH_VAR: &str = "SPIDAIR_CHANGELOG";
/// The engine's changelog, as it was when this binary was built.
const BUILT_IN: &str = include_str!("../../../CHANGELOG.md");
/// The notice when there is nothing to show.
const NO_ENTRIES: &str = "No changelog entries found.";
/// The viewer's title, with the close key (the viewer is a read-only report).
const TITLE: &str = "What's New (esc to close)";

/// The sections of a changelog, in file order, each from its `## ` heading to the next `## ` line.
pub(crate) fn parse_entries(text: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in text.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            entries.extend(current.take().map(|lines| lines.join("\n").trim().to_owned()));
            let dated = heading
                .trim_start_matches('[')
                .starts_with(|c: char| c.is_ascii_digit());
            current = dated.then(|| vec![line]);
        } else if let Some(lines) = current.as_mut() {
            lines.push(line);
        }
    }
    entries.extend(current.map(|lines| lines.join("\n").trim().to_owned()));
    entries
}

/// The text to show: the file `SPIDAIR_CHANGELOG` names (empty when it cannot be read), else the built-in one.
fn text(env: &Env) -> String {
    match env.get(PATH_VAR) {
        Some(path) => std::fs::read_to_string(path).unwrap_or_default(),
        None => BUILT_IN.to_owned(),
    }
}

/// `/changelog`: the entries in a read-only report (Esc closes it). Nothing to show is a notice.
pub(crate) fn show(ui: &UnboundedSender<UiRequest>) {
    show_with(ui, &Env::process());
}

fn show_with(ui: &UnboundedSender<UiRequest>, env: &Env) {
    let entries = parse_entries(&text(env));
    if entries.is_empty() {
        return notify(ui, NO_ENTRIES, Level::Info);
    }
    let lines = entries.join("\n\n").lines().map(str::to_owned).collect();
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

    const SAMPLE: &str = "# Changelog\n\nintro\n\n## 2026-01-02\n\n- new\n\n## Unreleased\n\nnot an entry\n\n\
## [1.1.0] - 2026-01-01\n\n- old\n";

    #[test]
    fn parses_dated_and_versioned_sections_in_file_order() {
        assert_eq!(
            parse_entries(SAMPLE),
            ["## 2026-01-02\n\n- new", "## [1.1.0] - 2026-01-01\n\n- old"]
        );
    }

    fn shown(env: &Env) -> UiRequest {
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        show_with(&ui, env);
        rx.try_recv().expect("a request")
    }

    #[test]
    fn missing_file_has_no_entries_and_says_so() {
        let dir = tempfile::tempdir().expect("tempdir");
        match shown(&Env::fixed([(
            PATH_VAR,
            dir.path().join("nope.md").display().to_string(),
        )])) {
            UiRequest::Notify { text, level } => assert_eq!((text.as_str(), level), (NO_ENTRIES, Level::Info)),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn shows_the_entries_in_a_report_from_the_named_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("CHANGELOG.md");
        std::fs::write(&file, SAMPLE).expect("write");
        match shown(&Env::fixed([(PATH_VAR, file.display().to_string())])) {
            UiRequest::Report { title, lines } => {
                assert_eq!(title, TITLE);
                assert_eq!(lines.first().map(String::as_str), Some("## 2026-01-02"));
                assert!(lines.iter().any(|l| l == "- old"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Without the variable the engine's own notes show, newest day first, with no package installed.
    #[test]
    fn the_default_is_the_engines_own_changelog() {
        match shown(&Env::fixed::<&str, &str>([])) {
            UiRequest::Report { lines, .. } => {
                assert!(
                    lines.first().is_some_and(|l| l.starts_with("## 2")),
                    "{:?}",
                    lines.first()
                );
                assert!(
                    lines.iter().any(|l| l == "## 2026-12-03" || l == "## 2026-12-25"),
                    "a day of the file"
                );
                assert!(
                    !lines.iter().any(|l| l.contains("Every merge to `main`")),
                    "the writing rules"
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
