//! The path line at the top of the tab that shows documents (pdf-agent, 2026-12-30; the operator: "a line where he writes or
//! pastes a path, presses Enter, and the document opens"). A click or `ctrl+l` gives it the keys; `Tab` completes the name
//! under the cursor, quotes, `~` and `file://` are taken as a paste has them, a path that is not there is said under the line,
//! and the files opened last are listed under it while it has the keys (`↑`/`↓` pick one).

use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::diagrams::is_image_file;
use super::document::typed_path;
use super::{SidePanel, ViewRequest, tab_file_type};
use crate::panel::files::render::{Edit, field, fit_left};
use crate::panel::side::files::fill_from;
use crate::panel::side::files::folders::{Folders, There};
use crate::text::slice_or_empty;
use crate::theme::{Theme, Token};

/// The line's name at its left, and the blank before each row under it.
const LABEL: &str = " open: ";
const INDENT: &str = "   ";
/// What is said of a folder that has not answered yet.
const SLOW: &str = "the disk does not answer yet: press it again";
/// How many files the list under the line keeps.
const RECENT: usize = 6;
/// The fewest body rows the line is drawn in: with fewer the view keeps them all.
const LINE_MIN_BODY: u16 = 8;
/// What the line says while it is empty and has no keys: the longest that fits the column, so no word is cut.
const PLACEHOLDERS: [&str; 4] = [
    "type or paste a path · ctrl+l",
    "type or paste a path",
    "type a path",
    "a path",
];

/// The line, its list of files opened last, and whether it has the keys.
#[derive(Default)]
pub struct PathLine {
    /// The folder a relative path is taken from: the session's.
    folder: PathBuf,
    /// Asks the disk off the screen's thread, as the Files tab does: a share that is gone would hold the keys.
    disk: Folders,
    edit: Edit,
    focused: bool,
    error: Option<String>,
    recent: Vec<PathBuf>,
    /// The file of the list `↑`/`↓` picked, while one is.
    picked: Option<usize>,
}

impl PathLine {
    /// Whether the line has the keys.
    #[must_use]
    pub fn focused(&self) -> bool {
        self.focused
    }

