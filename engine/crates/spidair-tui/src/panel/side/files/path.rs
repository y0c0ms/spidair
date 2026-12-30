//! The Files tab's path field (`ctrl+l`): a typed path in place of the breadcrumb. `Enter` goes to the path, `Tab`
//! completes the name under the cursor, `Esc` cancels, and a path that is not there keeps the field open with the reason
//! beside it, so the typing is not lost.

use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::folders::There;
use super::{FilesView, Focus};
use crate::panel::changes_local;
use crate::panel::files::render::home_dir;
use crate::panel::side::ViewRequest;
use crate::text::slice_or_empty;

/// The most characters a paste puts in the path field.
const PATH_PASTE: usize = 4096;

impl FilesView {
    /// A key in the path field: typing, moving, completing, going.
    pub(super) fn path_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => self.focus = Focus::None,
            KeyCode::Enter => return self.jump(),
            KeyCode::Tab => self.complete(),
            KeyCode::Backspace => {
                self.edit.backspace();
            }
            KeyCode::Delete => {
                self.edit.delete();
            }
            KeyCode::Left => {
                self.edit.left();
            }
            KeyCode::Right => {
                self.edit.right();
            }
            KeyCode::Home => self.edit.at = 0,
            KeyCode::End => self.edit.at = self.edit.text.len(),
            KeyCode::Char(c) if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() => self.edit.insert(c),
            _ => return false,
        }
        self.error = None;
        true
    }

    /// `Enter` in the path field: goes to what was typed. A path that is not there keeps the field open with the reason
    /// beside it.
    fn jump(&mut self) -> bool {
        let typed = self.edit.text.trim().to_owned();
        let Some(path) = self.resolve(&typed) else {
            self.error = Some(format!("no such path: {typed}"));
            return true;
        };
        // Only what answered that it is no folder is asked about here: it is a file, or nothing.
        let folder = self.folders.look(&path) != There::No;
        if !folder && !path.exists() {
            self.error = Some(format!("no such path: {typed}"));
            return true;
        }
        self.focus = Focus::None;
        self.error = None;
        if folder {
            self.go(path);
            return true;
        }
        self.request = Some(ViewRequest::OpenEditView { path, line: None });
        true
    }

    /// The path a typed one names: `~` is home, the rest is resolved against the session folder (absolute paths stay
    /// as they are). Nothing is read from the disk.
    fn resolve(&self, typed: &str) -> Option<PathBuf> {
        let typed = typed.trim();
        if typed.is_empty() {
            return None;
        }
        if let Some(rest) = typed.strip_prefix('~') {
            let home = home_dir()?;
            let rest = rest.trim_start_matches(['/', '\\']);
            return Some(if rest.is_empty() { home } else { home.join(rest) });
        }
        Some(changes_local::resolve(&self.session, typed))
    }

    /// `Tab` in the path field: the name under the cursor completes against the folder it names (the session folder when
    /// only a name is typed), to the longest common prefix of its matches; a folder that is the only match completes with
    /// its `/`. Names that match the typed case win; without one the case is the disk's (`doc` completes to `Docs/`).
    fn complete(&mut self) {
        self.tab_waits = None;
        let Some(folder) = self.folder_typed() else { return };
        // A folder that does not answer completes nothing: the read would hold the keys. One that has not answered yet (a
        // network drive, a busy machine) completes when it does.
        match self.folders.look(&folder) {
            There::Yes => self.fill_from(&folder),
            There::Asked => self.tab_waits = Some((self.edit.text.clone(), self.edit.at)),
            There::No | There::Silent => {}
        }
    }

    /// Does the `Tab` that waited for its folder, once that has answered and while the field is as it was. True when the
    /// field changed.
    pub(super) fn complete_waiting(&mut self) -> bool {
        let Some((text, at)) = &self.tab_waits else {
            return false;
        };
        let same = self.focus == Focus::Path && *text == self.edit.text && *at == self.edit.at;
        let Some(folder) = self.folder_typed().filter(|_| same) else {
            self.tab_waits = None;
            return false;
        };
        let there = self.folders.is_there(&folder);
        if there == There::Asked {
            return false;
        }
        self.tab_waits = None;
        if there != There::Yes {
            return false;
        }
        let before = self.edit.text.clone();
        self.fill_from(&folder);
        before != self.edit.text
    }

    /// The folder the name under the cursor is in; `None` when there is no name there.
    pub(super) fn folder_typed(&self) -> Option<PathBuf> {
        let head = slice_or_empty(&self.edit.text, ..self.edit.at);
        let cut = head.rfind(['/', '\\']).map_or(0, |at| at + 1);
        if head.get(cut..).is_none_or(str::is_empty) {
            return None;
        }
        let parent = slice_or_empty(head, ..cut);
        if parent.is_empty() {
            Some(self.session.clone())
        } else {
            self.resolve(parent)
        }
    }

    /// Completes the name under the cursor against the names in `folder`.
    fn fill_from(&mut self, folder: &Path) {
        let head = slice_or_empty(&self.edit.text, ..self.edit.at);
        let cut = head.rfind(['/', '\\']).map_or(0, |at| at + 1);
        let Some(segment) = head.get(cut..) else { return };
        if segment.is_empty() {
            return;
        }
        let Ok(reader) = std::fs::read_dir(folder) else { return };
        let names: Vec<String> = reader
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        let Some(fill) = completion(segment, &names) else {
            return;
        };
        let mut fill = fill.to_owned();
        let only = names.iter().filter(|name| name.starts_with(&fill)).count() == 1;
        if only && folder.join(&fill).is_dir() {
            fill.push('/');
        }
        let typed = segment.chars().count();
        for _ in 0..typed {
            self.edit.backspace();
        }
        for c in fill.chars() {
            self.edit.insert(c);
        }
    }

    /// Pasted text in the path field: it goes in at the cursor, without control characters, and a line end at its end is
    /// the `Enter` that goes to the path (see [`FilesView::paste_search`]). False for an empty paste.
    pub(super) fn paste_path(&mut self, text: &str) -> bool {
        let body = text.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            return false;
        }
        // No path is longer than the system takes: the rest of a paste by mistake is left out.
        for c in body.chars().filter(|c| !c.is_control()).take(PATH_PASTE) {
            self.edit.insert(c);
        }
        self.error = None;
        if body.len() < text.len() {
            self.jump();
        }
        true
    }
}

/// What `typed` completes to among `names`: the longest common start of the names it begins, in the names' own case.
/// The names that begin with it as typed win over those that do only without case. `None` when nothing longer than what
/// was typed is common to them, unless the one match only differs in case.
fn completion<'a>(typed: &str, names: &'a [String]) -> Option<&'a str> {
    let folded = typed.to_lowercase();
    let exact: Vec<&String> = names.iter().filter(|name| name.starts_with(typed)).collect();
    let matches = if exact.is_empty() {
        names
            .iter()
            .filter(|name| name.to_lowercase().starts_with(&folded))
            .collect()
    } else {
        exact
    };
    let first = matches.first()?.as_str();
    let common = matches.iter().fold(first.len(), |len, name| {
        first
            .char_indices()
            .zip(name.chars())
            .find(|((_, a), b)| a != b)
            .map_or(len.min(name.len()), |((at, _), _)| len.min(at))
    });
    let fill = first.get(..common)?;
    // Two names that differ in case early (`Docs`, `docs-old`) have less in common than what was typed: it stays.
    (fill.chars().count() >= typed.chars().count()).then_some(fill)
}
