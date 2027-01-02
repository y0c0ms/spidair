//! The main area's file views: one [`EditView`] per open file tab.
//!
//! Every file opened in a session keeps its own pane, with its own buffer, cursor, scroll and dirty state: a tab click
//! comes back to the text that was typed into it without a read and without a question, the way an editor's tabs do.
//!
//! [`EditViews`] derefs to the *current* view, so every call site that used the single pane — the app's keys, its mouse
//! and its draw — reaches the file on show unchanged. `views[0]` is the empty view a new app starts with: it has no
//! path and is never a tab, so "no file is open" needs no `Option` and the pane's methods always have a target.
//!
//! The pane that is on show is the only one that is `open` and `focused`: showing another one closes all the others
//! ([`EditViews::show`]) while keeping their text, and [`EditViews::hide_all`] leaves the main area to the Agent with
//! every buffer kept. A closed tab is dropped whole ([`EditViews::close_tab`]) — the app asks about a dirty one first.

use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::EditView;
use crate::keyboard::Keyboard;
use crate::panel::changes::Change;
use crate::panel::changes_local::EditBaselines;
use crate::widgets::Level;

/// The file panes of the session, the one on show first. See the [module docs](self).
pub struct EditViews {
    /// The panes: `views[0]` is the empty one, never a tab; the rest are the open files, in tab order.
    views: Vec<EditView>,
    /// The index in `views` of the pane the app's calls reach.
    current: usize,
    /// The last file a pane showed, whether its tab is still open: what a bare `/edit` and a reopen use.
    last: Option<PathBuf>,
    /// The folder diffs are computed in, kept so a pane opened later gets it too.
    repo: Option<PathBuf>,
    /// The session's changed files, kept for the same reason.
    changes: Vec<Change>,
    /// Where that list came from (see [`EditView::set_change_source`]), kept too.
    change_source: Option<(PathBuf, Option<EditBaselines>)>,
    /// Who has the keys, for the panes opened later too.
    keys: Keyboard,
}

impl EditViews {
    /// No file open: the empty pane is current.
    pub fn new() -> Self {
        Self {
            views: vec![EditView::new()],
            current: 0,
            last: None,
            repo: None,
            changes: Vec::new(),
            change_source: None,
            keys: Keyboard::default(),
        }
    }

    /// [`EditViews::new`], where every pane shares the app's [`Keyboard`].
    pub(crate) fn sharing(keys: Keyboard) -> Self {
        let mut views = Self::new();
        views.views[0].share_keys(keys.clone());
        views.keys = keys;
        views
    }

    /// How many files are open (the tabs but the Agent's).
    pub fn count(&self) -> usize {
        self.views.len().saturating_sub(1)
    }

