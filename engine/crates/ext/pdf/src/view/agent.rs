//! The agent's `document` tool in the PDF tab (pdf-agent, 2026-12-30). One call may open a PDF, go to a page or a text, zoom,
//! mark the text as the agent's highlight and remove the agent's highlights; it is answered in one line. A call waits in the
//! view while the helper reads the file or the text of pages, and is served again after each of the helper's answers. It is
//! tied to its file: when nobody waits for it any more, or the operator opened another file, nothing more is done.
//!
//! The agent's highlights are the tab's highlights with the author [`highlight::AGENT`]: kept in the notes file beside the
//! PDF, drawn in their own colour and underlined, and written into a PDF only in the copy (`copy`), never into the file.

use std::path::PathBuf;

use spidair_tui::panel::cell::cell_px;
use spidair_tui::panel::side::document::{DocCall, DocRequest, Read, Target, Zoom};
use spidair_tui::panel::zoom::{self, ZoomChange};

use super::PdfView;
use crate::highlight::{self, Highlight};
use crate::layout::{self, Layout};
use crate::synctex;
use crate::worker::Worker;

/// How many pages' text a search asks the helper for at a time: the pages the operator looks at wait behind them.
const ASK_AHEAD: usize = 4;
/// Rows left above the text the agent goes to, so the line before it shows too.
const CONTEXT_ROWS: u16 = 2;
/// Rows a `fit` leaves free above and below the text.
const FIT_ROWS: u16 = 4;
/// Points left around the text a `fit` zoom fills the column with.
const FIT_MARGIN: f32 = 12.0;
/// How many of the agent's marks an answer lists.
const MARKS_LISTED: usize = 12;
/// Words of a quote the answer gives.
const SNIPPET_WORDS: usize = 8;

/// Where a call's page or text is.
#[derive(Debug, Clone, PartialEq)]
enum Spot {
    /// A page, from 0.
    Page(usize),
    /// Lines `first..=last` of a page; `false` when they hold most of the words, not the text itself.
    Lines(usize, usize, usize, bool),
    /// Not there: why.
    Missing(String),
}

/// A call that is served, or waits for the helper.
pub(super) struct Waiting {
    call: DocCall,
    /// The file it works on, once it was served first.
    file: Option<PathBuf>,
    /// How far its search has come.
    search: Option<Search>,
    /// Its answer so far, while the copy it asked for is written.
    said: Option<String>,
}

/// A search through the pages: from line `from` of page `start` to the end, then from the first page back to it.
#[derive(Debug, Clone, Copy)]
struct Search {
    /// The reading of the file it looks at: a file read again is looked through again.
    generation: u64,
    start: usize,
    from: usize,
    /// How many pages in that order do not have the text.
    looked: usize,
}

/// Where the agent found a text last.
pub(super) struct Found {
    text: String,
    page: usize,
    line: usize,
}

impl PdfView {
    /// Takes a call of the agent: it is answered now, or when the helper has sent what it needs.
    pub(super) fn take_call(&mut self, call: DocCall) {
        self.calls.push_back(Waiting {
            call,
            file: None,
            search: None,
            said: None,
        });
        self.serve_calls();
    }

    /// Answers the calls that can be answered now, in the order they came: the ones behind one that waits for the helper wait
    /// too. A call nobody waits for any more is dropped.
    pub(super) fn serve_calls(&mut self) {
        while let Some(mut waiting) = self.calls.pop_front() {
            if waiting.call.stopped() {
                continue;
            }
            let Some(answer) = self.serve(&mut waiting) else {
                self.calls.push_front(waiting);
                return;
            };
            self.agent_saw = self.shown().map(std::path::Path::to_path_buf);
            waiting.call.answer(answer);
        }
    }

