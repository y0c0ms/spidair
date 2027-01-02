//! A Word file in the PDF tab (documents written together): shown as the pages `LibreOffice` draws, the agent's proposals
//! as tracked changes on them. `y` writes the current one into the file, `n` drops it, `]` `[` walk them.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use spidair_tui::panel::edit::Proposal;
use spidair_tui::panel::side::document::{DocCall, DocRequest, Target};

use super::{Mode, PdfView};
use crate::docx;
use crate::highlight;
use crate::marks::Marks;
use crate::word::{self, Word};

/// A `y` this soon after a proposal appeared was typed for something else.
const TOO_SOON: Duration = Duration::from_millis(500);
/// How much of a document's text the answer to opening it gives the agent.
const TEXT_GIVEN: usize = 12_000;

/// Where drawn copies lie: `documents` in the agent dir.
fn store() -> PathBuf {
    let home = std::env::home_dir().unwrap_or_else(std::env::temp_dir);
    store_in(std::env::var_os("SPIDAIR_AGENT_DIR"), &home)
}

/// [`store`] with the agent dir the environment names, when it names one.
fn store_in(agent_dir: Option<OsString>, home: &Path) -> PathBuf {
    agent_dir
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| home.join(".config/spidair/agent"), PathBuf::from)
        .join("documents")
}

impl PdfView {
    /// The file on show: the Word file, not the copy drawn of it.
    pub(super) fn shown(&self) -> Option<&Path> {
        self.word
            .as_deref()
            .map(|word| word.file.as_path())
            .or(self.path.as_deref())
    }

    /// Makes the Word file `file` the open one.
    pub(super) fn open_word(&mut self, file: &Path) {
        // Named again (the Files tab, say): nothing is read anew.
        if self.word.as_ref().is_some_and(|word| word.file == file) {
            return;
        }
        self.clear_document();
        self.path = None;
        self.stamp = None;
        self.noted = None;
        self.highlights.clear();
        self.marks = Marks::default();
        self.synced = highlight::Notes::default();
        self.error = None;
        self.generation += 1;
        self.title = file
            .file_name()
            .map_or_else(|| "Word".into(), |n| n.to_string_lossy().into_owned());
        self.notice = Some("drawing the pages with LibreOffice…".to_owned());
        let mut word = Box::new(Word::new(file, &store()));
        word.go = !word.proposals.is_empty();
        word.draw();
        self.word = Some(word);
    }

    /// Takes what the drawing has answered; true when the tab looks different.
    pub(super) fn drain_word(&mut self) -> bool {
        let Some(word) = &mut self.word else {
            return false;
        };
        let Some(result) = word.drawn(Instant::now()) else {
            return false;
        };
        let go_to = (std::mem::take(&mut word.go) && !word.place.is_empty()).then(|| word.place.clone());
        match result {
            Ok(pdf) => {
                if self.notice.as_deref().is_some_and(|n| n.starts_with("drawing")) {
                    self.notice = None;
                }
                self.read_document(&pdf);
                if let Some(text) = go_to {
                    self.go_to_words(text);
                }
            }
            Err(e) => {
                self.notice = None;
                self.error = Some(e);
            }
        }
        self.serve_calls();
        true
    }

    /// Goes to the page and line that hold `text`, as a call of the agent does.
    fn go_to_words(&mut self, text: String) {
        let (reply, answer) = tokio::sync::oneshot::channel();
        self.unread.clear();
        self.unread.push(answer);
        let request = DocRequest {
            at: Some(Target::Text(text)),
            ..DocRequest::default()
        };
        self.take_call(DocCall::new(request, reply));
    }

    /// The agent's proposal for the open Word file, and the answer it reads.
    pub(super) fn propose_word(&mut self, proposal: Proposal) -> String {
        let Some(word) = &mut self.word else {
            return "only a .docx file takes a proposal here".to_owned();
        };
        match word.propose(proposal) {
            Ok(()) => {
                let (name, open) = (self.title.clone(), word.proposals.len());
                format!("proposed in {name} as a tracked change ({open} open), the operator decides")
            }
            Err(e) => format!("not proposed: {e}"),
        }
    }

    /// What the agent reads of the Word file it opened: its paragraphs, so that `old` can be quoted as written.
    pub(super) fn word_text(&self) -> Option<String> {
        let file = &self.word.as_ref()?.file;
        let paragraphs = word::read(file).and_then(|bytes| docx::text(&bytes)).ok()?;
        let mut text = paragraphs.join("\n");
        if let Some((cut, _)) = text.char_indices().nth(TEXT_GIVEN) {
            text.truncate(cut);
            text.push_str("\n(cut here)");
        }
        // `propose_edit` names only sources in its own description, which stays as sent: this answer says it takes Word too.
        Some(format!(
            "its paragraphs (propose_edit, also for .docx, changes one; tool_search loads it):\n{text}"
        ))
    }

