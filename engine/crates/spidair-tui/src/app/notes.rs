//! The Notes tab's app side: a note opens in the main area's edit pane — File mode, Edit focus, the note's title in
//! the pane's title row — without the side column leaving Notes, and the review example can point the tab at any notes
//! folder. The pane itself is [`crate::panel::edit`]; this module is only the wiring its `enter` asks for.
//!
//! `space` on a checkbox line flips it in the pane's buffer (see `EditView::toggle_checkbox`), and `ctrl+s` writes the
//! file; the Notes tab sees the new hint on its next scan, so nothing here has to tell it.

use std::path::{Path, PathBuf};
use std::time::Instant;

use super::App;
use crate::panel::side::notes::NotesView;
use crate::panel::tabs::Current;
use crate::widgets::Level;

impl App {
    /// Ctrl+N from anywhere but the edit pane: shows the Notes tab and opens its new-note row. The tab keeps the keys
    /// so the title is typed into that row, never into the prompt; a session with no notes folder says so instead.
    pub(super) fn new_note(&mut self, now: Instant) {
        self.side.set_collapsed(false);
        self.select_view("notes");
        let opened = self.side.view_mut::<NotesView>().is_some_and(NotesView::new_note);
        if opened {
            self.side.set_focused(true);
            self.dirty = true;
        } else {
            self.widgets
                .notify("No notes folder for this session", Level::Info, now);
        }
    }

    /// The Notes tab renamed `from` to `to`: a tab of the old file would save the note a second time under its old name,
    /// so it goes, and the pane on show opens the new file. A tab with unsaved text is left as it is.
    pub(super) fn follow_renamed_note(&mut self, from: &Path, to: PathBuf, title: String, now: Instant) {
        if !self.edit.has(from) || self.edit.is_dirty(from) {
            return;
        }
        let shown = self.main_view() == &Current::File(from.to_path_buf());
        let typing_in_the_tab = self.side.focused();
        self.close_file_tab(from, Current::Agent);
        if shown {
            self.open_note(to, title, now);
        }
        // The keys stay with the Notes tab, where the rename was typed.
        if typing_in_the_tab {
            self.side.set_focused(true);
            self.edit.blur();
        }
    }

    /// Points the Notes tab at `dir` (the notes folder itself, `<cwd>/.spidair/notes`), expands the column and shows
    /// the tab. The review example's `--notes <dir>` uses this; the app itself goes through [`App::with_session_cwd`].
    #[must_use]
    pub fn with_notes_dir(mut self, dir: PathBuf) -> Self {
        if let Some(notes) = self.side.view_mut::<NotesView>() {
            notes.set_dir(dir);
        }
        self.side.set_collapsed(false);
        self.select_view("notes");
        self.dirty = true;
        self
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, Instant};

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::panel::edit::Mode;
    use crate::panel::notes::store;
    use crate::theme::Theme;

    const WIDTH: u16 = 160;
    const HEIGHT: u16 = 30;

