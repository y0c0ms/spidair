//! The Notes tab's app side: a note opens in the main area's edit pane — File mode, Edit focus, the note's title in
//! the pane's title row — without the side column leaving Notes, and the review example can point the tab at any notes
//! folder. The pane itself is [`crate::panel::edit`]; this module is only the wiring its `enter` asks for.
//!
//! `space` on a checkbox line flips it in the pane's buffer (see `EditView::toggle_checkbox`), and `ctrl+s` writes the
//! file; the Notes tab sees the new hint on its next scan, so nothing here has to tell it.

use std::path::PathBuf;
use std::time::Instant;

use super::App;
use crate::panel::side::notes::NotesView;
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
    fn app_with(dir: &std::path::Path) -> App {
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
}
