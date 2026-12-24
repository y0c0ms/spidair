//! What is drawn goes to the notes file at every change, and into the PDF or a copy of it when asked. A signed PDF is changed only
//! after a warning.

use std::path::Path;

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

impl PdfView {
    /// Writes the highlights and the marks to the notes file of the open PDF. One that did not read is not written over.
    pub(super) fn save_notes(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        if let Some(e) = &self.notes_error {
            self.error = Some(format!("not saved: {e}"));
            return;
        }
        let notes = highlight::Notes {
            highlights: self.highlights.clone(),
            marks: self.marks.to_vec(),
            saved: self.marks.saved_to_vec(),
            ..highlight::Notes::default()
        };
        if let Err(e) = highlight::save(&path, &notes) {
            self.error = Some(e);
        }
    }

    /// The notes of the file that was opened and the marks its PDF has, put together.
    pub(super) fn merge_marks(&mut self, in_pdf: Vec<Annot>) {
        let Some(mut notes) = self.noted.take() else {
            return;
        };
        notes
            .marks
            .extend(notes.ink.drain(..).map(|stroke| stroke.into_mark(new_id())));
        self.marks = Marks::merge(notes.marks, &notes.saved, in_pdf);
        self.live_rev += 1;
    }

    /// The name of the exported copy.
    pub(super) fn copy_name(&self) -> String {
        let stem = self.path.as_deref().and_then(Path::file_stem);
        let stem = stem.map_or_else(|| "copy".to_owned(), |s| s.to_string_lossy().into_owned());
        format!("{stem}.annotated.pdf")
    }

    /// Exports the open file as `<name>.annotated.pdf` next to it, with the marks and with the highlights as Text
    /// annotations. The PDF itself is not changed. The result comes back as a notice.
    pub(super) fn export(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let out = path.with_file_name(self.copy_name());
        let notes: Vec<AnnotNote> = self
            .highlights
            .iter()
            .map(|h| AnnotNote {
                page: u32::try_from(h.page).unwrap_or(0),
                text: match h.note.as_deref() {
                    Some(note) if !note.is_empty() => format!("{}: {note}", h.quote),
                    _ => h.quote.clone(),
                },
            })
            .collect();
        self.notice = None;
        self.confirm_signed = false;
        let request = Request::Save {
            path,
            out,
            annots: self.marks.to_vec(),
            notes,
            seen: None,
        };
        self.ask(Tag::Export(self.generation), request);
    }

    /// Saves the marks in the PDF as its annotations. A signed PDF is saved at the second press: the first one warns.
    pub(super) fn save_in_pdf(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        self.keep_typed();
        if self.saving.is_some() {
            return;
        }
        if self.marks.unsaved() == 0 {
            self.notice = Some("nothing to save: the PDF has every mark".into());
            return;
        }
        if self.signed.is_some() && !self.confirm_signed {
            self.confirm_signed = true;
            return;
        }
        self.confirm_signed = false;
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
        if !self.confirm_signed || page_area.width < 12 {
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
                let count = written.len();
                self.marks.set_saved(written);
                self.save_notes();
                self.notice = Some(format!("saved in {}: {count} marks", self.file_name()));
            }
            Ok(reply) => self.error = Some(reply.error.unwrap_or_else(|| "the save failed".into())),
            Err(e) => self.error = Some(e),
        }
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