    /// The open files' paths, in tab order.
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.views.iter().skip(1).filter_map(EditView::path)
    }

    /// Whether `path` has a tab.
    pub fn has(&self, path: &Path) -> bool {
        self.view_index(path).is_some()
    }

    /// The files with unsaved text, in tab order.
    pub(crate) fn unsaved(&self) -> impl Iterator<Item = &Path> {
        self.views.iter().filter(|view| view.dirty()).filter_map(EditView::path)
    }

    /// The pane of `path`, when it has a tab.
    pub(crate) fn view_of(&mut self, path: &Path) -> Option<&mut EditView> {
        let index = self.view_index(path)?;
        self.views.get_mut(index)
    }

    /// The first file a pane held a save back for, once.
    pub(crate) fn take_conflict(&mut self) -> Option<PathBuf> {
        self.views.iter_mut().find_map(EditView::take_conflict)
    }

    /// Whether the tab of `path` holds unsaved text.
    pub fn is_dirty(&self, path: &Path) -> bool {
        self.view_index(path).is_some_and(|i| self.views[i].dirty())
    }

    /// The last file a pane showed, whether its tab is still open.
    pub fn last(&self) -> Option<&Path> {
        self.last.as_deref()
    }

    /// The session's changed files, for every pane (the new ones included).
    pub fn set_changes(&mut self, changes: Vec<Change>) {
        for view in &mut self.views {
            view.set_changes(changes.clone());
        }
        self.changes = changes;
    }

    /// Where the changed files came from, for every pane (the new ones included).
    pub(crate) fn set_change_source(&mut self, root: PathBuf, baselines: Option<EditBaselines>) {
        for view in &mut self.views {
            view.set_change_source(root.clone(), baselines.clone());
        }
        self.change_source = Some((root, baselines));
    }

    /// The folder diffs are computed in, for every pane (the new ones included).
    pub fn set_repo(&mut self, cwd: PathBuf) {
        for view in &mut self.views {
            view.set_repo(cwd.clone());
        }
        self.repo = Some(cwd);
    }

    /// Opens `path` in the main area — in a new tab the first time — closing every other pane's show (their text is
    /// kept) and giving this one the keys. A tab with unsaved text is shown as it is, never read again. Returns the
    /// path as the pane resolved it, which is the tab's key.
    pub fn open(&mut self, path: PathBuf, line: Option<u32>) -> PathBuf {
        let index = self.view_index(&path).unwrap_or_else(|| self.push_view());
        for (i, view) in self.views.iter_mut().enumerate() {
            if i != index {
                view.close();
            }
        }
        self.current = index;
        let view = &mut self.views[index];
        if view.dirty() {
            view.reveal();
        } else {
            view.open(path, line);
        }
        let resolved = view.path().map_or_else(PathBuf::new, Path::to_path_buf);
        self.last = Some(resolved.clone());
        resolved
    }

    /// [`Self::open`] for an open the operator did not ask for: a tab that has the file is shown as it is, not read
    /// again, at `line` when there is one.
    pub(crate) fn open_kept(&mut self, path: PathBuf, line: Option<u32>) -> PathBuf {
        let Some(index) = self.view_index(&path).filter(|&i| self.views[i].path().is_some()) else {
            return self.open(path, line);
        };
        for (i, view) in self.views.iter_mut().enumerate() {
            if i != index {
                view.close();
            }
        }
        self.current = index;
        let view = &mut self.views[index];
        view.reveal();
        if let Some(line) = line {
            view.show_line(line);
        }
        let resolved = view.path().map_or(path, Path::to_path_buf);
        self.last = Some(resolved.clone());
        resolved
    }

    /// Whether a tab holds a `.tex` file under `dir`.
    pub(crate) fn has_tex_under(&self, dir: &Path) -> bool {
        self.views
            .iter()
            .any(|view| view.is_tex() && view.path().is_some_and(|p| p.starts_with(dir)))
    }

    /// The source whose `Build` was pressed, once.
    pub(crate) fn take_build_wanted(&mut self) -> Option<PathBuf> {
        self.views.iter_mut().find_map(EditView::take_build_wanted)
    }

    /// The file and line whose page a pane asked for, once.
    pub(crate) fn take_page_wanted(&mut self) -> Option<(PathBuf, u32)> {
        self.views.iter_mut().find_map(EditView::take_page_wanted)
    }

    /// Every proposal of the agent in an open file, as (file, old text).
    #[must_use]
    pub fn proposed(&self) -> Vec<(PathBuf, String)> {
        let files = self
            .views
            .iter()
            .filter_map(|view| view.path().map(|path| (path, view.proposals())));
        files
            .flat_map(|(path, list)| list.iter().map(move |p| (path.to_path_buf(), p.old.clone())))
            .collect()
    }

    /// What the operator decided on proposals since the last call, once.
    pub fn take_decisions(&mut self) -> Vec<String> {
        self.views
            .iter_mut()
            .flat_map(|view| std::mem::take(&mut view.review.decisions))
            .collect()
    }

    /// Puts a tab for `path` behind the one on show, which keeps the main area and the keys.
    pub(crate) fn open_behind(&mut self, path: PathBuf) -> PathBuf {
        if let Some(index) = self.view_index(&path) {
            return self.views[index].path().map_or(path, Path::to_path_buf);
        }
        let index = self.push_view();
        let had = self.views[self.current].is_focused();
        self.views[index].open(path.clone(), None);
        let resolved = self.views[index].path().map_or(path, Path::to_path_buf);
        self.views[index].close();
        if had {
            self.views[self.current].focus();
        }
        resolved
    }

    /// `[`/`]`: the pane on show goes on to `path`. A file with a tab of its own shows that tab instead, so there is
    /// never a second buffer of it. Returns the tab's key.
    pub(crate) fn walk_to(&mut self, path: PathBuf) -> PathBuf {
        if self.current == 0 || self.has(&path) || self.views[self.current].dirty() {
            return self.open(path, None);
        }
        let view = &mut self.views[self.current];
        view.open(path, None);
        let resolved = view.path().map_or_else(PathBuf::new, Path::to_path_buf);
        self.last = Some(resolved.clone());
        resolved
    }

    /// Opens a tab that is not a file (the compare view, a commit), keyed by `key`: `setup` puts the pane in its mode and
    /// reads nothing from `key`. Returns the key, as the app shows it.
    pub fn open_tab(&mut self, key: PathBuf, setup: impl FnOnce(&mut EditView, PathBuf)) -> PathBuf {
        let index = self.view_index(&key).unwrap_or_else(|| self.push_view());
        for (i, view) in self.views.iter_mut().enumerate() {
            if i != index {
                view.close();
            }
        }
        self.current = index;
        setup(&mut self.views[index], key.clone());
        self.last = Some(key.clone());
        key
    }

    /// Shows the pane of `path` and gives it the keys, without reading anything: what a tab click and the tab keys do.
    /// False when no tab holds `path`.
    pub fn show(&mut self, path: &Path) -> bool {
        let Some(index) = self.view_index(path) else {
            return false;
        };
        for (i, view) in self.views.iter_mut().enumerate() {
            if i != index {
                view.close();
            }
        }
        // Last: the pane that closes gives the keys back.
        self.views[index].reveal();
        self.current = index;
        self.last = Some(path.to_path_buf());
        true
    }

    /// Leaves the main area to the Agent: every pane stops being shown, and every buffer is kept.
    pub fn hide_all(&mut self) {
        for view in &mut self.views {
            view.close();
        }
    }

    /// Drops the tab of `path` and its buffer (the app asks about a dirty one first). The current pane becomes the
    /// empty one; the app shows whichever view it means to next.
    pub fn close_tab(&mut self, path: &Path) -> bool {
        let Some(index) = self.view_index(path) else {
            return false;
        };
        self.views.remove(index).close();
        if index < self.current {
            self.current -= 1;
        } else if index == self.current {
            self.current = 0;
        }
        true
    }

    /// Drains every pane's background replies and stamp checks, so a read lands in a tab that is not on show as well.
    /// True when any pane looks different.
    pub fn tick(&mut self, now: Instant) -> bool {
        let mut moved = false;
        for view in &mut self.views {
            moved |= view.tick(now);
        }
        moved
    }

    /// When any pane changes by itself.
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        self.views.iter().filter_map(|view| view.next_deadline(now)).min()
    }

    /// The first notice any pane left for the widgets, once.
    pub fn take_notice(&mut self) -> Option<(String, Level)> {
        self.views.iter_mut().find_map(EditView::take_notice)
    }

    /// The first `y` copy any pane asked for, once.
    pub fn take_copy(&mut self) -> Option<String> {
        self.views.iter_mut().find_map(EditView::take_copy)
    }

    /// The first `[`/`]` switch any pane asked for, once.
    pub fn take_switch(&mut self) -> Option<PathBuf> {
        self.views.iter_mut().find_map(EditView::take_switch)
    }

    /// The first `e` handoff any pane asked for, once.
    pub fn take_external(&mut self) -> Option<(PathBuf, u32)> {
        self.views.iter_mut().find_map(EditView::take_external)
    }

    /// The index in `views` of the pane holding `path`.
    fn view_index(&self, path: &Path) -> Option<usize> {
        (1..self.views.len()).find(|&i| self.views[i].path() == Some(path))
    }

    /// A fresh pane carrying the folder and the changed files the app last gave the others.
    fn push_view(&mut self) -> usize {
        let mut view = EditView::new();
        view.share_keys(self.keys.clone());
        if let Some(repo) = &self.repo {
            view.set_repo(repo.clone());
        }
        if let Some((root, baselines)) = &self.change_source {
            view.set_change_source(root.clone(), baselines.clone());
        }
        view.set_changes(self.changes.clone());
        self.views.push(view);
        self.views.len() - 1
    }
}

