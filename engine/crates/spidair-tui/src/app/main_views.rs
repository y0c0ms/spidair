//! The main area's views in the app: which one is on (the Agent's transcript, a file's edit pane, a subagent run's
//! transcript, a proposed plan), the tab strip above them, the key that cycles them and the clicks on the strip.
//!
//! [`crate::panel::tabs::Tabs`] holds the model — the view on show, the run tabs, and whether the strip shows at all —
//! and this module is the app's half of it: showing a view (the edit pane's own files come from
//! [`EditViews`](crate::panel::edit::EditViews), which keeps one buffer per open file; a run's transcript is in
//! [`super::run_tab`]), closing a tab (asking first when a file's buffer is dirty, the same way every other open asks), and
//! the clicks. Every path that opens a file — `/edit`, the Files tab's `enter`, the Git tab's `enter`, a note, a tab
//! click — goes through [`App::show_main`], so the pane, the tab strip and the keys never disagree.

use std::path::Path;
use std::time::Instant;

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Position;

use super::{App, Reply};
use crate::dialog::{Confirm, Dialog};
use crate::panel::tabs::{self, Current};

impl App {
    /// The view the main area shows.
    #[must_use]
    pub fn main_view(&self) -> &Current {
        self.tabs.current()
    }

    /// The main area's views and their tab strip (see [`crate::panel::tabs`]).
    #[must_use]
    pub fn tabs(&self) -> &tabs::Tabs {
        &self.tabs
    }

    /// Shows `view` in the main area: the Agent's transcript, a file's edit pane (it must have a tab) or a run's
    /// transcript, read up to date. The other main views are closed, keeping whatever they held (an unsaved buffer
    /// stays in its tab). A find bar on the view it leaves is closed: its highlights belong to that view.
    pub(super) fn show_main(&mut self, view: Current) {
        match &view {
            Current::Agent => self.edit.hide_all(),
            Current::Plan => {
                if self.plan_view.is_none() {
                    return;
                }
                self.edit.hide_all();
            }
            Current::File(path) => {
                if !self.edit.show(path) {
                    return;
                }
            }
            Current::Run(id) => {
                if !self.tabs.runs().iter().any(|run| &run.id == id) {
                    return;
                }
                self.edit.hide_all();
                self.sync_run(id, Instant::now());
            }
        }
        if self.main_view() != &view {
            self.close_find();
            // Its rows are another view's now: the highlight would cover, and a release copy, the wrong text.
            self.selection = None;
        }
        if matches!(view, Current::File(_) | Current::Run(_)) {
            self.side.step_aside();
        }
        self.tabs.set_current(view);
        self.dirty = true;
    }

    /// `alt+m`: the next main view, wrapping, exactly like a click on the next tab (the Agent is one of them, so the
    /// key walks back to the transcript).
    pub(super) fn cycle_main_view(&mut self) {
        let next = self.tabs.next(&self.edit);
        self.show_main(next);
    }

    /// The index of the tab a click selects, then shows it: the tab strip's click, and the rail's main-view icons.
    pub(super) fn select_tab(&mut self, index: usize) {
        let slots = self.tabs.items(&self.edit);
        let Some(slot) = slots.get(index) else {
            return;
        };
        let view = slot.view.clone();
        self.show_main(view);
    }

    /// Closes the tab at `index`: a dirty file's buffer is asked about first (the same confirm every other open asks),
    /// the Agent's tab never closes, and the view left on show is the tab before the closed one, else the one after
    /// it, else the Agent.
    pub(super) fn close_tab(&mut self, index: usize) {
        let slots = self.tabs.items(&self.edit);
        let Some(slot) = slots.get(index) else {
            return;
        };
        if !slot.closable {
            return;
        }
        let next = self.tabs.neighbour(&slots, index);
        match slot.view.clone() {
            Current::File(path) => {
                if self.edit.is_dirty(&path) {
                    let what = self.edit.display_path(&path);
                    let confirm = Confirm::new_default_no(
                        "Discard the changes?",
                        format!("Discard the changes to {what} and close it?"),
                    );
                    self.dialogs
                        .push_back((Dialog::Confirm(confirm), Reply::CloseTab(path)));
                    self.dirty = true;
                    return;
                }
                self.close_file_tab(&path, next);
            }
            Current::Run(id) => {
                let was_current = self.main_view() == &Current::Run(id.clone());
                self.tabs.close_run(&id);
                self.close_run_view(&id);
                if was_current {
                    self.show_main(next);
                }
                self.dirty = true;
            }
            Current::Plan => {
                let was_current = self.main_view() == &Current::Plan;
                self.drop_plan();
                if was_current {
                    self.show_main(next);
                }
                self.dirty = true;
            }
            Current::Agent => {}
        }
    }