    /// Gives the line the keys (`true`) or takes them away.
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
        self.picked = None;
    }

    /// The folder a relative path is taken from.
    pub fn set_folder(&mut self, folder: PathBuf) {
        self.folder = folder;
    }

    /// Puts `path` first in the list of files opened last.
    pub fn remember(&mut self, path: &Path) {
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_path_buf());
        self.recent.truncate(RECENT);
    }

    /// The rows the line takes: itself, and while it has the keys what is listed under it.
    #[must_use]
    pub fn rows(&self) -> u16 {
        let under = usize::from(self.error.is_some()) + self.recent.len();
        1 + if self.focused {
            u16::try_from(under).unwrap_or(0)
        } else {
            0
        }
    }

    /// A key while the line has the keys. `Some(path)` is a file to open; the line gives the keys back then.
    pub fn key(&mut self, key: KeyEvent) -> Option<PathBuf> {
        self.error = None;
        match key.code {
            // `Esc` cancels: the typing goes, and the placeholder says again what the line is for.
            KeyCode::Esc => {
                self.set_focused(false);
                self.edit = Edit::default();
            }
            KeyCode::Enter => return self.open(),
            KeyCode::Tab => self.complete(),
            KeyCode::Down => self.pick(self.picked.map_or(0, |at| at + 1)),
            KeyCode::Up => self.pick(self.picked.unwrap_or(self.recent.len()).wrapping_sub(1)),
            _ => {
                self.edit.key(key);
                self.picked = None;
            }
        }
        None
    }

    /// Pasted text goes in at the cursor, one line of it.
    pub fn paste(&mut self, text: &str) {
        self.edit.paste(text);
        self.error = None;
    }

    /// `↑`/`↓`: the line takes the file `at` of the list; past either end nothing moves.
    fn pick(&mut self, at: usize) {
        if let Some(path) = self.recent.get(at) {
            self.edit = Edit::new(path.to_string_lossy());
            self.picked = Some(at);
        }
    }

    /// `Enter`: the file typed, when it is one the tabs open; else the reason, under the line.
    fn open(&mut self) -> Option<PathBuf> {
        if self.edit.text.trim().is_empty() {
            self.set_focused(false);
            return None;
        }
        let path = typed_path(&self.edit.text, &self.folder);
        // Only what answered that it is no folder is asked about here: it is a file, or nothing.
        let why = match self.disk.look(&path) {
            There::Yes => Some("a folder: Tab completes a name in it"),
            There::Asked | There::Silent => Some(SLOW),
            There::No if !path.is_file() => Some("no such file"),
            There::No if tab_file_type(&path).is_none() && !is_image_file(&path) => {
                Some("opens PDF files and pictures")
            }
            There::No => None,
        };
        self.error = why.map(str::to_owned);
        if why.is_some() {
            return None;
        }
        self.set_focused(false);
        self.edit = Edit::default();
        Some(path)
    }

    /// `Tab`: the name under the cursor completes as in the Files tab's path field.
    fn complete(&mut self) {
        let head = slice_or_empty(&self.edit.text, ..self.edit.at);
        let parent = head.rfind(['/', '\\']).map_or("", |at| slice_or_empty(head, ..=at));
        let folder = typed_path(parent, &self.folder);
        match self.disk.look(&folder) {
            There::Yes => fill_from(&mut self.edit, &folder),
            There::No => {}
            There::Asked | There::Silent => self.error = Some(SLOW.to_owned()),
        }
    }

    /// Draws the line in the first row of `area` and, while it has the keys, what is wrong and the files opened last under it.
    pub fn render(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let width = usize::from(area.width);
        let dim = theme.fg(Token::Dim);
        let accent = Style::new().fg(theme.color(Token::Accent));
        buf.set_stringn(area.x, area.y, LABEL, width, if self.focused { accent } else { dim });
        let room = width.saturating_sub(LABEL.len());
        let x = area.right() - u16::try_from(room).unwrap_or(0);
        if !self.focused {
            let fits = PLACEHOLDERS.iter().find(|p| p.chars().count() <= room);
            let shown = Some(self.edit.text.as_str()).filter(|text| !text.is_empty());
            buf.set_stringn(x, area.y, shown.or(fits.copied()).unwrap_or(""), room, dim);
            return;
        }
        field(
            buf,
            (x, area.y),
            room,
            &self.edit,
            (Token::Accent, Modifier::empty()),
            theme,
        );
        let error = self.error.iter().map(|e| (e.clone(), theme.fg(Token::Error)));
        // The path's end tells two files apart: a long one is cut at its start.
        let files = self.recent.iter().enumerate().map(|(i, path)| {
            let picked = theme.fg(Token::Text).bg(theme.color(Token::SelectedBg));
            let path = fit_left(&path.to_string_lossy(), width.saturating_sub(INDENT.len()));
            (path, if self.picked == Some(i) { picked } else { dim })
        });
        for (y, (text, style)) in (area.y..area.bottom()).skip(1).zip(error.chain(files)) {
            let row = format!("{INDENT}{text}");
            buf.set_stringn(area.x, y, format!("{row:width$}"), width, style);
        }
    }
}

impl SidePanel {
    /// Whether the path line is on the screen: the tab in front shows documents and the column is open.
    pub(super) fn line_shown(&self) -> bool {
        !self.shows_rail() && self.views.get(self.current).is_some_and(|view| view.shows_documents())
    }

    /// The path line, for the app: the folder it starts in, and the files opened.
    pub fn path_line_mut(&mut self) -> &mut PathLine {
        &mut self.path_line
    }

    /// Draws the path line at the top of `body` while it is shown, and returns the rows under it for the view.
    pub(super) fn draw_path_line(&mut self, body: Rect, buf: &mut Buffer, theme: &Theme) -> Rect {
        // A column too short for the line and a view under it keeps its rows for the view.
        if !self.line_shown() || body.height < LINE_MIN_BODY {
            self.line_area = Rect::default();
            return body;
        }
        let rows = self.path_line.rows().min(body.height - 3);
        self.line_area = Rect::new(body.x, body.y, body.width, rows);
        self.path_line.render(self.line_area, buf, theme);
        Rect::new(body.x, body.y + rows, body.width, body.height - rows)
    }

    /// A key for the path line: `ctrl+l` gives it the keys, and while it has them it takes every key. `None` when the
    /// key is not the line's.
    pub(super) fn path_line_key(&mut self, key: KeyEvent) -> Option<bool> {
        if !self.line_shown() {
            return None;
        }
        if self.path_line.focused() {
            if let Some(path) = self.path_line.key(key) {
                self.own_request = Some(ViewRequest::OpenFile { path });
            }
            return Some(true);
        }
        let ctrl_l = key.code == KeyCode::Char('l') && key.modifiers == KeyModifiers::CONTROL;
        ctrl_l.then(|| {
            self.path_line.set_focused(true);
            true
        })
    }