    /// The changes the agent proposes: boxed in orange on the lines that show them, and the newest gone to.
    pub(super) fn show_proposed(&mut self, proposed: &[(PathBuf, String)]) {
        if self.word.is_some() {
            return;
        }
        let folder = self.path.as_deref().and_then(spidair_tui::tex_build::source_dir_of);
        let words: Vec<String> = proposed
            .iter()
            .filter(|(file, _)| folder.as_ref().is_some_and(|dir| file.starts_with(dir)))
            .map(|(_, old)| page_words(old))
            .filter(|words| !words.is_empty())
            .collect();
        if words == self.proposed {
            return;
        }
        self.live_rev += 1;
        let newest = words.iter().rfind(|w| !self.proposed.contains(w)).cloned();
        self.proposed = words;
        self.notice = (!self.proposed.is_empty()).then(|| "proposed: y accept · n refuse, in the source".to_owned());
        if let Some(text) = newest {
            let (reply, answer) = tokio::sync::oneshot::channel();
            self.unread.clear();
            self.unread.push(answer);
            let request = DocRequest {
                at: Some(Target::Text(text)),
                ..DocRequest::default()
            };
            self.take_call(DocCall::new(request, reply));
        }
    }

    /// Where the pages read so far show `quote`: the text itself, else the lines holding most of its words.
    pub(super) fn proposed_spot(&self, quote: &str) -> Option<(usize, usize, usize)> {
        let pages = || self.lines.keys().copied();
        pages()
            .find_map(|page| highlight::find(self.page_lines(page), quote, 0).map(|(f, l)| (page, f, l)))
            .or_else(|| {
                pages()
                    .filter_map(|page| {
                        highlight::find_near(self.page_lines(page), quote).map(|(f, l, hits)| (hits, page, f, l))
                    })
                    .reduce(|best, this| if this.0 > best.0 { this } else { best })
                    .map(|(_, page, f, l)| (page, f, l))
            })
    }

    /// Runs the steps of a call in order and returns its answer; `None` while the helper has still to answer.
    fn serve(&mut self, waiting: &mut Waiting) -> Option<String> {
        if let Some(refused) = self.settle_file(waiting) {
            return Some(refused);
        }
        // A proposal is the whole call, and waits for no page.
        if let Some(change) = waiting.call.request.propose.take() {
            if !self.decided.is_empty() {
                waiting.call.add_aside(std::mem::take(&mut self.decided).join(" · "));
            }
            return Some(self.propose_word(change.proposal));
        }
        if let Some(said) = &waiting.said {
            return self.copy_answer(said);
        }
        if self.pages.is_empty() || self.noted.is_some() {
            if self.worker.as_ref().is_some_and(Worker::busy) || self.word.as_ref().is_some_and(|w| w.drawing()) {
                return None;
            }
            let why = self.error.clone().unwrap_or_else(|| "it has no pages".into());
            return Some(format!("{} did not open: {why}", self.file_name()));
        }
        let decided = std::mem::take(&mut self.decided);
        if !decided.is_empty() {
            waiting.call.add_aside(decided.join(" · "));
        }
        let request = &waiting.call.request;
        let spot = match &request.at {
            Some(_) => Some(self.locate(request, &mut waiting.search)?),
            None => None,
        };
        let mut answer = self.apply(request, spot.as_ref());
        if request.open.is_some()
            && request.at.is_none()
            && let Some(text) = self.word_text()
        {
            answer = format!("{answer} · {text}");
        }
        if !request.copy {
            return Some(answer);
        }
        self.copied = None;
        self.export();
        let now = self.copy_answer(&answer);
        waiting.said = Some(answer);
        now
    }

