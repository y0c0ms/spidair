//! The edit pane's words: the title row (the path and the chips, the counts, the reload age), the foot's line, and the
//! line and scroll numbers the foot and the scroll show. Nothing here reads or writes; it reads the pane's state.

use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::Stage;
use super::{EditView, Mode, SAVED_SHOW};
use crate::editor::Area;
use crate::panel::changes_local::real_path;
use crate::theme::Token;

impl EditView {
    /// The path as the title shows it: relative to the repository when it is inside it, else absolute. The note's own
    /// title while the pane shows a note. The app's confirm dialog names the file with it.
    pub fn title_text(&self) -> String {
        self.title_path()
    }

    /// The path as the title shows it: relative to the repository when it is inside it, else absolute.
    pub(super) fn title_path(&self) -> String {
        if let Some(title) = &self.title_override {
            return title.clone();
        }
        let Some(path) = &self.path else {
            return "no file".to_owned();
        };
        self.display_path(path)
    }

    /// `path` as the title shows a file: relative to the repository when it is inside it, else absolute. The app names
    /// the file the same way in its confirm dialog.
    pub fn display_path(&self, path: &Path) -> String {
        match &self.repo {
            // Both in one spelling: the session's folder may hold a Windows 8.3 short name where git's path is long.
            Some(repo) => real_path(path).strip_prefix(real_path(repo)).map_or_else(
                |_| path.display().to_string(),
                |rel| rel.to_string_lossy().replace('\\', "/"),
            ),
            None => path.display().to_string(),
        }
    }

    /// What the title says instead of the counts while the diff or marked view compares with another base than
    /// `HEAD`: the base, and the marked view's change counter.
    pub(super) fn base_note(&self) -> Option<String> {
        if self.base_index == 0 || !matches!(self.mode, Mode::Diff | Mode::Marked) {
            return None;
        }
        let mut text = format!("vs {}", self.base_label()?);
        if self.mode == Mode::Marked
            && let Some((at, of)) = self.change_position()
        {
            let _ = write!(text, " · change {at}/{of}");
        }
        Some(text)
    }

    /// The line counts of the open changed file, as `(added, removed)`.
    pub(super) fn counts(&self) -> Option<(String, String)> {
        let change = self.change()?;
        Some((format!("+{}", change.added?), format!("-{}", change.removed?)))
    }

    /// The title's right-aligned state line.
    pub(super) fn status(&self, now: Instant) -> Option<(String, Token)> {
        if self.saving {
            return Some(("saving…".to_owned(), Token::Dim));
        }
        if self.dirty {
            return Some(if self.external {
                ("changed on disk".to_owned(), Token::Warning)
            } else {
                ("● unsaved".to_owned(), Token::Warning)
            });
        }
        if let Some(at) = self.saved_at
            && now.saturating_duration_since(at) < SAVED_SHOW
        {
            return Some(("saved".to_owned(), Token::Success));
        }
        self.loaded_at.map(|at| {
            (
                format!("reloaded {} ago", age(now.saturating_duration_since(at))),
                Token::Dim,
            )
        })
    }

    /// The foot: the line count, the position in percent, why the file is plain when it is (only a large one says
    /// so) and the keys that apply now.
    pub(super) fn foot(&self) -> String {
        // A LaTeX source has lines on a page to go to.
        let page = self.stage() == Stage::View && self.is_tex();
        let keys = format!("{}{}", if page { "p page · " } else { "" }, self.stage().keys());
        let plain = self.plain_note().map_or(String::new(), |note| format!(" · {note}"));
        format!("{} lines · {}%{plain} · {keys}", self.lines(), self.percent())
    }

    /// What the foot says about a file that is drawn plain because of its size (`plain: large file`); `None` for a
    /// coloured file and for one whose name has no grammar (an unknown extension is plain without a word).
    pub(super) fn plain_note(&self) -> Option<&'static str> {
        if self.mode != Mode::File {
            return None;
        }
        self.area.as_ref().and_then(Area::plain_note)
    }

    /// Lines the pane counts: the diff's, or the buffer's own text lines (a file that ends in `\n` does not count the
    /// empty row the newline starts, so a 611-line file says `611 lines`).
    pub(super) fn lines(&self) -> usize {
        match self.mode {
            Mode::Diff | Mode::Patch => self.diff.as_ref().map_or(0, Vec::len),
            Mode::File => self.area.as_ref().map_or(0, Area::text_lines),
            Mode::Marked => self.marks.as_ref().map_or(0, |marks| marks.shown(self.diff_only)),
            Mode::Compare => self.compare.as_ref().map_or(0, |state| state.lines().len()),
        }
    }

    /// First line drawn at the top of the body: the diff's offset, or the buffer's.
    pub(super) fn top(&self) -> usize {
        match self.mode {
            Mode::Diff | Mode::Marked | Mode::Patch => self.scroll,
            Mode::Compare => self.compare.as_ref().map_or(0, |state| state.scroll),
            Mode::File => self.area.as_ref().map_or(0, Area::scroll_top),
        }
    }

    /// How far through the lines the top of the body is, in percent.
    pub(super) fn percent(&self) -> u16 {
        let span = self.lines().saturating_sub(self.page.max(1));
        if span == 0 {
            return 100;
        }
        u16::try_from(self.top().min(span).saturating_mul(100) / span).unwrap_or(100)
    }
}

/// `s` cut from the left to at most `max` columns with a leading `…` when cut: the end of a path is what stays.
pub(crate) fn fit_left(s: &str, max: usize) -> String {
    if UnicodeWidthStr::width(s) <= max {
        return s.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let keep = max - 1;
    let mut used = 0;
    let mut tail: Vec<&str> = Vec::new();
    for grapheme in s.graphemes(true).rev() {
        let width = UnicodeWidthStr::width(grapheme);
        if used + width > keep {
            break;
        }
        used += width;
        tail.push(grapheme);
    }
    let mut out = String::from("…");
    out.extend(tail.iter().rev().copied());
    out
}

/// An elapsed time as `2s`, `3m` or `2h`, for the title's reload age.
pub(super) fn age(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        _ => format!("{}h", secs / 3600),
    }
}
