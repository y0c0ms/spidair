//! The agent's `document` tool as a side view gets it (pdf-agent, 2026-12-30): what one call asks, and where its answer goes.
//! The tool parses the model's arguments into a [`DocRequest`]; the app hands the [`DocCall`] to the view that shows documents
//! ([`super::SideView::agent_call`]), which answers at once or when its helper has answered. One call may open, go, zoom and
//! mark: the steps run in that order.

use std::path::{Path, PathBuf};

use spidair_types::path;
use tokio::sync::oneshot;

use crate::panel::files::render::home_dir;

/// Where in the document a call goes: a page (from 0) or a text to find.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The page, from 0.
    Page(usize),
    /// A text on a page: found in the page's text lines, case, spacing, line breaks, hyphens and ligatures aside.
    Text(String),
}

/// A zoom the agent asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zoom {
    /// One level closer.
    In,
    /// One level further out.
    Out,
    /// The page fitted to the column (100 %).
    Width,
    /// The text found fills the column's width, as far as the levels go.
    Fit,
}

/// What the agent wants to read back, besides the answer of its steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
    /// The file, the page, the selected text.
    Screen,
    /// The agent's own highlights.
    Marks,
}

/// The steps of one call, all optional.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocRequest {
    /// Open this file (absolute) first.
    pub open: Option<PathBuf>,
    /// Go to this page or text.
    pub at: Option<Target>,
    /// The page (from 0) a text of `at` is looked for from; the page shown when `None`.
    pub from: Option<usize>,
    /// Zoom, after going.
    pub zoom: Option<Zoom>,
    /// Highlight the text of `at` as the agent's, with this note (empty: none).
    pub mark: Option<String>,
    /// The highlight's colour, `[r, g, b]`; the agent's own colour when `None`.
    pub colour: Option<[u8; 3]>,
    /// Remove the agent's highlights whose text holds this (`""`: all of them).
    pub unmark: Option<String>,
    /// Write a copy of the PDF with the marks beside it (the PDF itself is not changed).
    pub copy: bool,
    /// What to read back.
    pub read: Option<Read>,
    /// A change to a source file for the operator to accept or refuse; nothing else of the call is done then.
    pub propose: Option<Change>,
}

/// A proposed change of a LaTeX or Markdown source, or of a Word file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The source file, absolute.
    pub file: PathBuf,
    /// Its old and new text.
    pub proposal: crate::panel::edit::Proposal,
    /// The line (from 1) the old text starts on.
    pub line: u32,
    /// The file is a whole LaTeX document, not a part of one.
    pub whole: bool,
}

impl DocRequest {
    /// Whether the call brings the document's tab to the front (without the keys): it shows something there.
    #[must_use]
    pub fn shows(&self) -> bool {
        self.open.is_some() || self.at.is_some() || self.zoom.is_some() || self.mark.is_some()
    }
}

/// One call of the tool: the request and the answer the model reads.
#[derive(Debug)]
pub struct DocCall {
    /// What is asked.
    pub request: DocRequest,
    reply: oneshot::Sender<String>,
    /// What the app adds to the answer: why the tab did not come to the front.
    aside: Option<String>,
}

impl DocCall {
    /// The call `request`, answered on `reply`.
    #[must_use]
    pub fn new(request: DocRequest, reply: oneshot::Sender<String>) -> Self {
        let aside = None;
        Self { request, reply, aside }
    }

    /// Adds `aside` to the end of the answer.
    pub fn add_aside(&mut self, aside: String) {
        self.aside = Some(match self.aside.take() {
            Some(said) => format!("{said} · {aside}"),
            None => aside,
        });
    }

    /// Whether nobody waits for the answer any more (the operator stopped the call, or its time ran out): it does nothing.
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.reply.is_closed()
    }

    /// Answers the call with `text`, the tool's result. A tool that stopped waiting is not an error.
    pub fn answer(self, text: impl Into<String>) {
        let mut text = text.into();
        if let Some(aside) = self.aside {
            text = format!("{text} · {aside}");
        }
        let _ = self.reply.send(text);
    }
}

/// Whether `path` is a source written together: LaTeX or Markdown.
#[must_use]
pub fn is_source(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("tex") || e.eq_ignore_ascii_case("md"))
}