    /// Opens the file a call names, the first time it is served, and ties the call to it. What is returned refuses the call: no
    /// file, or one the agent does not know of.
    fn settle_file(&mut self, waiting: &mut Waiting) -> Option<String> {
        if let Some(file) = &waiting.file {
            let other = self.shown() != waiting.file.as_deref();
            return other.then(|| {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                format!(
                    "the operator opened {} meanwhile: nothing done in {name}",
                    self.file_name()
                )
            });
        }
        let request = &waiting.call.request;
        if let Some(path) = &request.open
            && self.shown() != Some(path.as_path())
        {
            if self.typing.is_some() {
                return Some(format!(
                    "nothing opened: the operator types a text on {}",
                    self.file_name()
                ));
            }
            self.found = None;
            self.open_path(path);
        }
        // His choice of a file is news to the agent: what it meant to change was in the one it saw last.
        let changes = request.mark.is_some() || request.unmark.is_some() || request.copy;
        let news = self.agent_saw.is_some() && self.agent_saw.as_deref() != self.shown();
        if request.open.is_none() && changes && news {
            return Some(format!(
                "the operator opened {}: nothing done; say it again to work in it",
                self.file_name()
            ));
        }
        waiting.file = self.shown().map(std::path::Path::to_path_buf);
        waiting
            .file
            .is_none()
            .then(|| "no PDF is open: give its path".to_owned())
    }

    /// The answer `said` with what came of the copy; `None` while it is written.
    fn copy_answer(&self, said: &str) -> Option<String> {
        match &self.copied {
            Some(copied) => Some(format!("{said} · {copied}")),
            None if self.copying.is_some() => None,
            None => Some(format!("{said} · no word of the copy: the PDF was read again")),
        }
    }

    /// Does what `request` asks at `spot` and says in one line what was done.
    fn apply(&mut self, request: &DocRequest, spot: Option<&Spot>) -> String {
        let mut said = Vec::new();
        if let Some(text) = &request.unmark {
            said.push(self.unmark(text));
        }
        let mut lines = None;
        match spot {
            Some(Spot::Page(page)) => self.go(*page, 0.0),
            Some(&Spot::Lines(page, first, last, exact)) => {
                let top = self.line_box(page, first).map_or(0.0, |b| b[1]);
                self.go(page, top);
                lines = Some((page, (first..=last).collect::<Vec<_>>(), exact));
            }
            Some(Spot::Missing(why)) => said.push(why.clone()),
            None => {}
        }
        if let Some(how) = request.zoom {
            self.zoom_to(how, lines.as_ref().map(|(page, picked, _)| (*page, picked.as_slice())));
        }
        if let Some((page, picked, exact)) = &lines {
            said.push(self.found(*page, picked, *exact));
        }
        if let Some(note) = &request.mark {
            let asked = match &request.at {
                Some(Target::Text(text)) => text.as_str(),
                _ => "",
            };
            said.push(match &lines {
                Some((page, picked, true)) => self.mark(*page, picked.clone(), asked, note, request.colour),
                // The operator reads a mark as "this is the sentence": a guess is shown to him, and marked once it is sure.
                Some((_, _, false)) => "not marked: give the words as they are there".into(),
                None => "nothing marked: mark needs a text that was found".into(),
            });
        }
        match request.read {
            Some(Read::Screen) => said.push(self.screen()),
            Some(Read::Marks) => said.push(self.agent_marks()),
            None => {}
        }
        let page = self.page_ahead() + 1;
        let head = format!("{} p{page}/{} {}%", self.file_name(), self.pages.len(), self.zoom);
        [head].into_iter().chain(said).collect::<Vec<_>>().join(" · ")
    }

    /// The page the view goes to, or shows.
    fn page_ahead(&self) -> usize {
        self.goto.unwrap_or(self.current_page)
    }

