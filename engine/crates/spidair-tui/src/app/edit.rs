//! The edit pane's wiring into the app shell: `/edit`, the ctrl+alt+e and F7 toggle, what a side view asks of the app,
//! the pane's mouse events, and what the pane leaves behind (its notices, its `y` copy, its `$EDITOR` handoff).
//!
//! The pane is [`crate::panel::edit`] and knows nothing about the app. This module is the half that does: it reads the
//! session's folder and the Files tab's changed files, hands them to [`App::edit`](super::App), opens the side tab the
//! file belongs to, and routes a view's [`ViewRequest`] to the pane, the prompt or the clipboard.

use std::path::{Path, PathBuf};
use std::time::Instant;

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Position;
use serde_json::Value;

use super::{App, AppCommand, Reply};
use crate::clipboard_image::ClipboardImage;
use crate::panel::changes_local;
use crate::panel::edit::Mode;
use crate::panel::edit::compare;
use crate::panel::image::{ImageMode, detect};
use crate::panel::side::document::{self, DocCall, is_source};
use crate::panel::side::files::FilesView;
use crate::panel::side::jobs::JobsView;
use crate::panel::side::markdown_page::{self, MarkdownPage};
use crate::panel::side::{SideView, ViewRequest, tab_file_type};
use crate::panel::tabs::Current;
use crate::prompt_frame::icons::IconMode;
use crate::settings::SaveKey;
use crate::widgets::Level;