impl Default for EditViews {
    fn default() -> Self {
        Self::new()
    }
}

impl Deref for EditViews {
    type Target = EditView;

    fn deref(&self) -> &EditView {
        &self.views[self.current]
    }
}

impl DerefMut for EditViews {
    fn deref_mut(&mut self) -> &mut EditView {
        &mut self.views[self.current]
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::*;

    fn loaded(views: &mut EditViews) {
        let until = Instant::now() + Duration::from_secs(10);
        while !views.views.iter().all(|view| !view.is_open() || view.is_loaded()) {
            assert!(Instant::now() < until, "never loaded");
            views.tick(Instant::now());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_tabs_answer_for_their_documents() {
        let dir = tempfile::tempdir().expect("dir");
        let (tex, md) = (dir.path().join("a.tex"), dir.path().join("b.md"));
        for file in [&tex, &md] {
            fs::write(file, "one\ntwo\n").expect("write");
        }
        let mut views = EditViews::default();
        assert_eq!(views.open_behind(md.clone()), md);
        assert!(!views.has_tex_under(dir.path()), "a Markdown file is no LaTeX source");
        views.open(tex.clone(), None);
        loaded(&mut views);
        assert!(views.has_tex_under(dir.path()));
        assert!(!views.has_tex_under(Path::new("/nowhere")));

        assert_eq!(views.take_page_wanted(), None);
        views.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE), Instant::now());
        assert_eq!(views.take_page_wanted(), Some((tex.clone(), 1)));

        // A tab that has the file comes to the front, and it alone is on show.
        assert_eq!(views.open_kept(md.clone(), None), md);
        assert_eq!(views.open_kept(tex.clone(), Some(2)), tex);
        let open: Vec<bool> = views.views.iter().map(EditView::is_open).collect();
        assert_eq!(open.iter().filter(|&&open| open).count(), 1, "{open:?}");
        assert_eq!(views.path(), Some(tex.as_path()));

        views.views[0].review.decisions.push("accepted".into());
        assert_eq!(views.take_decisions(), ["accepted"]);
        assert_eq!(views.take_decisions(), Vec::<String>::new());
    }
}