    /// Closes `path`'s tab for good (its buffer with it) and shows `next` when it was the view on show.
    pub(super) fn close_file_tab(&mut self, path: &Path, next: Current) {
        let was_current = self.main_view() == &Current::File(path.to_path_buf());
        self.edit.close_tab(path);
        if was_current {
            self.show_main(next);
        }
        self.dirty = true;
    }

    /// A click on the tab strip (drawn last frame): the tab under it is shown, its `×` (or a middle click on the tab)
    /// closes it. True when the press was the strip's, so nothing else takes it.
    pub(super) fn tabs_mouse(&mut self, m: MouseEvent) -> bool {
        // A drag that began elsewhere keeps its moves and its release when it crosses the strip: swallowed here, the
        // scrollbar or a divider stayed grabbed.
        let dragging = matches!(m.kind, MouseEventKind::Drag(_) | MouseEventKind::Up(_));
        let pos = Position::new(m.column, m.row);
        if dragging || self.tabs_area.width == 0 || !self.tabs_area.contains(pos) {
            return false;
        }
        let Some(hit) = self.tabs.hit(pos) else {
            return true; // the strip's own row, beside the tabs: nothing else takes the click
        };
        match (m.kind, hit) {
            (MouseEventKind::Down(MouseButton::Left), tabs::Hit::Select(i)) => self.select_tab(i),
            (MouseEventKind::Down(MouseButton::Left), tabs::Hit::Close(i))
            | (MouseEventKind::Down(MouseButton::Middle), tabs::Hit::Select(i)) => self.close_tab(i),
            _ => {}
        }
        self.dirty = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use spidair_subagents::{RunNode, RunStatus};

    use super::*;
    use crate::app::UiRequest;
    use crate::theme::Theme;

    const SCREEN: (u16, u16) = (100, 30);

    fn app_in(dir: &Path) -> App {
        App::new(Theme::default()).with_session_cwd(dir.to_path_buf())
    }

    /// The whole screen, trailing blanks trimmed, one line per row.
    fn screen(app: &mut App) -> Vec<String> {
        let (width, height) = SCREEN;
        let mut term = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        term.draw(|frame| app.draw(frame)).expect("draw");
        let buf = term.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    /// The main area's first row: the tab strip, when it is drawn.
    fn strip(app: &mut App) -> String {
        screen(app).first().cloned().unwrap_or_default()
    }

    fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
        app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now());
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            key(app, KeyCode::Char(c), KeyModifiers::NONE);
        }
    }

    /// `/edit <path>` typed into the prompt and submitted, with a frame drawn after it (the strip's click rectangles
    /// come from a draw). A file that is open holds the keys, so esc gives them back to the prompt first — once per
    /// stage (EDIT and then VIEW).
    fn open_with(app: &mut App, path: &Path) {
        for _ in 0..3 {
            if !app.edit.is_focused() {
                break;
            }
            key(app, KeyCode::Esc, KeyModifiers::NONE);
        }
        app.handle_ui(
            UiRequest::PrefillEditor(format!("/edit {}", path.display())),
            Instant::now(),
        );
        key(app, KeyCode::Enter, KeyModifiers::NONE);
        screen(app);
        settle(app);
    }

    fn click(app: &mut App, column: u16, row: u16) {
        app.handle_terminal(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }),
            Instant::now(),
        );
    }

    /// Ticks the app until the file on show has been read (the read runs on a thread of the pane's own).
    fn settle(app: &mut App) {
        let start = Instant::now();
        while !app.edit.is_loaded() {
            app.tick(Instant::now());
            assert!(
                start.elapsed() < std::time::Duration::from_secs(10),
                "the file was never read"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// A folder with `a.txt` and `b.txt`, and an app on it.
    fn two_files() -> (tempfile::TempDir, PathBuf, PathBuf, App) {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        fs::write(&a, "one\n").expect("write");
        fs::write(&b, "bee\n").expect("write");
        let app = app_in(dir.path());
        (dir, a, b, app)
    }

    #[test]
    fn a_second_view_puts_the_strip_up_and_every_file_keeps_its_own_buffer() {
        let (_dir, a, b, mut app) = two_files();
        assert!(!strip(&mut app).contains("Agent"), "only the Agent: no strip");

        open_with(&mut app, &b);
        let row = strip(&mut app);
        assert!(row.contains("Agent"), "the strip is up: {row:?}");
        assert!(row.contains("b.txt"), "{row:?}");
        assert_eq!(app.main_view(), &Current::File(b.clone()));

        // Another file is another tab; going back to the first one finds the text typed into it.
        open_with(&mut app, &a);
        let row = strip(&mut app);
        assert!(row.contains("b.txt") && row.contains("a.txt"), "{row:?}");
        type_text(&mut app, "i!");
        assert!(app.edit.dirty(), "the buffer took the text");
        // The first file's tab is the second one: its chip starts after ` Agent │ `.
        let tab = app
            .tabs()
            .items(&app.edit)
            .iter()
            .position(|slot| slot.view == Current::File(b.clone()))
            .expect("b.txt's tab");
        let chip = app
            .tabs()
            .hits()
            .iter()
            .find(|(_, hit)| *hit == tabs::Hit::Select(tab))
            .map(|(rect, _)| *rect)
            .expect("the tab's rectangle");
        click(&mut app, chip.x + 1, chip.y);
        assert_eq!(app.main_view(), &Current::File(b.clone()), "the click switched");
        assert!(
            app.edit.is_open() && app.edit.is_focused(),
            "and gave the pane the keys"
        );
        // Back to the file with the unsaved text: it is still there, and its tab says so.
        let row = strip(&mut app);
        assert!(row.contains("a.txt •"), "the dirty mark: {row:?}");
        open_with(&mut app, &a);
        assert!(app.edit.dirty(), "the other tab kept its text");
    }

    #[test]
    fn the_cross_closes_a_clean_tab_and_asks_before_a_dirty_one() {
        let (_dir, a, b, mut app) = two_files();
        open_with(&mut app, &a);
        open_with(&mut app, &b);
        type_text(&mut app, "i!");
        assert!(app.edit.dirty());

        // The `×` of b.txt's tab: b is the view on show and its buffer is dirty, so the operator is asked first.
        let tab = app
            .tabs()
            .items(&app.edit)
            .iter()
            .position(|slot| slot.view == Current::File(b.clone()))
            .expect("b.txt's tab");
        let cross = app
            .tabs()
            .hits()
            .iter()
            .find(|(_, hit)| *hit == tabs::Hit::Close(tab))
            .map(|(rect, _)| *rect)
            .expect("the cross's rectangle");
        click(&mut app, cross.x, cross.y);
        assert_eq!(app.dialogs(), 1, "a dirty tab asks first");
        assert!(app.edit.has(&b), "the tab is still there");
        // No keeps both.
        key(&mut app, KeyCode::Char('n'), KeyModifiers::NONE);
        assert!(app.edit.has(&b) && app.edit.dirty());
        // Yes drops the tab and its buffer, and the tab before it is on show.
        click(&mut app, cross.x, cross.y);
        key(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(!app.edit.has(&b), "the tab is gone");
        assert_eq!(app.main_view(), &Current::File(a.clone()), "the tab before it");
        let row = strip(&mut app);
        assert!(!row.contains("b.txt"), "{row:?}");
        assert!(row.contains("a.txt"), "{row:?}");
    }

    #[test]
    fn a_clean_tab_closes_at_once_and_the_agent_is_back_when_nothing_is_left() {
        let (_dir, a, _b, mut app) = two_files();
        open_with(&mut app, &a);
        assert_eq!(app.main_view(), &Current::File(a.clone()));
        let tab = 1; // the Agent is 0, a.txt is 1
        let cross = app
            .tabs()
            .hits()
            .iter()
            .find(|(_, hit)| *hit == tabs::Hit::Close(tab))
            .map(|(rect, _)| *rect)
            .expect("the cross");
        click(&mut app, cross.x, cross.y);
        assert!(app.dialogs() == 0, "a clean buffer is no question");
        assert!(!app.edit.has(&a));
        assert_eq!(app.main_view(), &Current::Agent);
        assert!(!app.edit.is_open());
        // The strip stays up (a second view was opened in this session).
        assert!(strip(&mut app).contains("Agent"));
    }

    #[test]
    fn a_middle_click_closes_a_file_tab_and_the_agent_never_closes() {
        let (_dir, a, _b, mut app) = two_files();
        open_with(&mut app, &a);
        let chip = app
            .tabs()
            .hits()
            .iter()
            .find(|(_, hit)| *hit == tabs::Hit::Select(1))
            .map(|(rect, _)| *rect)
            .expect("the tab's rectangle");
        app.handle_terminal(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Middle),
                column: chip.x + 1,
                row: chip.y,
                modifiers: KeyModifiers::NONE,
            }),
            Instant::now(),
        );
        assert!(!app.edit.has(&a), "the middle click closed the tab");

        let agent = app
            .tabs()
            .hits()
            .iter()
            .find(|(_, hit)| *hit == tabs::Hit::Select(0))
            .map(|(rect, _)| *rect);
        if let Some(agent) = agent {
            click(&mut app, agent.x, agent.y);
            assert_eq!(app.main_view(), &Current::Agent);
        }
        // The Agent's tab has no cross, whatever is clicked on it.
        assert!(
            !app.tabs()
                .hits()
                .iter()
                .any(|(_, hit)| matches!(hit, tabs::Hit::Close(0))),
            "the Agent never closes"
        );
    }

    #[test]
    fn alt_m_cycles_the_main_views_and_the_agent_is_one_of_them() {
        let (_dir, a, _b, mut app) = two_files();
        open_with(&mut app, &a);
        // The prompt does not have to be left first: alt+m is the app's key.
        key(&mut app, KeyCode::Char('m'), KeyModifiers::ALT);
        assert_eq!(app.main_view(), &Current::Agent, "the Agent comes after the only file");
        key(&mut app, KeyCode::Char('m'), KeyModifiers::ALT);
        assert_eq!(app.main_view(), &Current::File(a.clone()));
        assert!(app.edit.is_focused(), "the pane takes the keys back with the view");
    }

    #[test]
    fn the_toggle_key_goes_back_to_the_agent_and_to_the_tab_it_left() {
        let (_dir, a, _b, mut app) = two_files();
        open_with(&mut app, &a);
        app.handle_terminal(
            Event::Key(KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE)),
            Instant::now(),
        );
        assert_eq!(app.main_view(), &Current::Agent, "F7 shows the transcript");
        assert!(app.edit.has(&a), "the tab stays");
        app.handle_terminal(
            Event::Key(KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE)),
            Instant::now(),
        );
        assert_eq!(app.main_view(), &Current::File(a.clone()), "F7 again shows the file");
    }

    #[test]
    fn a_run_tabs_dot_is_the_state_the_app_was_last_told() {
        let (_dir, _a, _b, mut app) = two_files();
        app.handle_ui(UiRequest::SetRuns(vec![run("run-a", "design")]), Instant::now());
        app.open_run_view("run-a".into(), "map the panel crate".into());
        let strip = |app: &mut App| screen(app).first().cloned().unwrap_or_default();
        let row = strip(&mut app);
        assert!(row.contains("run map the panel crate •"), "running has a dot: {row:?}");
        let queued = RunNode {
            cost_usd: 0.0,
            subtree_tokens: 0,
            subtree_cost_usd: 0.0,
            allocation: None,
            pid: None,
            status: RunStatus::Queued,
            ..run("run-a", "design")
        };
        app.handle_ui(UiRequest::SetRuns(vec![queued]), Instant::now());
        assert!(!strip(&mut app).contains('•'), "a queued run has no dot");
    }

    fn run(id: &str, agent: &str) -> RunNode {
        RunNode {
            pid: None,
            id: id.into(),
            parent: None,
            agent: agent.into(),
            model: None,
            thinking: None,
            task: "map the panel crate".into(),
            status: RunStatus::Running,
            depth: 0,
            cwd: PathBuf::from("/w"),
            worktree: None,
            output: PathBuf::from("/w/out.md"),
            started_ms: 1_000,
            ended_ms: None,
            turns: 2,
            tool_calls: 5,
            tokens: 4_200,
            cache_read: 0,
            cost_usd: 0.0,
            subtree_tokens: 0,
            subtree_cost_usd: 0.0,
            allocation: None,
            activity: "reading src/panel.rs".into(),
            question: None,
            children: Vec::new(),
        }
    }

    /// A run listed under `dir`, whose child kept `lines` as its session file (the output file sits beside it).
    fn run_with_session(dir: &Path, id: &str, agent: &str, lines: &[String]) -> RunNode {
        let run_dir = dir.join(id);
        fs::create_dir_all(&run_dir).expect("run dir");
        crate::app::run_tab::tests::write_session(&run_dir.join("session.jsonl"), lines);
        RunNode {
            cost_usd: 0.0,
            subtree_tokens: 0,
            subtree_cost_usd: 0.0,
            allocation: None,
            pid: None,
            output: run_dir.join("output.md"),
            ..run(id, agent)
        }
    }

    #[test]
    fn the_agents_tab_opens_a_runs_transcript_as_a_main_view_by_enter_and_by_o() {
        let (dir, _a, _b, mut app) = two_files();
        let session = [
            crate::app::run_tab::tests::user_line("map the panel crate"),
            crate::app::run_tab::tests::assistant_line("The panel has three modules."),
        ];
        let runs = vec![
            run_with_session(dir.path(), "run-a", "design", &session),
            run("run-b", "build"),
        ];
        app.handle_ui(UiRequest::SetRuns(runs), Instant::now());
        // The column shows once a frame drew it; alt+1 then shows the Agents tab and hands it the keys (alt+0 is the
        // Settings tab's key). (On the welcome screen alt+1 resumes a session instead, see `welcome_tests`.)
        screen(&mut app);
        key(&mut app, KeyCode::Char('1'), KeyModifiers::ALT);
        screen(&mut app);
        assert_eq!(app.side().current_id(), Some("agents"));
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);

        assert_eq!(app.main_view(), &Current::Run("run-a".to_owned()), "the selected run");
        let rows = screen(&mut app);
        let row = rows.first().cloned().unwrap_or_default();
        assert!(row.contains("run map the panel crate"), "the run's tab: {row:?}");
        assert!(
            rows.iter().any(|r| r.contains("map the panel crate")),
            "the run's own transcript is the main area's:\n{}",
            rows.join("\n")
        );
        assert!(
            rows.iter().any(|r| r.contains("The panel has three modules.")),
            "{}",
            rows.join("\n")
        );
        // alt+m walks on to the Agent and back to the run.
        key(&mut app, KeyCode::Char('m'), KeyModifiers::ALT);
        assert_eq!(app.main_view(), &Current::Agent);
        key(&mut app, KeyCode::Char('m'), KeyModifiers::ALT);
        assert_eq!(app.main_view(), &Current::Run("run-a".to_owned()));
        // Its cross closes it: the run's tab is the second one (the Agent is the first).
        screen(&mut app);
        let cross = app
            .tabs()
            .hits()
            .iter()
            .find(|(_, hit)| *hit == tabs::Hit::Close(1))
            .map(|(rect, _)| *rect)
            .expect("the run tab's cross");
        click(&mut app, cross.x, cross.y);
        assert!(app.tabs().runs().is_empty(), "the run's tab is gone");
        assert_eq!(app.main_view(), &Current::Agent);
        // `o` on the other run opens it too, and a second open just shows its tab again.
        key(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
        key(&mut app, KeyCode::Char('o'), KeyModifiers::NONE);
        assert_eq!(app.main_view(), &Current::Run("run-b".to_owned()));
        key(&mut app, KeyCode::Char('o'), KeyModifiers::NONE);
        assert_eq!(app.tabs().runs().len(), 1, "the run's tab was reused, not doubled");
        assert_eq!(app.main_view(), &Current::Run("run-b".to_owned()));
    }

    #[test]
    fn the_collapsed_rails_main_icons_switch_the_main_view() {
        let (_dir, a, b, mut app) = two_files();
        open_with(&mut app, &a);
        open_with(&mut app, &b);
        // Collapse the column to its rail: the main area's views stack at its bottom from now on (a second one has
        // been opened, as for the strip).
        key(&mut app, KeyCode::Char('\\'), KeyModifiers::ALT);
        assert!(app.side().shows_rail());
        screen(&mut app);
        let hits = app.side().main_icon_hits().to_vec();
        assert_eq!(hits.len(), 3, "the Agent, a.txt and b.txt: {hits:?}");
        let at = |index: usize| {
            hits.iter()
                .find(|(i, _)| *i == index)
                .map(|(_, rect)| *rect)
                .expect("the main view's icon")
        };
        // The Agent's icon switches the main area back to the transcript, and the column stays a rail.
        let agent = at(0);
        click(&mut app, agent.x, agent.y);
        assert_eq!(app.main_view(), &Current::Agent);
        assert!(app.side().shows_rail(), "the column is untouched");
        assert!(!app.edit.is_focused(), "the Agent takes the pane's keys away");
        // And a file's icon brings its pane back, with the keys.
        let file = at(1);
        click(&mut app, file.x, file.y);
        assert_eq!(app.main_view(), &Current::File(a.clone()));
        assert!(app.edit.is_focused());
    }

    #[test]
    fn the_rail_marks_a_dirty_file_and_a_lone_agent_has_no_rail_block() {
        let (_dir, a, _b, mut app) = two_files();
        // With only the Agent there is nothing to switch to: the rail keeps exactly its side views.
        key(&mut app, KeyCode::Char('\\'), KeyModifiers::ALT);
        screen(&mut app);
        assert_eq!(app.side().main_icon_hits().len(), 0);
        key(&mut app, KeyCode::Char('\\'), KeyModifiers::ALT);

        open_with(&mut app, &a);
        type_text(&mut app, "i!");
        assert!(app.edit.dirty());
        key(&mut app, KeyCode::Char('\\'), KeyModifiers::ALT);
        let rows = screen(&mut app);
        assert_eq!(app.side().main_icon_hits().len(), 2, "the Agent and a.txt");
        let file = app
            .side()
            .main_icon_hits()
            .iter()
            .find(|(i, _)| *i == 1)
            .map(|(_, rect)| *rect)
            .expect("a.txt's icon on the rail");
        // The rail's own cells: the main area's tab strip marks the dirty file too.
        let icon: String = rows[usize::from(file.y)]
            .chars()
            .skip(usize::from(file.x))
            .take(usize::from(file.width))
            .collect();
        assert!(
            icon.contains('•'),
            "the dirty file's badge on the rail:\n{}",
            rows.join("\n")
        );
    }

    #[test]
    fn a_file_that_is_not_there_opens_no_tab() {
        let (_dir, a, _b, mut app) = two_files();
        open_with(&mut app, &a);
        open_with(&mut app, &PathBuf::from("/nowhere/gone.txt"));
        assert_eq!(app.main_view(), &Current::File(a.clone()), "the view stayed");
        assert_eq!(app.edit.count(), 1, "no tab was added");
        let rows = screen(&mut app);
        assert!(
            rows.iter().any(|r| r.contains("gone.txt: no such file")),
            "{}",
            rows.join("\n")
        );
    }

    /// From the prompt Tab is the prompt's: it completes the command, whatever file is open above.
    #[test]
    fn tab_in_the_prompt_completes_a_command_with_a_file_open() {
        let (_dir, a, _b, mut app) = two_files();
        open_with(&mut app, &a);
        while app.edit.is_focused() {
            key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        }
        assert!(app.edit.is_open(), "a file is on show");
        assert!(!app.side.focused(), "the prompt has the keys");
        type_text(&mut app, "/qui");
        screen(&mut app);
        key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert!(app.editor.text().starts_with("/quit"), "{:?}", app.editor.text());
        assert!(!app.edit.is_focused(), "the pane did not take the keys");
    }

    /// A release over the tab strip ends the drag it belongs to, and a new press ends one whose release never came.
    #[test]
    fn a_release_over_the_tab_strip_lets_go_of_the_scrollbar() {
        let (_dir, a, b, mut app) = two_files();
        open_with(&mut app, &a);
        open_with(&mut app, &b);
        let shown = strip(&mut app);
        assert!(
            shown.contains("a.") && app.tabs_area.width > 0,
            "the strip is up: {shown}"
        );
        let at = |kind| {
            Event::Mouse(MouseEvent {
                kind,
                column: 3,
                row: 0,
                modifiers: KeyModifiers::NONE,
            })
        };
        app.bar_grab = Some(0);
        app.handle_terminal(at(MouseEventKind::Up(MouseButton::Left)), Instant::now());
        assert_eq!(app.bar_grab, None, "released");
        app.bar_grab = Some(0);
        app.handle_terminal(at(MouseEventKind::Down(MouseButton::Left)), Instant::now());
        assert_eq!(app.bar_grab, None, "a new press");
    }
}