    /// The line that names the current proposal and its keys.
    pub(super) fn word_hint(&self) -> Option<String> {
        let word = self.word.as_ref()?;
        let proposal = word.proposals.get(word.current)?;
        // A deletion is named by what goes.
        let (what, said) = if proposal.new.is_empty() {
            ("delete: ", &proposal.old)
        } else {
            ("", &proposal.new)
        };
        let words: Vec<&str> = said.split_whitespace().take(6).collect();
        Some(format!(
            "proposed {}/{} · y accept · n refuse · ] next · {what}{}",
            word.current + 1,
            word.proposals.len(),
            words.join(" ")
        ))
    }

    /// A key while proposals are open; `false` for the view's ordinary keys. Only in the scroll mode with nothing
    /// selected: elsewhere `y` and `n` are copy and note.
    pub(super) fn word_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            || self.mode != Mode::Scroll
            || self.selection().is_some()
        {
            return false;
        }
        let Some(word) = &mut self.word else {
            return false;
        };
        let count = word.proposals.len();
        if count == 0 {
            return false;
        }
        match key.code {
            KeyCode::Char(c @ ('y' | 'n')) => self.decide_word(c == 'y', now),
            KeyCode::Char(']' | '[') => {
                let step = if key.code == KeyCode::Char(']') { 1 } else { count - 1 };
                word.current = (word.current + step) % count;
                word.go = true;
                word.on_screen = None;
                word.draw();
            }
            _ => return false,
        }
        true
    }

    /// Whether the last draw showed, on a page of this reading, every line of the current proposal's change.
    fn change_drawn(&self) -> bool {
        let Some(word) = self.word.as_ref().filter(|word| !word.place.is_empty()) else {
            return false;
        };
        self.drawn_spans
            .iter()
            .any(|&(page, top, bottom)| self.lines_within(page, &word.place, top, bottom))
    }

    /// Whether every line of `page` that holds `place` lies between `top` and `bottom`, parts of the page's height.
    fn lines_within(&self, page: usize, place: &str, top: f32, bottom: f32) -> bool {
        let Some(height) = self.pages.get(page).map(|size| size.h) else {
            return false;
        };
        let Some((first, last)) = highlight::find(self.page_lines(page), place, 0) else {
            return false;
        };
        let (top, bottom) = ((top - 0.01) * height, (bottom + 0.01) * height);
        (first..=last).all(|line| {
            self.line_box(page, line)
                .is_some_and(|[_, y0, _, y1]| y0 >= top && y1 <= bottom)
        })
    }

    /// After a draw: asks for the lines of the pages on show while a proposal is open, and starts the time before `y`
    /// once its change is there.
    pub(super) fn note_change_drawn(&mut self, now: Instant) {
        if self.word.as_ref().is_none_or(|word| word.proposals.is_empty()) {
            return;
        }
        for page in self.shown_pages.clone() {
            self.request_lines(page);
        }
        if self.change_drawn()
            && let Some(word) = &mut self.word
        {
            word.seen.get_or_insert(now);
        }
    }

    /// `y` or `n` on the current proposal: only once it is drawn and has been there for a moment. `y` writes only what
    /// is on the screen now.
    fn decide_word(&mut self, accept: bool, now: Instant) {
        let Some(word) = &self.word else {
            return;
        };
        let Some(proposal) = word.proposals.get(word.current) else {
            return;
        };
        if word.drawing() || word.since.is_none_or(|at| now < at + TOO_SOON) {
            return;
        }
        // One the drawing could not show may be dropped, never written.
        if accept && word.on_screen.as_ref() != Some(proposal) {
            self.notice = Some("not on the page (its text changed, or a change is tracked there): n drops it".into());
            return;
        }
        let place = word.place.clone();
        let seen = word.seen;
        let key = if accept { "y" } else { "n" };
        let elsewhere = self
            .proposed_spot(&place)
            .is_some_and(|(page, ..)| !self.shown_pages.contains(&page));
        if accept && !self.change_drawn() {
            self.notice = Some("the change is not on show: here it is (y again), or n drops it".into());
            if !place.is_empty() {
                self.go_to_words(place);
            }
            return;
        }
        if accept && seen.is_none_or(|at| now < at + TOO_SOON) {
            return;
        }
        if !accept && elsewhere {
            self.notice = Some(format!("here it is: {key} again"));
            return self.go_to_words(place);
        }
        let Some(word) = &mut self.word else {
            return;
        };
        if accept && let Err(e) = word.accept() {
            self.notice = Some(format!("not applied: {e}"));
            return;
        }
        if let Some(what) = word.drop_current() {
            let verb = if accept { "accepted" } else { "refused" };
            self.decided.push(format!("{verb} {what}"));
        }
        self.notice = word
            .keep()
            .err()
            .or_else(|| accept.then(|| "written as a tracked change".to_owned()));
        word.go = !word.proposals.is_empty();
        word.on_screen = None;
        word.draw();
    }
}

#[cfg(test)]
#[path = "word_tab_tests.rs"]
mod tests;