    /// A left click on the path line's rows: the line takes the keys, or a file listed under it opens.
    pub(super) fn path_line_click(&mut self, row: u16) {
        let line = &mut self.path_line;
        let above = 1 + usize::from(line.error.is_some());
        let at = usize::from(row - self.line_area.y).checked_sub(above);
        match at.and_then(|at| line.recent.get(at).cloned()) {
            Some(path) => {
                line.set_focused(false);
                self.own_request = Some(ViewRequest::OpenFile { path });
            }
            None => line.set_focused(true),
        }
    }

    /// Whether the path line has the keys.
    pub(super) fn line_has_keys(&self) -> bool {
        self.focused() && self.line_shown() && self.path_line.focused()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// A line whose disk answers at once, however busy the machine is.
    fn line() -> PathLine {
        PathLine {
            disk: Folders::instant(|path| Some(path.is_dir())),
            ..PathLine::default()
        }
    }

    fn typed(line: &mut PathLine, text: &str, cwd: &Path) -> Option<PathBuf> {
        line.set_folder(cwd.to_path_buf());
        line.paste(text);
        line.key(key(KeyCode::Enter))
    }

    #[test]
    fn enter_opens_a_pdf_typed_or_pasted_and_says_why_another_path_does_not_open() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = dir.path().join("My Report.pdf");
        std::fs::write(&pdf, b"%PDF").expect("written");
        std::fs::write(dir.path().join("notes.txt"), b"x").expect("written");
        let mut line = line();
        line.set_focused(true);
        assert_eq!(typed(&mut line, "nothere.pdf", dir.path()), None);
        assert_eq!(line.error.as_deref(), Some("no such file"));
        line.edit = Edit::default();
        assert_eq!(typed(&mut line, "notes.txt", dir.path()), None);
        assert_eq!(line.error.as_deref(), Some("opens PDF files and pictures"));
        line.edit = Edit::default();
        let url = format!("'file://{}'", pdf.to_string_lossy().replace(' ', "%20"));
        assert_eq!(typed(&mut line, &url, Path::new("/")), Some(pdf.clone()));
        assert!(!line.focused(), "the keys go back once the file opens");
        line.remember(&pdf);
        line.set_focused(true);
        line.key(key(KeyCode::Down));
        assert_eq!(line.key(key(KeyCode::Enter)), Some(pdf), "the list's file opens");
    }

    #[test]
    fn tab_completes_the_name_under_the_cursor() {
        let dir = tempfile::tempdir().expect("a temp dir");
        std::fs::create_dir(dir.path().join("thesis")).expect("made");
        std::fs::write(dir.path().join("thesis/report-final.pdf"), b"%PDF").expect("written");
        let mut line = line();
        line.set_folder(dir.path().to_path_buf());
        line.set_focused(true);
        line.paste("the");
        line.key(key(KeyCode::Tab));
        assert_eq!(
            line.edit.text, "thesis/",
            "a folder that is the only match gets its slash"
        );
        line.paste("rep");
        line.key(key(KeyCode::Tab));
        assert_eq!(line.edit.text, "thesis/report-final.pdf");
    }

    /// A narrow column gets a shorter placeholder, never a word cut in two.
    #[test]
    fn the_placeholder_is_the_longest_that_fits() {
        let line = line();
        for (width, want) in [
            (60, PLACEHOLDERS[0]),
            (35, PLACEHOLDERS[1]),
            (26, PLACEHOLDERS[2]),
            (14, PLACEHOLDERS[3]),
        ] {
            let area = Rect::new(0, 0, width, 1);
            let mut buf = Buffer::empty(area);
            line.render(area, &mut buf, &Theme::default());
            let row: String = (0..width).map(|x| buf[(x, 0)].symbol().to_owned()).collect();
            assert_eq!(row.trim_end(), format!(" open: {want}"), "at {width} columns");
        }
    }

    /// A share that is gone answers nothing: the keys go on, and the line says what to do.
    #[test]
    fn a_folder_that_does_not_answer_is_said_and_opens_nothing() {
        let mut line = PathLine {
            disk: Folders::instant(|_| None),
            ..PathLine::default()
        };
        line.set_focused(true);
        for code in [KeyCode::Enter, KeyCode::Tab] {
            line.edit = Edit::new("/share/report.pdf");
            assert_eq!(line.key(key(code)), None);
            assert_eq!(line.error.as_deref(), Some(SLOW), "{code:?}");
            assert_eq!(line.edit.text, "/share/report.pdf", "the typing stays");
        }
    }