impl App {
    /// The edit pane under the transcript's rect: the wheel scrolls it, and a click on the title's `[diff]`/`[file]`
    /// chips swaps the view. True when the pane took the event.
    ///
    /// A plain left press in the pane only takes its keys and answers `false`, so the press still starts a selection (a
    /// drag selects text in the pane as it does in the transcript).
    pub(super) fn edit_mouse(&mut self, m: MouseEvent) -> bool {
        let in_pane = self.transcript_area.contains(Position::new(m.column, m.row));
        if !self.edit.is_open() || !in_pane {
            return false;
        }
        if !matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) {
            let used = self.edit.on_mouse(m, self.transcript_area, self.panel.wheel);
            self.dirty |= used;
            return used;
        }
        self.edit.focus();
        self.dirty = true;
        // The title row is the pane's: its chips are the mode switch.
        if m.row != self.transcript_area.y {
            return false;
        }
        self.edit.on_mouse(m, self.transcript_area, self.panel.wheel)
    }

    /// Inserts `text` (a picked element's text, or a side view's) into the prompt at its cursor, as a paste would (a
    /// long one may collapse into a marker, as a paste does). The prompt is the editor, whatever dialog is open.
    pub(super) fn insert_picked(&mut self, text: &str, now: Instant) {
        self.paste_into_prompt(text, now);
    }

    /// `/edit`, ctrl+alt+e, F7, and a side view's `enter`: opens the main area's pane on `path` at `line`, or — without
    /// a path — on the last file the pane showed, else on the first of the session's changed files. A path that is not
    /// there is the pane's own error, so nothing is checked here.
    ///
    /// Entering also shows the side tab the file belongs to: the column expands when it was the rail, and the Files tab
    /// is selected when nothing else was on screen (the design: "entering selects the side tab, Files by default").
    ///
    /// A buffer with unsaved edits is not thrown away silently either: the confirm dialog asks once ("Discard the
    /// changes to `<file>` and open `<file>`?") and only a yes opens the other file ([`Reply::OpenEditView`]). The same file
    /// keeps its buffer — no read, no question — so a second enter on the row that is already open loses nothing.
    pub(super) fn open_edit_view(&mut self, path: Option<PathBuf>, line: Option<u32>, now: Instant) {
        let open = EditOpen {
            path,
            line,
            side: EditSide::Files,
            marked: false,
            marks_base: None,
        };
        self.open_edit_path(open, true, now);
    }

    /// Opens `path` in the edit pane's marked view: the whole file with its unstaged changes marked, scrolled to the
    /// first. The side column stays where it is (the Git tab's `enter` and double click).
    pub(super) fn open_marked(&mut self, path: PathBuf, now: Instant) {
        let open = EditOpen {
            path: Some(path),
            line: None,
            side: EditSide::Keep,
            marked: true,
            marks_base: None,
        };
        self.open_edit_path(open, true, now);
    }

    /// Opens the compare view of `branch` with `current` in the main area, in a tab of its own (keyed by a name no file
    /// has). The Git tab stays on its side.
    pub(super) fn open_compare(&mut self, repo: PathBuf, branch: String, current: String) {
        if let Some(cwd) = &self.session_cwd {
            self.edit.set_repo(cwd.clone());
        }
        let key = repo.join(format!("compare {branch}"));
        let opened = self
            .edit
            .open_tab(key, |view, key| view.open_compare_view(key, repo, branch, current));
        self.show_main(Current::File(opened));
        self.reveal_edit_side(false);
    }

    /// Opens a file of the compare view marked against the branch's version, in a file tab of its own.
    pub(super) fn open_against(&mut self, path: PathBuf, branch: String, now: Instant) {
        let open = EditOpen {
            path: Some(path),
            line: None,
            side: EditSide::Keep,
            marked: true,
            marks_base: Some(branch),
        };
        self.open_edit_path(open, true, now);
    }

    /// Opens a commit of the compare view or the graph: its diff, in a tab of its own.
    fn open_commit(&mut self, repo: PathBuf, hash: &str, subject: &str) {
        let key = repo.join(format!("commit {hash}"));
        let opened = self
            .edit
            .open_tab(key, |view, key| view.open_patch_view(key, repo, hash, subject));
        self.show_main(Current::File(opened));
    }

    /// The open the operator agreed to after the confirm dialog (see [`App::open_edit_view`]): the same open the clean
    /// path takes, with the answer behind it. The yes was about the dirty buffer the question named, so that tab goes
    /// with it — its text was just discarded, and an empty pane left open would say the opposite.
    pub(super) fn open_edit_view_discarding(&mut self, open: EditOpen, discard: &Path, now: Instant) {
        self.discard_tab(discard, open.path.as_deref());
        self.open_edit_path(open, false, now);
    }

    /// The body of [`App::open_edit_view`] and the other opens: `guard` says whether a dirty buffer of another file
    /// is asked about instead of thrown away.
    fn open_edit_path(&mut self, open: EditOpen, guard: bool, now: Instant) {
        let EditOpen {
            path,
            line,
            side,
            marked,
            marks_base,
        } = open;
        // Read the session's changed files first: only the Files tab's show, a run's end and an edit call fill that list,
        // so a bare `/edit`, ctrl+alt+e or the Git tab's `enter` would otherwise hand the pane a list this session never
        // scanned (`not a changed file` on a file that is changed). This keypress waits for one git scan; a failed one
        // (no repository) keeps the list, and the pane opens the file as the file.
        // An open that does not come from the list leaves the panes their list: an empty one stopped `[`/`]` and the
        // counts in every tab.
        let files = side == EditSide::Files;
        let cwd = self.session_cwd.clone();
        if let Some(cwd) = &cwd {
            self.edit.set_repo(cwd.clone());
        }
        if files {
            self.refresh_files_now();
            self.sync_edit_changes();
        }
        let target = match path {
            Some(path) => Some(resolve_edit_path(&path, cwd.as_deref())),
            None => self
                .edit
                .last()
                // A closed compare tab's name is no file.
                .filter(|path| path.exists())
                .map(Path::to_path_buf)
                .or_else(|| {
                    let listed = self.side.view::<FilesView>().filter(|_| files)?;
                    let first = listed.changes().first()?;
                    Some(listed.changes_root().join(&first.path))
                }),
        };
        let Some(target) = target else {
            self.widgets.notify("No changed file to open", Level::Info, now);
            return;
        };
        // A path that is not there opens nothing: an empty pane titled `not a changed file` said the file was fine
        // and empty, which is exactly what the operator cannot tell from a bug. The view stays as it is.
        if !target.exists() {
            let what = self.edit.display_path(&target);
            self.widgets.notify(format!("{what}: no such file"), Level::Error, now);
            return;
        }
        // A dirty buffer is never thrown away, and a file that already has a tab keeps whatever that tab holds: its
        // text is not read again (the operator would lose exactly what the pane is for), and it comes back with the
        // text typed into it — no read, no question.
        if self.edit.has(&target) && self.edit.is_dirty(&target) {
            self.show_main(Current::File(target));
            self.reveal_edit_side(files);
            return;
        }
        // Another file is opened in its own tab; the one on show keeps its text there, but the operator asked for a
        // file while this one held unsaved edits, and the question is the one the pane has always asked.
        if guard
            && self.edit.dirty()
            && let Some(discard) = self.edit.path().map(Path::to_path_buf)
        {
            let what = self.edit.display_path(&target);
            let open = EditOpen {
                path: Some(target),
                line,
                side,
                marked,
                marks_base,
            };
            self.ask_discard(&what, Reply::OpenEditView { open, discard });
            return;
        }
        // The file gets a tab of its own (a new one the first time) and that tab becomes the main area's view: opening
        // a file is what gives the pane the keys, so `i` is never typed into the prompt.
        let opened = self.edit.open(target, line);
        self.edit.set_marks_base(marks_base);
        if marked {
            self.edit.set_mode(Mode::Marked);
        }
        self.show_main(Current::File(opened));
        self.reveal_edit_side(files);
    }

    /// What an open shows of the side column: a column that showed nothing expands and, for a file, moves to the Files
    /// tab.
    fn reveal_edit_side(&mut self, files: bool) {
        let nothing_shown = self.side.shows_rail() || self.side_area.width == 0;
        self.side.set_collapsed(false);
        if files && nothing_shown {
            self.select_view("files");
            self.save_side_layout();
        }
        self.dirty = true;
    }

    /// ctrl+alt+e and F7: the pane closes, or opens on its last file (else on the session's first changed one). The
    /// transcript keeps its scroll under the pane either way.
    pub(super) fn toggle_edit_view(&mut self, now: Instant) {
        // A file's pane on show goes back to the transcript, and the tab keeps the buffer for the way back.
        if !self.tabs.is_agent() {
            self.show_main(Current::Agent);
            return;
        }
        // The transcript on show: the file the last tab showed, else the pane's last file, else the session's first
        // changed one (which is what the key always did).
        if let Some(last) = self
            .edit
            .last()
            .map(Path::to_path_buf)
            .filter(|path| self.edit.has(path))
        {
            self.show_main(Current::File(last));
            return;
        }
        self.open_edit_view(None, None, now);
    }

    /// Opens `path` in the side tab that accepts its file type (see `SideView::accepts`) and selects that tab. A view
    /// hosted by another tab (the PDF view, hosted by Canvas) has no tab: its host lists the file and is selected. With
    /// no such tab, a notice names the extension pack that provides the file type.
    pub(super) fn open_tab_file(&mut self, path: &Path, now: Instant) {
        match (self.open_in_view(path), tab_file_type(path)) {
            (Some((id, host)), _) => {
                self.side.set_collapsed(false);
                self.bring_view(id, host, &file_label(path));
                self.side.path_line_mut().remember(path);
            }
            (None, Some(kind)) => self.widgets.notify(
                format!(
                    "{} support is an extension: spidair ext install {}",
                    kind.name, kind.pack
                ),
                Level::Info,
                now,
            ),
            (None, None) => {}
        }
        self.dirty = true;
    }

    /// Opens `path` in the view that accepts it, after giving that view the terminal's image capabilities. The view's id
    /// and its host tab; `None` when no view takes the file.
    fn open_in_view(&mut self, path: &Path) -> Option<(&'static str, Option<&'static str>)> {
        self.caps_for(path);
        self.side.views_mut().find(|view| view.accepts(path)).map(|view| {
            view.open_file(path);
            (view.id(), view.host())
        })
    }

    /// Gives the view that takes `path` the terminal's image capabilities, before it opens the file: it draws the file as
    /// pictures, and a picture keeps what it was made with, so the first one said that the terminal shows none. Whether a
    /// view takes the file.
    fn caps_for(&mut self, path: &Path) -> bool {
        let taken = self.side.views_mut().any(|view| view.accepts(path));
        if taken && self.panel.images != ImageMode::Off {
            let caps = self.browser_caps.unwrap_or_else(detect);
            self.set_image_caps(caps);
        }
        taken
    }

    /// Selects view `id`; a hosted view's host lists it as `label` and is selected.
    fn bring_view(&mut self, id: &'static str, host: Option<&'static str>, label: &str) {
        match host {
            Some(host) => {
                self.side.show_in_host(id, label);
                self.select_view(host);
            }
            None => self.select_view(id),
        }
    }

    /// A call of the agent's `document` tool (pdf-agent): the view that shows documents opens the file a call names (as a click
    /// in the Files tab does) and answers the call. What shows something brings that tab to the front, as `open_view` does:
    /// a screen too narrow for the column keeps the chat, and a field of the column that has the keys keeps them.
    pub(super) fn document_call(&mut self, mut call: DocCall) {
        if call.stopped() {
            return;
        }
        self.dirty = true;
        let decided = self.edit.take_decisions();
        if !decided.is_empty() {
            call.add_aside(decided.join(" · "));
        }
        if let Some(change) = call.request.propose.take() {
            return self.propose(change, call);
        }
        let opens = call.request.open.clone();
        if let Some(path) = &opens
            && is_source(path)
        {
            self.show_source(path.clone(), None, false);
            let name = file_label(path);
            return call.answer(format!("{name} is beside its page; propose changes it"));
        }
        if let Some(path) = &opens
            && !self.caps_for(path)
        {
            return call.answer(match tab_file_type(path) {
                Some(kind) => format!(
                    "{} support is an extension that is off here: the operator turns it on with `spidair ext install {}`",
                    kind.name, kind.pack
                ),
                None => "only PDF files open in the tab for now".to_owned(),
            });
        }
        let shows = call.request.shows();
        let typing = shows && self.side.types_elsewhere();
        if typing {
            let tab = self.side.current_id().map_or("side", super::view_names::display_name);
            call.add_aside(format!(
                "not in front: the operator types in the {tab} tab, Canvas has a dot"
            ));
        }
        let mut left = Some(call);
        let mut taker = None;
        for view in self.side.views_mut() {
            let Some(call) = left.take() else { break };
            left = view.agent_call(call);
            if left.is_none() {
                taker = Some((view.id(), view.host(), view.title().to_owned()));
            }
        }
        if let Some(call) = left {
            return call.answer("no tab shows documents here: PDF support is an extension (`spidair ext install pdf`)");
        }
        // The view opens the file, unless it has it open already: a call that names it again keeps the place.
        if let Some(path) = &opens {
            self.side.path_line_mut().remember(path);
        }
        if let Some((id, host, title)) = taker.filter(|_| shows) {
            if typing {
                self.side.show_in_host(id, &title);
                self.side.mark_unseen(host.unwrap_or(id));
                return;
            }
            // Keys meant for another view must not become the document's (its `w` writes the PDF): the prompt takes them.
            if self.side.focused() && self.side.active_id() != Some(id) {
                self.side.set_focused(false);
            }
            self.bring_view(id, host, &title);
            self.side.expand_for_view();
        }
    }

    /// The source of a document in the main area, a Markdown one with its page in Canvas. The keys stay where they
    /// are, so nothing typed as the source appears is taken for an answer to it. A field of the side column or another
    /// file the operator types in stays on show, and the source gets a tab behind it; `clicked` is his own click on the
    /// page, which shows it in any case.
    fn show_source(&mut self, path: PathBuf, line: Option<u32>, clicked: bool) -> PathBuf {
        let types_in_column = !clicked && self.side.types_elsewhere();
        let (side_had, edit_had) = (self.side.focused(), self.edit.is_focused());
        let other_file = edit_had && self.edit.path() != Some(path.as_path());
        let typing = self.edit.view_of(&path).is_some_and(|view| view.editing());
        if let Some(cwd) = &self.session_cwd {
            self.edit.set_repo(cwd.clone());
        }
        let key = if types_in_column || (!clicked && (other_file || typing)) {
            self.edit.open_behind(path)
        } else {
            let key = self.edit.open_kept(path, line);
            self.show_main(Current::File(key.clone()));
            if !edit_had {
                self.edit.blur();
            }
            self.reveal_edit_side(false);
            if side_had {
                self.side.set_focused(true);
            }
            key
        };
        let markdown = key.extension().is_some_and(|e| e.eq_ignore_ascii_case("md"));
        if markdown {
            if let Some(page) = self.side.view_mut::<MarkdownPage>() {
                page.open_file(&key);
            }
            // A column that has the keys on another tab keeps that tab.
            if types_in_column || (side_had && self.side.current_id() != Some("diagrams")) {
                self.side.show_in_host(markdown_page::ID, &file_label(&key));
                self.side.mark_unseen("diagrams");
            } else {
                self.bring_view(markdown_page::ID, Some("diagrams"), &file_label(&key));
                self.side.expand_for_view();
            }
        }
        key
    }

    /// A click on the page of a built PDF: its source moves to the line, when that document's source is open.
    fn show_clicked_source(&mut self, root_dir: &Path, file: PathBuf, line: u32) {
        if self.edit.has(&file) || self.edit.has_tex_under(root_dir) {
            self.show_source(file, Some(line), true);
        }
    }

    /// `p` in a `.tex` source: the PDF on show goes to the page of the line, without the keys.
    fn show_page_of(&mut self, file: &Path, line: u32, now: Instant) {
        let shown = self.side.views_mut().find_map(|view| {
            view.show_source_line(file, line)
                .then(|| (view.id(), view.host(), view.title().to_owned()))
        });
        if let Some((id, host, title)) = shown {
            self.bring_view(id, host, &title);
            self.side.expand_for_view();
            self.dirty = true;
        } else {
            let notice = "no page for this line: show the built PDF (with its .synctex.gz)";
            self.widgets.notify(notice, Level::Info, now);
        }
    }

    /// The agent's proposal: shown in the source and on the page, written only on the operator's `y`.
    fn propose(&mut self, change: document::Change, call: DocCall) {
        let pdf = self
            .side
            .views_mut()
            .find_map(|view| view.open_document().map(Path::to_path_buf));
        let tex = change.file.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex"));
        // The PDF on show names the document a chapter belongs to; else a whole document builds itself.
        let shown = pdf
            .map(|pdf| pdf.with_extension("tex"))
            .filter(|root| root.is_file() && crate::panel::edit::includes(root, &change.file));
        let root = shown
            .or_else(|| change.whole.then(|| change.file.clone()))
            .filter(|_| tex);
        let key = self.show_source(change.file.clone(), Some(change.line), false);
        let now = Instant::now();
        let Some(view) = self.edit.view_of(&key) else {
            return call.answer("the source did not open");
        };
        let note = if tex && root.is_none() {
            " · no PDF of it is open: it will not be built"
        } else {
            ""
        };
        view.propose(change.proposal, root, now);
        let open = view.proposals().len();
        self.sync_proposals();
        call.answer(format!(
            "proposed → {}:{} ({open} open), the operator decides{note}",
            file_label(&key),
            change.line
        ));
    }

    /// Hands the open proposals to the views that draw a page.
    pub(super) fn sync_proposals(&mut self) {
        let proposed = self.edit.proposed();
        if proposed != self.proposed {
            for view in self.side.views_mut() {
                view.show_proposals(&proposed);
            }
            self.proposed = proposed;
            self.dirty = true;
        }
    }

    /// Does what a side view asked for through [`SideView::take_request`]:
    /// the things a view cannot do itself — open the pane, put text in the prompt, copy.
    pub(super) fn apply_view_request(&mut self, request: ViewRequest, now: Instant) {
        match request {
            ViewRequest::OpenEditView { path, line } => self.open_edit_view(Some(path), line, now),
            ViewRequest::ShowSource { root_dir, file, line } => self.show_clicked_source(&root_dir, file, line),
            ViewRequest::OpenMarked { path } => self.open_marked(path, now),
            ViewRequest::OpenCompare { repo, branch, current } => self.open_compare(repo, branch, current),
            ViewRequest::OpenCommit { repo, hash, subject } => self.open_commit(repo, &hash, &subject),
            ViewRequest::InsertPrompt(text) => self.insert_picked(&text, now),
            ViewRequest::CopyText(text) => self.copy_text(&text, now),
            ViewRequest::CopyQuietly(text) => {
                if let Err(e) = crate::clipboard::copy(&text) {
                    self.widgets.notify(e.to_string(), Level::Error, now);
                }
            }
            ViewRequest::OpenUrl(url) => self.open_url(&url, now),
            ViewRequest::OpenRun { id, label } => self.open_run_view(id, label),
            ViewRequest::StopJob { id, title } => self.ask_stop_job(id, &title),
            ViewRequest::StopRun { id, title } => self.ask_stop_run(id, &title),
            ViewRequest::ReplyRun { id, .. } => self.ask_reply_run(id),
            ViewRequest::AnswerQuestion { id, answer } => self.send_command(AppCommand::AnswerQuestion { id, answer }),
            ViewRequest::DoneInbox { id } => self.send_command(AppCommand::InboxDone(id)),
            ViewRequest::OpenFile { path } => self.open_tab_file(&path, now),
            ViewRequest::AttachImage { bytes, mime } => {
                self.attach_clipboard_image(&ClipboardImage { bytes, mime }, now);
            }
            ViewRequest::SaveSetting { save, value } => {
                self.adopt_jobs_shell(&save, &value);
                self.adopt_file_pins(&save, &value);
                self.send_command(AppCommand::SaveSetting { save, value });
            }
            ViewRequest::PreviewTheme(name) => self.preview_theme(&name, now),
            ViewRequest::SetGlyphs { save, mode } => {
                if let Some(mode) = mode {
                    self.set_icon_mode(mode);
                }
                let value = mode.map_or("auto", IconMode::as_str).to_owned();
                self.send_command(AppCommand::SaveSetting {
                    save,
                    value: Value::String(value),
                });
            }
            ViewRequest::RunCommand(command) => {
                if let Some(command) = self.run_command(&format!("/{command}"), now) {
                    self.send_command(command);
                }
            }
            ViewRequest::GivePromptKeys => self.give_prompt_keys(),
            ViewRequest::TypeCommand(word) => {
                // A command takes the prompt over, so only from an empty one: beside a draft the word stays a search.
                if self.editor.is_empty() {
                    self.side.clear_search();
                    self.give_prompt_keys();
                    self.editor.set_text(&format!("/{word}"));
                }
            }
        }
    }

    /// A Jobs shell saved in Settings is the program the next shell start runs (a shell that runs keeps its own).
    fn adopt_jobs_shell(&mut self, save: &SaveKey, value: &Value) {
        let (SaveKey::Setting { path }, Some(program)) = (save, value.as_str()) else {
            return;
        };
        if path.as_slice() != ["jobs", "shell"] {
            return;
        }
        self.set_jobs_shell(program.to_owned());
    }

    /// The next start of the Jobs tab's shell runs `program`.
    pub(super) fn set_jobs_shell(&mut self, program: String) {
        if let Some(jobs) = self.side.view_mut::<JobsView>() {
            jobs.set_shell_program(program);
        }
    }

    /// A list of pinned folders saved (by the Files tab or the Settings tab) is the Files tab's list at once: its roots
    /// row is drawn from it.
    fn adopt_file_pins(&mut self, save: &SaveKey, value: &Value) {
        let (SaveKey::Pins { .. }, Some(items)) = (save, value.as_array()) else {
            return;
        };
        let pins = items.iter().filter_map(Value::as_str).map(PathBuf::from).collect();
        if let Some(files) = self.side.view_mut::<FilesView>() {
            files.set_pins(pins);
        }
    }

    /// The Theme row's preview: the named theme is drawn at once and is not saved (Enter saves it). A name that does not
    /// load is a warning, and the screen keeps its theme.
    fn preview_theme(&mut self, name: &str, now: Instant) {
        let Some(dir) = self.themes_dir.clone() else {
            return;
        };
        match spidair_theme::named(name, &dir) {
            Ok(theme) => self.set_theme(theme),
            Err(e) => self
                .widgets
                .notify(format!("theme {name} does not load: {e}"), Level::Warning, now),
        }
    }

    /// `o` in a side view: the address opens in the operator's browser through the desktop's opener (no shell), with a
    /// notice of the outcome.
    fn open_url(&mut self, url: &str, now: Instant) {
        match crate::panel::image::open_in_system_browser(url) {
            Ok(()) => self.widgets.notify(format!("Opened {url}"), Level::Info, now),
            Err(e) => self
                .widgets
                .notify(format!("Cannot open {url}: {e}"), Level::Error, now),
        }
    }

    /// `y` in the edit pane or a side view: the clipboard, with a notice of the outcome (as `/copy` says it).
    fn copy_text(&mut self, text: &str, now: Instant) {
        match crate::clipboard::copy(text) {
            Ok(()) => self.widgets.notify("Copied to clipboard", Level::Info, now),
            Err(e) => self.widgets.notify(e.to_string(), Level::Error, now),
        }
    }

    /// Takes what the edit pane leaves for the app: its notices for the widgets and its `y` copy for the clipboard.
    /// True when one of them changed the screen.
    pub(super) fn drain_edit(&mut self, now: Instant) -> bool {
        let mut drained = false;
        self.sync_proposals();
        if let Some((file, line)) = self.edit.take_page_wanted() {
            self.show_page_of(&file, line, now);
            drained = true;
        }
        if let Some(open) = self.edit.take_compare_open() {
            match open {
                compare::Open::Commit { repo, hash, subject } => self.open_commit(repo, &hash, &subject),
                compare::Open::File { path, branch } => self.open_against(path, branch, now),
            }
            drained = true;
        }
        if let Some(path) = self.edit.take_conflict() {
            self.ask_save_conflict(path);
            drained = true;
        }
        while let Some((text, level)) = self.edit.take_notice() {
            self.widgets.notify(text, level, now);
            drained = true;
        }
        if let Some(text) = self.edit.take_copy() {
            self.copy_text(&text, now);
            drained = true;
        }
        drained
    }
}