    /// Where a call goes: `None` while the text of a page it may be on has still to come. A text is looked for from the page
    /// named or shown, on to the end and then from the start, so a walk through the document finds the next one. The text
    /// found last, asked for again with nothing to do there, is looked for behind that place.
    fn locate(&mut self, request: &DocRequest, search: &mut Option<Search>) -> Option<Spot> {
        let count = self.pages.len();
        let text = match request.at.as_ref()? {
            Target::Page(page) if *page < count => return Some(Spot::Page(*page)),
            Target::Page(page) => return Some(Spot::Missing(format!("no page {}: {count} pages", page + 1))),
            Target::Text(text) => match request.from {
                Some(page) if page >= count => {
                    return Some(Spot::Missing(format!("no page {}: {count} pages", page + 1)));
                }
                _ => text,
            },
        };
        let generation = self.generation;
        let mut at = search.filter(|s| s.generation == generation).unwrap_or_else(|| {
            let last = self
                .found
                .as_ref()
                .filter(|f| f.text == *text && request.from.is_none());
            let next = usize::from(request.mark.is_none() && request.zoom.is_none());
            let (start, from) = last.map_or_else(
                || (request.from.unwrap_or(self.page_ahead()), 0),
                |found| (found.page, found.line + next),
            );
            Search {
                generation,
                start: start.min(count - 1),
                from,
                looked: 0,
            }
        });
        // The start page comes twice: from the line on, and at the end as a whole.
        let order = |i: usize| (at.start + i) % count;
        while at.looked <= count
            && let Some(lines) = self.lines.get(&order(at.looked))
        {
            let from = if at.looked == 0 { at.from } else { 0 };
            if let Some((first, last)) = highlight::find(lines, text, from) {
                let page = order(at.looked);
                self.found = Some(Found {
                    text: text.clone(),
                    page,
                    line: first,
                });
                return Some(Spot::Lines(page, first, last, true));
            }
            at.looked += 1;
        }
        *search = Some(at);
        if at.looked > count {
            return Some(self.locate_near(text, at.start));
        }
        let ahead: Vec<usize> = (at.looked..count)
            .map(order)
            .filter(|page| !self.lines.contains_key(page))
            .take(ASK_AHEAD)
            .collect();
        for page in ahead {
            self.request_lines(page);
        }
        // Without a helper no text comes: the search ends here.
        self.worker
            .is_none()
            .then(|| Spot::Missing("no PDF helper to read the text".into()))
    }

    /// A text said in other words (by voice, often): the lines that hold most of its words, on the first page from `start` on
    /// where they are as many as anywhere.
    fn locate_near(&self, text: &str, start: usize) -> Spot {
        let count = self.pages.len();
        (0..count)
            .map(|i| (start + i) % count)
            .filter_map(|page| highlight::find_near(self.page_lines(page), text).map(|(f, l, hits)| (hits, page, f, l)))
            .reduce(|best, this| if this.0 > best.0 { this } else { best })
            .map_or_else(
                || Spot::Missing("text not found".into()),
                |(_, page, first, last)| Spot::Lines(page, first, last, false),
            )
    }

    /// Goes to `page` at `y` points from its top at the next render.
    pub(super) fn go(&mut self, page: usize, y: f32) {
        self.goto = Some(page);
        self.goto_y = y;
    }

    /// The box of line `line` of `page`, when the helper sent boxes.
    pub(super) fn line_box(&self, page: usize, line: usize) -> Option<[f32; 4]> {
        self.boxes.get(&page)?.get(line).copied()
    }