    /// The line drawn on `rows` rows of 30 columns: its text and its cells.
    fn drawn(line: &PathLine, rows: u16) -> (Vec<String>, Buffer) {
        let area = Rect::new(0, 0, 30, rows);
        let mut buf = Buffer::empty(area);
        line.render(area, &mut buf, &Theme::default());
        let text = |y| (0..30).map(|x| buf[(x, y)].symbol().to_owned()).collect::<String>();
        ((0..rows).map(|y| text(y).trim_end().to_owned()).collect(), buf)
    }

    #[test]
    fn the_arrows_pick_a_file_of_the_list_and_stop_at_its_ends() {
        let mut line = line();
        line.set_focused(true);
        line.key(key(KeyCode::Up));
        assert_eq!(line.edit.text, "", "nothing opened yet");
        for file in ["/d/c.pdf", "/d/b.pdf", "/d/a.pdf"] {
            line.remember(Path::new(file));
        }
        for (code, want) in [
            (KeyCode::Down, "/d/a.pdf"),
            (KeyCode::Down, "/d/b.pdf"),
            (KeyCode::Up, "/d/a.pdf"),
            (KeyCode::Up, "/d/a.pdf"),
            (KeyCode::Down, "/d/b.pdf"),
            (KeyCode::Down, "/d/c.pdf"),
            (KeyCode::Down, "/d/c.pdf"),
        ] {
            line.key(key(code));
            assert_eq!(line.edit.text, want, "{code:?}");
        }
        // A letter typed is a path of its own: the arrows start again, `↑` from the end.
        line.key(key(KeyCode::Char('x')));
        assert_eq!((line.edit.text.as_str(), line.picked), ("/d/c.pdfx", None));
        line.remember(Path::new("/d/new.pdf"));
        line.key(key(KeyCode::Up));
        assert_eq!(line.edit.text, "/d/c.pdf", "the last one");
    }

    #[test]
    fn with_the_keys_the_line_shows_its_cursor_what_is_wrong_and_the_files_with_the_picked_one_marked() {
        let mut line = line();
        line.remember(Path::new("/a/long/folder/with/names/report.pdf"));
        line.remember(Path::new("/d/a.pdf"));
        line.paste("nothere.pdf");
        assert_eq!(
            drawn(&line, 1).0,
            [" open: nothere.pdf"],
            "without the keys the typing stays"
        );
        line.set_focused(true);
        line.key(key(KeyCode::Enter));
        assert_eq!(line.rows(), 4);
        let (rows, _) = drawn(&line, 4);
        assert_eq!(rows[0], format!(" open: [{:21}]", "nothere.pdf"));
        assert_eq!(rows[1..3], ["   no such file", "   /d/a.pdf"]);
        assert!(
            rows[3].starts_with("   …") && rows[3].ends_with("names/report.pdf"),
            "{rows:?}"
        );
        assert_eq!(rows[3].chars().count(), 30, "cut to the column");
        line.key(key(KeyCode::Down));
        assert_eq!(line.rows(), 3, "a key takes the reason away");
        let (rows, buf) = drawn(&line, 3);
        assert_eq!(rows[1], "   /d/a.pdf");
        let picked = Theme::default().color(Token::SelectedBg);
        assert_eq!((buf[(29, 1)].bg == picked, buf[(29, 2)].bg == picked), (true, false));
        line.set_focused(false);
        assert_eq!(drawn(&line, 3).0[1..], ["", ""], "the list goes with the keys");
    }

    #[test]
    fn the_list_keeps_the_last_files_opened_newest_first_once_each() {
        let mut line = line();
        for n in 0..8 {
            line.remember(Path::new(&format!("/d/{n}.pdf")));
        }
        line.remember(Path::new("/d/5.pdf"));
        assert_eq!(line.recent.len(), RECENT);
        assert_eq!(line.recent[0], Path::new("/d/5.pdf"));
        assert_eq!(line.recent[1], Path::new("/d/7.pdf"));
        assert_eq!(line.rows(), 1, "the list shows only while the line has the keys");
        line.set_focused(true);
        assert_eq!(line.rows(), 1 + 6);
    }
}

#[cfg(test)]
mod panel_tests {
    use std::path::Path;
    use std::time::Instant;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    use crate::panel::side::diagrams::DiagramsView;
    use crate::panel::side::files::folders::Folders;
    use crate::panel::side::{MouseOutcome, SidePanel, SideView, SlashRoute, ViewRequest};
    use crate::theme::Theme;

