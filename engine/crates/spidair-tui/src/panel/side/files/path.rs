//! The Files tab's path field (`ctrl+l`): a typed path in place of the breadcrumb. `Enter` goes to the path, `Tab`
//! completes the name under the cursor, `Esc` cancels, and a path that is not there keeps the field open with the reason
//! beside it, so the typing is not lost.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{FilesView, Focus};
use crate::panel::changes_local;
use crate::panel::files::render::home_dir;
use crate::panel::side::ViewRequest;
use crate::text::slice_or_empty;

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
        let path = self.resolve(&typed).filter(|path| path.exists());
        let Some(path) = path else {
            self.error = Some(format!("no such path: {typed}"));
            return true;
        };
        self.focus = Focus::None;
        self.error = None;
        if path.is_dir() {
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

    /// `Tab` in the path field: the name under the cursor completes against the folder it names, to the longest common
    /// prefix of its matches; a folder that is the only match completes with its `/`.
    fn complete(&mut self) {
        let head = slice_or_empty(&self.edit.text, ..self.edit.at);
        let cut = head.rfind(['/', '\\']).map_or(0, |at| at + 1);
        let Some(segment) = head.get(cut..) else { return };
        if segment.is_empty() {
            return;
        }
        let parent = slice_or_empty(head, ..cut);
        let Some(folder) = self.resolve(parent) else { return };
        let Ok(reader) = std::fs::read_dir(&folder) else { return };
        let mut matches: Vec<(String, bool)> = reader
            .filter_map(Result::ok)
            .map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.path()))
            .filter(|(name, _)| name.to_lowercase().starts_with(&segment.to_lowercase()))
            .map(|(name, path)| {
                let dir = path.is_dir();
                (name, dir)
            })
            .collect();
        matches.sort();
        let Some((first, only_dir)) = matches.first() else {
            return;
        };
        let mut fill = first.clone();
        for (name, _) in &matches[1..] {
            let common = fill.chars().zip(name.chars()).take_while(|(a, b)| a == b).count();
            fill = fill.chars().take(common).collect();
        }
        let keep = segment.chars().count();
        if fill.chars().count() <= keep {
            return;
        }
        let rest: String = fill.chars().skip(keep).collect();
        for c in rest.chars() {
            self.edit.insert(c);
        }
        if matches.len() == 1 && *only_dir {
            self.edit.insert('/');
        }
    }
}