    /// The rows from the top of `page` to the point the view goes to, less a little context.
    pub(super) fn goto_rows(&self, page: usize, layout: &Layout) -> u32 {
        let Some(size) = self.pages.get(page) else {
            return 0;
        };
        let scale = layout::scale(size.w, layout.cols, layout.cell.0, self.zoom);
        let rows = self.goto_y * scale / f32::from(layout.cell.1.max(1));
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "rows on one page: small and not negative after the max"
        )]
        let rows = rows.max(0.0) as u32;
        rows.saturating_sub(u32::from(CONTEXT_ROWS))
    }

    /// Zooms as asked. `fit` makes the lines `lines` fill the column's width (as far as the levels go and the view is tall
    /// enough), and pans to them; without lines it fits the page.
    fn zoom_to(&mut self, how: Zoom, lines: Option<(usize, &[usize])>) {
        match how {
            Zoom::In => self.change_zoom(ZoomChange::In),
            Zoom::Out => self.change_zoom(ZoomChange::Out),
            Zoom::Width => self.change_zoom(ZoomChange::Reset),
            Zoom::Fit => match lines.and_then(|(page, picked)| Some((page, self.lines_box(page, picked)?))) {
                Some((page, bbox)) => self.fit(page, bbox),
                None => self.change_zoom(ZoomChange::Reset),
            },
        }
    }

    /// The box around the lines `picked` of `page`, `None` without boxes.
    fn lines_box(&self, page: usize, picked: &[usize]) -> Option<[f32; 4]> {
        picked
            .iter()
            .filter_map(|&line| self.line_box(page, line))
            .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])
    }

    /// The largest zoom level at which `bbox` of `page` fits the column's width and the view's height, panned to its left.
    fn fit(&mut self, page: usize, bbox: [f32; 4]) {
        let Some(size) = self.pages.get(page) else {
            return;
        };
        let (cols, cell) = self.layout.as_ref().map_or_else(
            || (self.body.width.saturating_sub(2).max(1), cell_px()),
            |l| (l.cols, l.cell),
        );
        let rows = self.page_area(self.body).height.saturating_sub(FIT_ROWS).max(1);
        let (left, top, right, bottom) = (bbox[0] - FIT_MARGIN, bbox[1], bbox[2] + FIT_MARGIN, bbox[3]);
        let fits = |percent: u16| {
            let scale = layout::scale(size.w, cols, cell.0, percent);
            let wide = (right - left) * scale <= f32::from(cols) * f32::from(cell.0);
            let tall = (bottom - top) * scale / f32::from(cell.1.max(1)) <= f32::from(rows);
            wide && tall
        };
        let percent = zoom::STEPS
            .iter()
            .copied()
            .filter(|&p| p >= 100 && fits(p))
            .max()
            .unwrap_or(100);
        self.zoom = percent;
        let scale = layout::scale(size.w, cols, cell.0, percent);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "pixels on one page: small and not negative after the max"
        )]
        let pan = (left.max(0.0) * scale) as u32;
        self.pan = pan;
    }

    /// The answer's part for the lines found: their reference, their source and a few of their words.
    fn found(&self, page: usize, picked: &[usize], exact: bool) -> String {
        let quote = highlight::quote(self.page_lines(page), picked);
        let source = self.path.as_deref().and_then(|p| synctex::reference_for(p, &quote));
        let at = highlight::lines_ref(page, picked);
        // `≈`: the lines hold most of the words asked for, not the text itself.
        let found = if exact { "found" } else { "found≈" };
        match source {
            Some(src) => format!("{found} {at} → {src} \"{}\"", snippet(&quote)),
            None => format!("{found} {at} \"{}\"", snippet(&quote)),
        }
    }

    /// Keeps the words `asked` for, found in the lines `picked` of `page`, as the agent's highlight with `note` (empty: none)
    /// and `colour`. The same words take the new note and colour.
    fn mark(&mut self, page: usize, picked: Vec<usize>, asked: &str, note: &str, colour: Option<[u8; 3]>) -> String {
        let lines = self.page_lines(page);
        let from = picked.first().copied().unwrap_or(0);
        let quote = highlight::find_span(lines, asked, from)
            .map_or_else(|| highlight::quote(lines, &picked), |span| span.quote(lines));
        let note = (!note.trim().is_empty()).then(|| note.trim().to_owned());
        self.highlights
            .retain(|h| !(h.by_agent() && h.page == page && h.lines == picked && h.quote == quote));
        self.highlights.push(Highlight {
            page,
            lines: picked,
            quote,
            note: note.clone(),
            by: Some(highlight::AGENT.to_owned()),
            color: colour,
        });
        self.notice = note.map(|note| format!("agent: {note}"));
        self.after_notes_change("marked")
    }

    /// Removes the agent's highlights whose text holds `text` (all of them for an empty one).
    fn unmark(&mut self, text: &str) -> String {
        let before = self.highlights.len();
        self.highlights
            .retain(|h| !(h.by_agent() && (text.trim().is_empty() || highlight::holds(&h.quote, text))));
        match before - self.highlights.len() {
            0 => "no mark of yours holds that".into(),
            n => {
                // The note of a mark that went is not left on the hint row.
                if self.notice.as_deref().is_some_and(|said| said.starts_with("agent: ")) {
                    self.notice = None;
                }
                self.after_notes_change(&format!("unmarked {n}"))
            }
        }
    }

    /// Saves the notes file after a change of the highlights: `done`, or why it was not saved.
    fn after_notes_change(&mut self, done: &str) -> String {
        self.live_rev += 1;
        self.save_notes();
        match self.error.as_deref() {
            Some(e) if e.starts_with("not saved") => format!("{done}, {e}"),
            _ => done.to_owned(),
        }
    }

    /// What the screen shows: the page (in the head of the answer), the selection, a message of the hint row.
    fn screen(&self) -> String {
        let selected = self.selected_highlight().map_or_else(
            || "nothing selected".to_owned(),
            |h| {
                format!(
                    "selected {} \"{}\"",
                    highlight::lines_ref(h.page, &h.lines),
                    snippet(&h.quote)
                )
            },
        );
        match self.error.as_deref().or(self.notice.as_deref()) {
            Some(message) => format!("{selected} · says: {message}"),
            None => selected,
        }
    }

    /// The agent's own highlights in one line, from the page shown on and round: [`MARKS_LISTED`] of them, and where the next
    /// one is.
    fn agent_marks(&self) -> String {
        let here = self.page_ahead();
        let mut mine: Vec<&Highlight> = self.highlights.iter().filter(|h| h.by_agent()).collect();
        mine.sort_by_key(|h| (h.page < here, h.page, h.lines.first().copied()));
        let listed: Vec<String> = mine
            .iter()
            .take(MARKS_LISTED)
            .map(|h| {
                let at = highlight::lines_ref(h.page, &h.lines);
                match h.note.as_deref() {
                    Some(note) => format!("{at} \"{}\" ({note})", snippet(&h.quote)),
                    None => format!("{at} \"{}\"", snippet(&h.quote)),
                }
            })
            .collect();
        let list = listed.join("; ");
        match (mine.len(), mine.get(MARKS_LISTED)) {
            (0, _) => "no marks of yours".into(),
            (all, Some(next)) => {
                let left = all - MARKS_LISTED;
                format!("your {all} marks: {list}; {left} more, the next on p{}", next.page + 1)
            }
            (_, None) => format!("your marks: {list}"),
        }
    }
}

/// The rest of a command's name.
fn skip_word(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while chars.next_if(|c| c.is_alphabetic()).is_some() {}
}

/// LaTeX source as a page shows it, near enough to be found there: no commands, braces or comments.
pub(super) fn page_words(source: &str) -> String {
    let mut out = String::new();
    for line in source.lines() {
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '%' => break,
                '\\' => match chars.peek() {
                    Some(next) if next.is_alphabetic() => skip_word(&mut chars),
                    // `\%` is a percent sign; `\,`, `\;` and `\\` are space.
                    _ => out.extend(chars.next().filter(|next| !matches!(next, ',' | ';' | '\\'))),
                },
                '{' | '}' | '$' | '#' | '*' | '_' | '`' => {}
                '~' => out.push(' '),
                c => out.push(c),
            }
        }
        out.push(' ');
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first words of `quote`, with an ellipsis when there are more.
fn snippet(quote: &str) -> String {
    let words: Vec<&str> = quote.split_whitespace().collect();
    if words.len() <= SNIPPET_WORDS {
        words.join(" ")
    } else {
        format!("{}…", words[..SNIPPET_WORDS].join(" "))
    }
}
