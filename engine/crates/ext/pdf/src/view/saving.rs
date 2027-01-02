//! What is drawn goes to the notes file at every change, and into the PDF or a copy of it when asked. A signed PDF is changed only
//! after a warning.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use spidair_pdf::annot::Annot;
use spidair_pdf::wire::{AnnotNote, Reply, Request};
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_tui::theme::{Theme, Token};
use unicode_width::UnicodeWidthStr;

use super::{PdfView, Tag};
use crate::highlight;
use crate::marks::{Marks, new_id};
use crate::notes_sync;

/// How long the warning before a signed PDF is changed must have stood before `w` saves: less is a held key or a second
/// press that came before the warning was read.
const WARNING_READ: Duration = Duration::from_millis(800);

impl PdfView {
    /// What the notes file would hold if only this view wrote it.
    fn notes_now(&self) -> highlight::Notes {
        highlight::Notes {
            highlights: self.highlights.clone(),
            marks: self.marks.to_vec(),
            saved: self.marks.saved_to_vec(),
            ..highlight::Notes::default()
        }
    }

    /// Writes what was changed here to the notes file of the open PDF (see [`notes_sync`]). One that does not read is not
    /// written over.
    pub(super) fn save_notes(&mut self) {
        // What `u` brings back is the last change only.
        self.erased.clear();
        let Some(path) = self.path.clone() else {
            return;
        };
        if let Some(e) = &self.notes_error {
            self.error = Some(format!("not saved: {e}"));
            return;
        }
        let ours = self.notes_now();
        let written = highlight::change(&path, |disk| {
            let disk = disk.unwrap_or_else(|| self.synced.clone());
            let out = notes_sync::apply(&self.synced, &ours, disk.clone());
            // A click that only selects changes nothing, and the file is not written for it.
            (out != disk).then_some(out)
        });
        if let Err(e) = written {
            self.error = Some(format!("not saved: {e}"));
            return;
        }
        self.synced = ours;
    }

    /// The notes of the file that was opened and the marks its PDF has, put together.
    pub(super) fn merge_marks(&mut self, in_pdf: Vec<Annot>) {
        let Some(noted) = self.noted.take() else {
            return;
        };
        // The file is read again here: what was drawn while the helper answered is in it, and what another session wrote.
        let disk = self.path.as_deref().map_or(noted, |path| {
            let there = highlight::load_if_there(path).ok().flatten();
            there.unwrap_or_else(|| self.synced.clone())
        });
        let mut merged = notes_sync::apply(&self.synced, &self.notes_now(), disk.clone());
        merged
            .marks
            .extend(merged.ink.drain(..).map(|stroke| stroke.into_mark(new_id())));
        self.highlights = merged.highlights;
        self.marks.reload(Marks::merge(merged.marks, &merged.saved, in_pdf));
        self.synced = disk;
        self.live_rev += 1;
    }

    /// The file the copy of `path` is written to: `<name>.annotated.pdf` beside it, `<name>.annotated-2.pdf` and so on while
    /// there is a file of that name, which is never replaced.
    fn copy_of(path: &Path) -> PathBuf {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let named = |end: String| path.with_file_name(format!("{stem}.annotated{end}.pdf"));
        let mut out = named(String::new());
        for n in 2_u32.. {
            // A link to nothing is a name that is taken too.
            if fs::symlink_metadata(&out).is_err() {
                break;
            }
            out = named(format!("-{n}"));
        }
        out
    }

    /// Exports the open file as `<name>.annotated.pdf` next to it (see [`PdfView::copy_of`]), with the marks and with the highlights as Text
    /// annotations. The PDF itself is not changed. The result comes back as a notice.
    pub(super) fn export(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        if self.not_open_yet() {
            return;
        }
        if self.copying.is_some() {
            self.notice = Some("a copy is being written".into());
            return;
        }
        // The drawing of a Word file holds its open proposals, which a copy would show as text of the file.
        if self
            .word
            .as_ref()
            .is_some_and(|word| word.marked || word.drawing() || !word.proposals.is_empty())
        {
            let why = "no copy: proposed changes are drawn in these pages, decide them first (y, n)";
            self.notice = Some(why.into());
            self.copied = Some(why.into());
            return;
        }
        // A Word file's copy goes beside it, not beside the drawing.
        let out = Self::copy_of(self.shown().unwrap_or(&path));
        self.copying = out.file_name().map(|name| name.to_string_lossy().into_owned());
        let notes: Vec<AnnotNote> = self
            .highlights
            .iter()
            .map(|h| AnnotNote {
                page: u32::try_from(h.page).unwrap_or(0),
                text: match h.note.as_deref() {
                    Some(note) if !note.is_empty() => format!("{}: {note}", h.quote),
                    _ => h.quote.clone(),
                },
                author: h.by_agent().then(|| "spidair agent".to_owned()),
            })
            .collect();
        self.notice = None;
        self.confirm_signed = None;
        let request = Request::Save {
            path,
            out,
            annots: self.marks.to_vec(),
            notes,
            seen: None,
        };
        if self.worker.is_none() {
            return self.export_done(Err("no PDF is open".into()));
        }
        self.ask(Tag::Export(self.generation), request);
    }

    /// Says so when the document is not open yet: its marks are not loaded, and a write would be without them.
    fn not_open_yet(&mut self) -> bool {
        let early = self.pages.is_empty();
        if early {
            self.notice = Some("the PDF is not open yet: nothing was written".into());
        }
        early
    }