/// What an open of the edit pane is: the file to show, where the cursor goes and the side tab the open may reveal. It
/// survives the discard confirm, which redoes exactly the open it asked about.
#[derive(Debug, Clone)]
pub(super) struct EditOpen {
    /// The file asked for, `None` for the pane's last file (else the session's first changed one).
    pub(super) path: Option<PathBuf>,
    /// The 1-based line the cursor goes to.
    pub(super) line: Option<u32>,
    /// The side tab the open may change.
    pub(super) side: EditSide,
    /// The file opens in the marked view (the whole file, its changes marked), not as its diff.
    pub(super) marked: bool,
    /// The branch the marked view marks the file against (the compare view's `enter`), read-only.
    pub(super) marks_base: Option<String>,
}

/// Which side tab opening the pane may change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EditSide {
    /// The operator asked for a file: a column that showed nothing moves to the Files tab.
    Files,
    /// The column keeps its tab.
    Keep,
}

/// The name a host tab lists an opened file by: its file name.
fn file_label(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

/// `path` as the edit pane wants it: a relative one joined to the session's folder `cwd` with `.` and `..` folded, and
/// as typed when there is no folder. `~` was expanded by `/edit` before it got here.
fn resolve_edit_path(path: &Path, cwd: Option<&Path>) -> PathBuf {
    match cwd {
        Some(cwd) => changes_local::resolve(cwd, &path.to_string_lossy()),
        None => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;
    use std::time::Duration;

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::app::{AppCommand, UiRequest};
    use crate::commands::CommandOutcome;
    use crate::panel::edit::Mode;
    use crate::theme::Theme;

    /// The screen the assertions read: the width the pane draws its diff in one column at.
    const SCREEN: (u16, u16) = (100, 30);

    #[test]
    fn the_prompts_edit_route_opens_the_pane_on_the_path_it_was_given() {
        // What `panel_review --edit-view <path>` does before the loop starts: the text in the prompt, then Enter, as
        // the operator would do it.
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("reviewed.rs");
        fs::write(&file, "fn main() {}\n").expect("write");
        let mut app = App::new(Theme::default());
        let now = Instant::now();

        app.handle_ui(UiRequest::PrefillEditor(format!("/edit {}", file.display())), now);
        app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), now);

        assert!(app.edit.is_open(), "the pane is open without a key press of its own");
        assert_eq!(app.edit.path(), Some(file.as_path()));
        assert_eq!(app.editor.text(), "", "the command left nothing in the prompt");
    }

    /// A fixture's `git` call: git's own environment is dropped (a hook's `GIT_DIR` must not point a test at the live
    /// repository) and the commit signature is off, so a machine with `commit.gpgsign` on still commits.
    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .args([
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A repository whose only file, `a.txt`, is committed as `one`, `two`, `three`.
    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git(dir.path(), &["init", "-q", "-b", "main"]);
        fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").expect("write");
        git(dir.path(), &["add", "a.txt"]);
        git(dir.path(), &["commit", "-q", "-m", "init"]);
        dir
    }

    /// The whole screen as text, trailing blanks trimmed.
    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
        term.draw(|frame| app.draw(frame)).expect("draw");
        let buf = term.backend().buffer();
        (0..height)
            .map(|y| {
                let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
                row.trim_end().to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Draws at [`SCREEN`] until the screen shows `text`: the pane reads the file and computes the diff on threads of
    /// its own, so a row can take a frame or two to arrive.
    fn show_until(app: &mut App, text: &str) -> String {
        let (width, height) = SCREEN;
        let mut drawn = String::new();
        for _ in 0..400 {
            app.tick(Instant::now());
            drawn = screen(app, width, height);
            if drawn.contains(text) {
                return drawn;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the screen never showed {text:?}:\n{drawn}");
    }

    /// A proposal opens the source and takes no keys: a `y` being typed in the prompt accepts nothing.
    #[test]
    fn a_proposal_shows_the_source_and_leaves_the_keys_with_the_prompt() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("report.tex");
        fs::write(&file, "one\n").expect("write");
        let mut app = App::new(Theme::default());
        let (reply, mut answer) = tokio::sync::oneshot::channel();
        let change = document::Change {
            file: file.clone(),
            proposal: crate::panel::edit::Proposal {
                old: "one".into(),
                new: "two".into(),
            },
            line: 1,
            whole: false,
        };
        let request = document::DocRequest {
            propose: Some(change),
            ..document::DocRequest::default()
        };
        app.document_call(DocCall::new(request, reply));
        let said = answer.try_recv().expect("answered");
        assert!(said.starts_with("proposed → report.tex:1 (1 open)"), "{said}");
        assert!(said.contains("will not be built"), "{said}");
        assert!(app.edit.is_open() && !app.edit.is_focused());
        assert_eq!(app.edit.proposed(), [(file.clone(), "one".to_owned())]);
        assert_eq!(fs::read_to_string(file).expect("read"), "one\n");
    }

    /// The agent proposes `old` -> `new` in `file`, as its tool call reaches the app.
    fn agent_proposes(app: &mut App, file: &Path, old: &str, new: &str) -> String {
        let (reply, mut answer) = tokio::sync::oneshot::channel();
        let change = document::Change {
            file: file.to_path_buf(),
            proposal: crate::panel::edit::Proposal {
                old: old.into(),
                new: new.into(),
            },
            line: 1,
            whole: false,
        };
        let request = document::DocRequest {
            propose: Some(change),
            ..document::DocRequest::default()
        };
        app.document_call(DocCall::new(request, reply));
        answer.try_recv().expect("answered")
    }

    /// Review of 31 Dec, P1.3: a proposal gave the side column's keys to the prompt, so the rest of a command typed
    /// there went to the agent.
    #[test]
    fn a_proposal_leaves_the_side_column_its_keys() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("report.md");
        fs::write(&file, "one\n").expect("write");
        let mut app = App::new(Theme::default());
        app.select_view("files");
        app.side.set_focused(true);
        agent_proposes(&mut app, &file, "one", "two");
        assert!(app.side.focused(), "the column keeps its keys");
        assert_eq!(app.side.current_id(), Some("files"));
        app.side
            .handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        assert!(app.side.modal(), "a field of the column has the keys");
        agent_proposes(&mut app, &file, "one", "three");
        assert!(app.side.modal() && app.side.focused() && !app.edit.is_focused());
        assert_eq!(app.side.current_id(), Some("files"));
    }

    /// The bare `OpenEditView` route, as the host sends it for `/edit <path>`.
    fn open_edit(app: &mut App, path: &str, now: Instant) {
        let outcome = CommandOutcome::Send(AppCommand::OpenEditView {
            path: Some(PathBuf::from(path)),
            line: None,
        });
        assert_eq!(app.run_outcome(outcome, now), None, "the app opens the pane itself");
    }

    #[test]
    fn tab_moves_the_focus_between_the_column_and_the_file_view() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let dir = repo();
        let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
        let now = Instant::now();
        app.apply_view_request(
            ViewRequest::OpenMarked {
                path: dir.path().join("a.txt"),
            },
            now,
        );
        assert!(app.edit.is_focused(), "the opened file takes the keys");
        let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
        let _ = app.handle_key(tab, now);
        assert!(!app.edit.is_focused(), "tab hands the keys to the column");
        assert!(app.side.focused());
        let _ = app.handle_key(tab, now);
        assert!(app.edit.is_focused(), "and back to the file view");
    }

    #[test]
    fn the_git_tabs_open_shows_the_whole_file_with_its_changes_marked() {
        let dir = repo();
        let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
        let now = Instant::now();
        fs::write(dir.path().join("a.txt"), "one\ntwo changed\nthree\nfour\n").expect("write");

        app.apply_view_request(
            ViewRequest::OpenMarked {
                path: dir.path().join("a.txt"),
            },
            now,
        );

        assert!(app.edit.is_open(), "the pane opened on the file");
        assert_eq!(
            app.edit.mode(),
            Mode::Marked,
            "the whole file, changes marked, not the diff alone"
        );
        let shown = show_until(&mut app, "change 1/2");
        assert!(shown.contains("MARKED"), "the badge says so:\n{shown}");
        assert!(shown.contains("three"), "the unchanged lines are drawn too:\n{shown}");
    }

    #[test]
    fn a_bare_open_edit_view_scans_the_changes_before_the_pane_reads_them() {
        let dir = repo();
        let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
        let now = Instant::now();
        // The file changed on disk with nothing telling the app — no tool call, no bash call, no Files tab shown — so
        // the changed-file list the pane reads is still the empty one of a fresh session.
        fs::write(dir.path().join("a.txt"), "one\ntwo changed\nthree\nfour\n").expect("write");

        open_edit(&mut app, "a.txt", now);

        assert!(app.edit.is_open(), "the pane opened on the file");
        assert_eq!(
            app.edit.mode(),
            Mode::Diff,
            "the session's change is known before the pane reads it: the pane shows its diff"
        );
        let shown = show_until(&mut app, "+two changed");
        assert!(shown.contains("@@ -1,3 +1,4 @@"), "the diff is drawn:\n{shown}");
        assert!(shown.contains("+2 -1"), "the title counts the change:\n{shown}");
        assert!(
            !shown.contains("not a changed file"),
            "the change was not left behind:\n{shown}"
        );
    }

    #[test]
    fn closing_the_pane_brings_the_transcript_back_with_its_text() {
        let dir = repo();
        let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
        let now = Instant::now();
        fs::write(dir.path().join("a.txt"), "one\n").expect("write");
        app.transcript.push_markdown("the answer the operator was reading", now);

        open_edit(&mut app, "a.txt", now);
        let with_pane = show_until(&mut app, "a.txt");
        assert!(
            !with_pane.contains("the answer the operator was reading"),
            "the pane takes the transcript's place while it is open:\n{with_pane}"
        );

        app.toggle_edit_view(now);
        assert!(!app.edit.is_open(), "the pane closed");
        let after = screen(&mut app, SCREEN.0, SCREEN.1);
        assert!(
            after.contains("the answer the operator was reading"),
            "the transcript came back with its text, not blank:\n{after}"
        );
        assert!(!after.contains("k/j scroll"), "and the pane's chrome went:\n{after}");
    }

    /// Types `text` into the pane's buffer: `t` first when the file opened on its diff, `i` enters Edit, the characters
    /// are the text, and `esc` goes back to Nav so the pane's own keys work again.
    fn type_into_pane(app: &mut App, text: &str, now: Instant) {
        let press = |app: &mut App, code| {
            app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), now);
        };
        if app.edit.mode() == Mode::Diff {
            press(app, KeyCode::Char('t'));
        }
        press(app, KeyCode::Char('i'));
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
        press(app, KeyCode::Esc);
        assert!(app.edit.dirty(), "the buffer holds unsaved text");
    }

    /// The answer to a confirm dialog, as the operator gives it.
    fn answer(app: &mut App, yes: bool, now: Instant) {
        let code = KeyCode::Char(if yes { 'y' } else { 'n' });
        app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), now);
    }

    #[test]
    fn a_dirty_buffer_asks_before_edit_opens_another_file() {
        let dir = repo();
        fs::write(dir.path().join("b.txt"), "bee\n").expect("write");
        let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
        let now = Instant::now();
        let (first, second) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
        open_edit(&mut app, "a.txt", now);
        show_until(&mut app, "1 one");
        type_into_pane(&mut app, "!", now);

        open_edit(&mut app, "b.txt", now);
        assert_eq!(app.edit.path(), Some(first.as_path()), "the buffer was not replaced");
        assert_eq!(app.dialogs.len(), 1, "the operator is asked first");
        assert!(show_until(&mut app, "!one").contains("Discard the changes to a.txt and open b.txt?"));

        // No keeps the buffer, text and all.
        answer(&mut app, false, now);
        assert_eq!(app.edit.path(), Some(first.as_path()));
        assert!(app.edit.dirty());
        assert!(show_until(&mut app, "!one").contains("!one"));

        // Yes discards it and opens the other file.
        open_edit(&mut app, "b.txt", now);
        answer(&mut app, true, now);
        assert_eq!(app.edit.path(), Some(second.as_path()), "the operator said yes");
        assert!(!app.edit.dirty());
        let shown = show_until(&mut app, "1 bee");
        assert!(shown.contains("1 bee"), "the other file is drawn:\n{shown}");
    }

    #[test]
    fn edit_on_the_file_that_is_already_open_keeps_its_unsaved_text() {
        let dir = repo();
        let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
        let now = Instant::now();
        let first = dir.path().join("a.txt");
        open_edit(&mut app, "a.txt", now);
        show_until(&mut app, "1 one");
        type_into_pane(&mut app, "!", now);

        // The same file, asked for again (`/edit a.txt`, or a second enter on the row the Files tab shows): no
        // question, no read, the typed text is still there.
        open_edit(&mut app, "a.txt", now);
        assert!(app.dialogs.is_empty(), "the same file is not a question");
        assert_eq!(app.edit.path(), Some(first.as_path()));
        assert!(app.edit.dirty());
        assert!(show_until(&mut app, "!one").contains("!one"));
    }

    #[test]
    fn the_files_tabs_enter_asks_about_a_dirty_buffer_too() {
        let dir = repo();
        fs::write(dir.path().join("b.txt"), "bee\n").expect("write");
        let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
        let now = Instant::now();
        let first = dir.path().join("a.txt");
        open_edit(&mut app, "a.txt", now);
        show_until(&mut app, "1 one");
        type_into_pane(&mut app, "!", now);

        // `enter` on another row of the Files tab is the same open, so it asks the same question.
        let other = ViewRequest::OpenEditView {
            path: dir.path().join("b.txt"),
            line: None,
        };
        app.apply_view_request(other, now);
        assert_eq!(app.edit.path(), Some(first.as_path()), "the buffer was not replaced");
        assert_eq!(app.dialogs.len(), 1, "the operator is asked first");
        assert!(show_until(&mut app, "!one").contains("!one"));

        // `enter` on the row that is already open is not: the buffer stays, and nothing is asked.
        answer(&mut app, false, now);
        let same = ViewRequest::OpenEditView {
            path: dir.path().join("a.txt"),
            line: None,
        };
        app.apply_view_request(same, now);
        assert!(app.dialogs.is_empty(), "the same file is not a question");
        assert_eq!(app.edit.path(), Some(first.as_path()));
        assert!(show_until(&mut app, "!one").contains("!one"));
    }

    #[test]
    fn the_panes_brackets_ask_before_another_file_replaces_a_dirty_buffer() {
        let dir = repo();
        let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
        // Both files change after the session took its fingerprint of them, so both are in the changed-file list the
        // pane walks (a change made before the session started is not one).
        fs::write(dir.path().join("a.txt"), "one changed\n").expect("write");
        fs::write(dir.path().join("b.txt"), "bee\n").expect("write");
        let now = Instant::now();
        let (first, second) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
        open_edit(&mut app, "a.txt", now);
        show_until(&mut app, "+one changed");
        // The pane opens a changed file on its diff: `t` shows the file, `i` edits it, `esc` goes back to Nav.
        type_into_pane(&mut app, "!", now);

        app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE)), now);
        assert_eq!(app.edit.path(), Some(first.as_path()), "the buffer was not replaced");
        assert_eq!(app.dialogs.len(), 1, "the operator is asked first");
        assert!(show_until(&mut app, "!one changed").contains("!one changed"));

        answer(&mut app, true, now);
        assert_eq!(app.edit.path(), Some(second.as_path()), "the walk goes on after a yes");
    }

    /// `text` typed into the prompt, then Enter: a slash command runs as the operator's own key press would.
    fn command(app: &mut App, text: &str, now: Instant) {
        app.handle_ui(UiRequest::PrefillEditor(text.to_owned()), now);
        app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), now);
    }

    #[test]
    fn a_command_edit_gives_the_pane_the_keys_and_the_prompt_says_it_does_not_have_them() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("plain.txt"), "one\ntwo\n").expect("write");
        let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
        let now = Instant::now();

        command(&mut app, "/edit plain.txt", now);
        assert!(app.edit.is_open(), "the pane took the file");
        assert!(
            app.edit.is_focused(),
            "an open gives the pane the keys: `i` must not be typed into the prompt"
        );
        // The transcript is the pane's place: the prompt is drawn dim, with the key owner on its border.
        let shown = show_until(&mut app, "keys: editor");
        assert!(
            shown.contains("keys: editor") && shown.contains("esc to prompt"),
            "the prompt says the keys are the editor's:\n{shown}"
        );

        // The file is read off the UI thread: `i` before its text arrives finds no buffer to edit, so wait for the text
        // (the border above is drawn before the read lands, and the test raced it under load).
        show_until(&mut app, "two");
        // `i` reaches the pane (VIEW -> EDIT), and the characters after it go into the buffer, not the prompt.
        app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE)), now);
        assert_eq!(
            app.edit.stage(),
            crate::panel::edit::Stage::Edit,
            "the pane took the `i`"
        );
        app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)), now);
        assert!(app.edit.dirty(), "the buffer took the character");
        assert_eq!(app.editor.text(), "", "the prompt took nothing");

        // `esc` stops editing (EDIT -> VIEW) and the next one gives the keys back to the prompt: its border loses the
        // hint.
        app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)), now);
        assert!(app.edit.is_focused(), "esc in EDIT only leaves the buffer");
        assert_eq!(app.edit.stage(), crate::panel::edit::Stage::View);
        app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)), now);
        let after = screen(&mut app, SCREEN.0, SCREEN.1);
        assert!(!app.edit.is_focused());
        assert!(
            !after.contains("keys: editor"),
            "the prompt has the keys again:\n{after}"
        );
    }

    #[test]
    fn a_path_that_is_not_there_is_an_error_not_an_empty_pane() {
        let dir = repo();
        let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
        let now = Instant::now();
        open_edit(&mut app, "a.txt", now);
        show_until(&mut app, "1 one");

        open_edit(&mut app, "gone.txt", now);
        assert_eq!(
            app.edit.path(),
            Some(dir.path().join("a.txt").as_path()),
            "the view stays on the file it showed"
        );
        assert!(app.dialogs.is_empty(), "a missing file is no question");
        let shown = screen(&mut app, SCREEN.0, SCREEN.1);
        assert!(shown.contains("gone.txt: no such file"), "{shown}");
        assert!(shown.contains("1 one"), "the file it showed is still there:\n{shown}");

        // The bare open (no path) of a pane whose list holds a deleted file keeps the view too.
        fs::remove_file(dir.path().join("a.txt")).expect("remove");
        app.edit.close();
        open_edit(&mut app, "a.txt", now);
        assert!(!app.edit.is_open(), "a deleted changed file opens nothing");
        // The notice of `gone.txt` is still on screen, so this one is looked for by its file.
        let shown = screen(&mut app, SCREEN.0, SCREEN.1);
        assert!(shown.contains("a.txt: no such file"), "{shown}");
    }

    #[test]
    fn a_scan_that_fails_still_opens_the_file_as_the_file() {
        let dir = repo();
        let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
        let now = Instant::now();
        // No repository left, so the scan the refresh makes fails: the list stays as it was and the pane opens the
        // file's own contents instead of a diff.
        fs::remove_dir_all(dir.path().join(".git")).expect("remove the repository");

        open_edit(&mut app, "a.txt", now);

        assert!(app.edit.is_open(), "a failed scan does not keep the pane closed");
        assert_eq!(app.edit.mode(), Mode::File, "no diff to show: the file itself");
        let shown = show_until(&mut app, "1 one");
        assert!(shown.contains("2 two"), "the file's own lines:\n{shown}");
    }
}