    fn draw(panel: &mut SidePanel) -> Vec<String> {
        let area = Rect::new(0, 0, 60, 16);
        let mut buf = Buffer::empty(area);
        panel.render(area, &mut buf, &Theme::default(), Instant::now());
        (0..area.height)
            .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol().to_owned()).collect())
            .collect()
    }

    /// The tab that shows documents has the path line at its top; `ctrl+l` gives it the keys, a typed path and `Enter`
    /// ask the app to open the file, and the line gives the keys back.
    #[test]
    fn the_documents_tab_opens_a_path_typed_in_its_top_line() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = dir.path().join("report.pdf");
        std::fs::write(&pdf, b"%PDF").expect("written");
        let mut panel = SidePanel::new(vec![Box::new(DiagramsView::default()) as Box<dyn SideView>], true);
        panel.path_line_mut().disk = Folders::instant(|path| Some(path.is_dir()));
        panel.path_line_mut().set_folder(dir.path().to_path_buf());
        let rows = draw(&mut panel);
        assert!(rows[2].contains("open: type or paste a path"), "{rows:#?}");
        panel.set_focused(true);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(panel.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)));
        assert!(panel.takes_text(), "the line has the keys");
        for c in "rep".chars() {
            assert!(panel.handle_key(key(KeyCode::Char(c))));
        }
        assert!(panel.handle_key(key(KeyCode::Tab)));
        assert!(panel.handle_key(key(KeyCode::Enter)));
        assert_eq!(panel.take_request(), Some(ViewRequest::OpenFile { path: pdf }));
        assert!(!panel.takes_text(), "the keys go back to the tab");
        // `Esc` cancels what was typed: the line says again what it is for.
        assert!(panel.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)));
        assert!(panel.handle_key(key(KeyCode::Char('x'))));
        assert!(panel.handle_key(key(KeyCode::Esc)));
        assert!(
            draw(&mut panel)[2].contains("type or paste a path"),
            "the placeholder is back"
        );
    }

    fn panel_with(files: &[&str]) -> SidePanel {
        let mut panel = SidePanel::new(vec![Box::new(DiagramsView::default()) as Box<dyn SideView>], true);
        for file in files {
            panel.path_line_mut().remember(Path::new(file));
        }
        panel
    }

    /// The view keeps three rows under the line and its list, and all of them in a column too short for both.
    #[test]
    fn a_short_column_keeps_rows_for_the_view() {
        let mut panel = panel_with(&["/1.pdf", "/2.pdf", "/3.pdf", "/4.pdf", "/5.pdf", "/6.pdf"]);
        panel.path_line_mut().set_focused(true);
        let mut rows = |height| {
            let body = Rect::new(0, 0, 40, height);
            panel.draw_path_line(body, &mut Buffer::empty(body), &Theme::default())
        };
        assert_eq!(rows(7), Rect::new(0, 0, 40, 7));
        assert_eq!(rows(8), Rect::new(0, 5, 40, 3));
        assert_eq!(rows(20), Rect::new(0, 7, 40, 13));
    }

    #[test]
    fn a_click_on_the_line_gives_it_the_keys_and_one_on_a_file_under_it_opens_that_file() {
        let mut panel = panel_with(&["/d/old.pdf", "/d/new.pdf"]);
        draw(&mut panel);
        let click = |panel: &mut SidePanel, row| {
            let ev = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 12,
                row,
                modifiers: KeyModifiers::NONE,
            };
            assert_eq!(panel.handle_mouse(ev), MouseOutcome::Consumed);
        };
        click(&mut panel, 2);
        panel.set_focused(true);
        assert!(panel.takes_text(), "the line has the keys");
        assert_eq!(panel.slash_route(), SlashRoute::View, "a / belongs to the path");
        panel.path_line_mut().error = Some("no such file".into());
        let rows = draw(&mut panel);
        assert!(
            rows[4].contains("/d/new.pdf") && rows[5].contains("/d/old.pdf"),
            "{rows:#?}"
        );
        click(&mut panel, 3);
        assert_eq!(panel.take_request(), None, "the reason is no file");
        click(&mut panel, 5);
        let path = "/d/old.pdf".into();
        assert_eq!(panel.take_request(), Some(ViewRequest::OpenFile { path }));
        assert!(!panel.takes_text(), "the keys go back to the tab");
    }
}