    /// The screen as text, trailing blanks trimmed.
    fn screen(app: &mut App) -> String {
        let mut term = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("test terminal");
        term.draw(|frame| app.draw(frame)).expect("draw");
        let buf = term.backend().buffer();
        (0..HEIGHT)
            .map(|y| {
                let row: String = (0..WIDTH).map(|x| buf[(x, y)].symbol()).collect();
                row.trim_end().to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Ticks and draws until `done` holds: the store scans on its own thread. Returns the last frame drawn.
    fn wait_for(app: &mut App, done: impl Fn(&App, &str) -> bool) -> String {
        for _ in 0..600 {
            app.tick(Instant::now());
            let drawn = screen(app);
            if done(app, &drawn) {
                return drawn;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let drawn = screen(app);
        panic!("the app never reached the wanted state:\n{drawn}");
    }

    fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
        app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now());
    }

    /// A session folder whose notes folder holds `notes` (file name, text).
    fn session(notes: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let folder = store::notes_dir(dir.path());
        fs::create_dir_all(&folder).expect("mkdir");
        for (name, text) in notes {
            fs::write(folder.join(name), text).expect("write");
        }
        dir
    }

    /// An app on that note folder, the Notes tab current and focused, the column drawn once.
    fn app_with(dir: &Path) -> App {
        let mut app = App::new(Theme::default()).with_notes_dir(store::notes_dir(dir));
        screen(&mut app);
        // `alt+5` hands the focused Notes tab its keys (enter, n, d).
        key(&mut app, KeyCode::Char('5'), KeyModifiers::ALT);
        app
    }

    /// The Notes tab's titles, as the app is showing them.
    fn titles(app: &App) -> Vec<String> {
        app.side
            .view::<NotesView>()
            .map(|view| view.titles().iter().map(|title| (*title).to_owned()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn enter_opens_the_note_in_the_edit_pane_under_its_title_and_the_tab_stays() {
        let dir = session(&[("buy-milk.md", "# Buy Milk\n- [ ] milk\n")]);
        let mut app = app_with(dir.path());
        let drawn = wait_for(&mut app, |app, _| !titles(app).is_empty());
        assert!(drawn.contains("Buy Milk"), "the list shows the note:\n{drawn}");

        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);

        assert!(app.edit.is_open(), "the pane opened on the note");
        assert_eq!(app.edit.mode(), Mode::File, "a note is its own file, not a diff");
        assert!(app.edit.titled(), "the pane shows the note's title");
        let path = store::notes_dir(dir.path()).join("buy-milk.md");
        assert_eq!(app.edit.path(), Some(path.as_path()));
        assert_eq!(app.side.current_id(), Some("notes"), "the side column stays on Notes");
    }

    #[test]
    fn space_flips_a_checkbox_in_the_pane_and_ctrl_s_lands_in_the_file_and_the_hint() {
        let dir = session(&[("errands.md", "# Errands\n- [ ] milk\n- [ ] rent\n")]);
        let mut app = app_with(dir.path());
        wait_for(&mut app, |app, _| !titles(app).is_empty());
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let note = store::notes_dir(dir.path()).join("errands.md");
        // The pane reads the file on its own thread: its second numbered line is the first box.
        wait_for(&mut app, |_, drawn| drawn.contains("2 - [ ] milk"));

        // The cursor starts on the heading; one Down puts it on the first box.
        key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        key(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);

        wait_for(&mut app, |_, _| {
            fs::read_to_string(&note).is_ok_and(|text| text.contains("- [x] milk"))
        });
        // The tab's hint is the next open item, found by the store's own scan of the saved file.
        let drawn = wait_for(&mut app, |app, _| {
            app.side
                .view::<NotesView>()
                .is_some_and(|view| view.hints() == [Some("rent")])
        });
        assert!(drawn.contains("rent"), "the hint follows the save:\n{drawn}");
    }

    #[test]
    fn the_legacy_file_is_imported_as_one_note_and_left_in_place() {
        let dir = tempfile::tempdir().expect("tempdir");
        let legacy = dir.path().join(store::DIR).join(store::LEGACY);
        fs::create_dir_all(legacy.parent().expect("parent")).expect("mkdir");
        let text = "- [ ] ship the notes tab\n- [ ] tell the agent\n";
        fs::write(&legacy, text).expect("write");

        let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
        app.select_view("notes");
        screen(&mut app);
        let drawn = wait_for(&mut app, |app, _| !titles(app).is_empty());
        assert!(
            drawn.contains("imported notes.md as one note"),
            "the import is said once:\n{drawn}"
        );
        assert_eq!(
            fs::read_to_string(&legacy).expect("read"),
            text,
            "the legacy file stays"
        );
        let folder = store::notes_dir(dir.path());
        let names: Vec<String> = fs::read_dir(&folder)
            .expect("read dir")
            .filter_map(|entry| entry.ok().map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect();
        assert_eq!(names, ["ship-the-notes-tab.md"], "one note was written: {names:?}");
    }

    /// The titles of the files in the note folder, sorted by file name.
    fn files(dir: &Path) -> Vec<(String, String)> {
        let mut files: Vec<(String, String)> = fs::read_dir(store::notes_dir(dir))
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_file())
            .map(|entry| {
                let text = fs::read_to_string(entry.path()).expect("read");
                (entry.file_name().to_string_lossy().into_owned(), text)
            })
            .collect();
        files.sort();
        files
    }

    #[test]
    fn renaming_an_open_note_never_leaves_two_notes() {
        let dir = session(&[("buy-milk.md", "# Buy Milk\n- [ ] milk\n")]);
        let mut app = app_with(dir.path());
        wait_for(&mut app, |app, _| !titles(app).is_empty());
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        wait_for(&mut app, |_, drawn| drawn.contains("2 - [ ] milk"));
        // An unsaved change, then a rename in the Notes tab: refused, the row stays open.
        key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        // Out of the pane (stop editing, back to the prompt), then to the Notes tab.
        let to_notes = |app: &mut App| {
            key(app, KeyCode::Esc, KeyModifiers::NONE);
            key(app, KeyCode::Esc, KeyModifiers::NONE);
            key(app, KeyCode::Char('5'), KeyModifiers::ALT);
        };
        to_notes(&mut app);
        key(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);
        key(&mut app, KeyCode::End, KeyModifiers::NONE);
        for c in " now".chars() {
            key(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let drawn = wait_for(&mut app, |_, drawn| drawn.contains("ctrl+s first"));
        assert_eq!(files(dir.path())[0].0, "buy-milk.md", "nothing moved:\n{drawn}");
        key(&mut app, KeyCode::Esc, KeyModifiers::NONE);

        // Saved, the rename goes through, and the pane shows the new file.
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        key(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
        key(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
        wait_for(&mut app, |app, _| !app.edit.dirty());
        to_notes(&mut app);
        key(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);
        key(&mut app, KeyCode::End, KeyModifiers::NONE);
        for c in " now".chars() {
            key(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let new = store::notes_dir(dir.path()).join("buy-milk-now.md");
        wait_for(&mut app, |app, drawn| {
            app.edit.path() == Some(new.as_path()) && drawn.contains("- [x] milk")
        });
        assert!(app.side.focused(), "the keys stay with the Notes tab");
        assert_eq!(
            app.edit.paths().collect::<Vec<_>>(),
            [new.as_path()],
            "no tab of the old file"
        );
        assert_eq!(
            files(dir.path()),
            [("buy-milk-now.md".to_owned(), "# Buy Milk now\n- [x] milk\n".to_owned())]
        );
    }

    /// A tab with unsaved text keeps it whatever the folder did, and a note that is not open opens nothing.
    #[test]
    fn a_renamed_note_never_drops_unsaved_text_or_opens_a_closed_note() {
        let dir = session(&[("buy-milk.md", "# Buy Milk\n- [ ] milk\n")]);
        let mut app = app_with(dir.path());
        wait_for(&mut app, |app, _| !titles(app).is_empty());
        let note = store::notes_dir(dir.path()).join("buy-milk.md");
        let other = store::notes_dir(dir.path()).join("other.md");
        app.follow_renamed_note(&note, other.clone(), "Other".into(), Instant::now());
        assert!(!app.edit.is_open(), "a note that is not open stays closed");
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        wait_for(&mut app, |_, drawn| drawn.contains("2 - [ ] milk"));
        key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        key(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
        app.follow_renamed_note(&note, other, "Other".into(), Instant::now());
        assert_eq!(app.edit.path(), Some(note.as_path()));
        assert!(app.edit.dirty(), "the typed change is still there");
    }
}