/// Whether `path` is a Word file: the PDF view draws it, and a proposal for it is a tracked change.
#[must_use]
pub fn is_word(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("docx"))
}

/// The file a typed or pasted path names: quotes around it are taken off, the rest is read as a file tool reads its path
/// (`~`, `file://`, a relative path from `cwd`).
#[must_use]
pub fn typed_path(input: &str, cwd: &Path) -> PathBuf {
    let text = input.trim();
    let text = ['"', '\''].iter().fold(text, |text, &q| {
        text.strip_prefix(q).and_then(|t| t.strip_suffix(q)).unwrap_or(text)
    });
    path::resolve(text, cwd, &home_dir().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pasted_path_loses_its_quotes_and_its_file_url_and_a_relative_one_starts_in_the_folder() {
        let cwd = Path::new("/work");
        let quoted = typed_path("  '/a/b c.pdf' ", cwd);
        assert_eq!(quoted, typed_path("/a/b c.pdf", cwd));
        assert_eq!(typed_path("\"/a/x.pdf\"", cwd), typed_path("/a/x.pdf", cwd));
        let url = typed_path("file:///a/b%20c.pdf", cwd);
        assert_eq!(url.file_name(), Some("b c.pdf".as_ref()));
        assert!(typed_path("docs/x.pdf", cwd).ends_with("work/docs/x.pdf"));
        let lone = typed_path("100%.pdf", cwd);
        assert!(lone.ends_with("work/100%.pdf"), "a lone % stays");
        // Windows reads `/a/` as the drive A:, so the whole paths are compared on Unix only.
        if cfg!(unix) {
            assert_eq!(quoted, PathBuf::from("/a/b c.pdf"));
            assert_eq!(url, PathBuf::from("/a/b c.pdf"));
            assert_eq!(typed_path("docs/x.pdf", cwd), PathBuf::from("/work/docs/x.pdf"));
            assert_eq!(lone, PathBuf::from("/work/100%.pdf"));
        }
        if let Some(home) = std::env::home_dir() {
            assert_eq!(typed_path("~/t.pdf", cwd), home.join("t.pdf"));
        }
    }

    #[test]
    fn a_call_answers_with_its_aside_and_knows_when_nobody_waits() {
        let (reply, mut answer) = oneshot::channel();
        let mut call = DocCall::new(DocRequest::default(), reply);
        assert!(!call.stopped());
        call.add_aside("not in front".into());
        call.answer("p1");
        assert_eq!(answer.try_recv().as_deref(), Ok("p1 · not in front"));
        let (reply, answer) = oneshot::channel();
        let call = DocCall::new(DocRequest::default(), reply);
        drop(answer);
        assert!(call.stopped());
    }

    #[test]
    fn a_windows_file_url_keeps_its_drive_letter() {
        let path = typed_path("file:///C:/My%20Docs/x.pdf", Path::new("/work"));
        // Off Windows a drive letter is a name like any other.
        let there = if cfg!(windows) {
            "C:/My Docs/x.pdf"
        } else {
            "/C:/My Docs/x.pdf"
        };
        assert_eq!(path, PathBuf::from(there));
    }

    #[test]
    fn a_call_that_shows_something_brings_the_tab_and_one_that_only_reads_or_unmarks_does_not() {
        let quiet = DocRequest {
            unmark: Some(String::new()),
            copy: true,
            read: Some(Read::Marks),
            ..DocRequest::default()
        };
        assert!(!quiet.shows());
        for shown in [
            DocRequest {
                open: Some("/a.pdf".into()),
                ..DocRequest::default()
            },
            DocRequest {
                at: Some(Target::Page(0)),
                ..DocRequest::default()
            },
            DocRequest {
                zoom: Some(Zoom::In),
                ..DocRequest::default()
            },
            DocRequest {
                mark: Some(String::new()),
                ..DocRequest::default()
            },
        ] {
            assert!(shown.shows(), "{shown:?}");
        }
    }

    #[test]
    fn latex_and_markdown_are_the_sources_written_together() {
        for (name, source) in [("a.tex", true), ("a.MD", true), ("a.docx", false), ("a", false)] {
            assert_eq!(is_source(Path::new(name)), source, "{name}");
        }
    }
}