    /// Whether the warning before a signed PDF is changed has stood long enough to have been read. Puts it up when it is
    /// not up, and counts its time from the last press.
    fn warning_was_read(&mut self) -> bool {
        let now = Instant::now();
        let up = self.confirm_signed.replace(now);
        if up.is_none() {
            // The open pen picker would take the `x` that the warning offers.
            self.picker_open = false;
            self.hex_entry = None;
        }
        up.is_some_and(|since| now.duration_since(since) >= WARNING_READ)
    }

    /// Saves the marks in the PDF as its annotations. A signed PDF is saved at a second press: the first one warns.
    pub(super) fn save_in_pdf(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        self.keep_typed();
        if self.saving.is_some() || self.not_open_yet() {
            return;
        }
        if self.marks.unsaved() == 0 {
            self.notice = Some("nothing to save: the PDF has every mark".into());
            return;
        }
        if self.signed.is_some() && !self.warning_was_read() {
            return;
        }
        self.confirm_signed = None;
        let annots = self.marks.to_vec();
        self.saving = Some(annots.clone());
        self.notice = Some("saving…".into());
        let request = Request::Save {
            path,
            out: self.path.clone().unwrap_or_default(),
            annots,
            notes: Vec::new(),
            seen: self.stamp,
        };
        self.ask(Tag::Save(self.generation), request);
    }

    /// The warning before a signed PDF is changed, as lines of at most `width` cells: who signed it, what a reader will say after,
    /// and the choice.
    fn warning_lines(&self, width: usize) -> Vec<String> {
        let signed = self.signed.clone().unwrap_or_default();
        let by = match signed.names.as_slice() {
            [] => "This PDF is signed.".to_owned(),
            names => format!("This PDF is signed by {}.", names.join(", ")),
        };
        let after = if signed.closed {
            "It was closed to changes: saving your marks in it makes the signature invalid."
        } else {
            "Your marks go after the signed part. Readers will say the file was changed after signing."
        };
        let choice = "w save anyway · x save a copy · esc cancel";
        [by.as_str(), after, choice]
            .iter()
            .flat_map(|text| wrap(text, width))
            .collect()
    }

    /// The cells of the warning, at the foot of the page area, while it is up.
    pub(super) fn warning_area(&self, page_area: Rect) -> Option<Rect> {
        if self.confirm_signed.is_none() || page_area.width < 12 {
            return None;
        }
        let lines = self.warning_lines(usize::from(page_area.width) - 4).len();
        let height = u16::try_from(lines + 2).ok()?.min(page_area.height);
        Some(Rect::new(
            page_area.x,
            page_area.bottom() - height,
            page_area.width,
            height,
        ))
    }

    /// Draws the warning into `area` (see [`Self::warning_area`]).
    pub(super) fn draw_warning(&self, area: Rect, buf: &mut Buffer, theme: &Theme, tier: IconMode) {
        let (across, down, corners) = match tier {
            IconMode::Ascii => ("-", "|", ["+"; 4]),
            IconMode::Unicode | IconMode::Nerd => ("─", "│", ["╭", "╮", "╰", "╯"]),
        };
        let border = theme.fg(Token::Warning);
        let width = usize::from(area.width);
        let line = across.repeat(width - 2);
        let [top_left, top_right, bottom_left, bottom_right] = corners;
        for y in area.y..area.bottom() {
            buf.set_string(area.x, y, " ".repeat(width), Style::reset());
            buf.set_string(area.x, y, down, border);
            buf.set_string(area.right() - 1, y, down, border);
        }
        buf.set_string(area.x, area.y, format!("{top_left}{line}{top_right}"), border);
        let foot = format!("{bottom_left}{line}{bottom_right}");
        buf.set_string(area.x, area.bottom() - 1, foot, border);
        for (text, y) in self.warning_lines(width - 4).iter().zip(area.y + 1..area.bottom() - 1) {
            buf.set_string(area.x + 2, y, text, theme.fg(Token::Text));
        }
    }

    /// The save's reply: the marks are in the PDF, or the reason why the PDF was not changed.
    pub(super) fn save_done(&mut self, reply: Result<Reply, String>) {
        let Some(written) = self.saving.take() else {
            return;
        };
        self.notice = None;
        match reply {
            Ok(Reply { ok: true, .. }) => {
                self.stamp = self.path.as_deref().and_then(|p| spidair_pdf::store::stamp(p).ok());
                // The helper writes the marks of the pages the PDF has: the others stay unsaved, and are kept.
                let sent = written.len();
                let written: Vec<Annot> = written
                    .into_iter()
                    .filter(|m| usize::try_from(m.page).is_ok_and(|page| page < self.pages.len()))
                    .collect();
                let count = written.len();
                self.marks.set_saved(written);
                self.save_notes();
                let name = self.file_name();
                self.notice = Some(match sent - count {
                    0 if self.word.is_some() => {
                        format!("saved with the drawing of {name}, not in the file: {count} marks")
                    }
                    0 => format!("saved in {name}: {count} marks"),
                    left => format!("saved {count} marks · {left} on pages the PDF does not have"),
                });
            }
            Ok(reply) => self.refuse(reply.error.unwrap_or_else(|| "the save failed".into())),
            Err(e) => self.refuse(e),
        }
    }

    fn refuse(&mut self, why: String) {
        self.refused = Some(why.clone());
        self.error = Some(why);
    }
}

/// `text` in lines of at most `width` cells, broken between words.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = vec![String::new()];
    for word in text.split(' ') {
        let line = lines.last_mut().map(std::mem::take).unwrap_or_default();
        let longer = if line.is_empty() {
            word.to_owned()
        } else {
            format!("{line} {word}")
        };
        if line.is_empty() || UnicodeWidthStr::width(longer.as_str()) <= width {
            lines.pop();
            lines.push(longer);
        } else {
            lines.pop();
            lines.extend([line, word.to_owned()]);
        }
    }
    lines
}
