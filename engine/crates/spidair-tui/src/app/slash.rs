//! The `/` key in the side column. A `/` typed while the column's list has the keys opens that view's filter (the Git tab's,
//! the Files tab's search, the Notes tab's filter), unless the word typed after it is a slash command's name: then the
//! text goes to the prompt, as it does when the view has no filter at all. A `/` in a text field of the view is typed
//! there. The keys held while the word is decided are replayed to the view unchanged when it is not a command name, so
//! the filter gets exactly what was typed.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::App;
use super::run_keys::Focus;
use crate::commands;
use crate::component::Component;

/// The keys held after a `/` while the column decides between its filter and the prompt.
#[derive(Debug)]
pub(super) struct SlashWord {
    /// The keys held, the `/` first.
    keys: Vec<KeyEvent>,
    /// The letters typed after the `/`.
    word: String,
}

/// A key with no Ctrl or Alt: a plain letter, digit or symbol.
fn is_plain(key: KeyEvent) -> bool {
    !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

/// A plain `/`.
pub(super) fn is_slash(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('/') && is_plain(key)
}

impl App {
    /// The column holds a `/` for its filter: the `/` is kept, and the word after it decides (see [`App::slash_key`]).
    pub(super) fn hold_slash(&mut self, key: KeyEvent) {
        self.slash = Some(SlashWord {
            keys: vec![key],
            word: String::new(),
        });
    }

    /// A key while a `/` is held. A letter that still spells the start of a command name is held too; the letter that
    /// completes one moves the text to the prompt, which takes the focus. Any other key first replays the held keys to
    /// the column, then the key itself. True when the column used the key.
    pub(super) fn slash_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        let Some(held) = self.slash.as_mut() else {
            return false;
        };
        if let KeyCode::Char(c) = key.code
            && is_plain(key)
            && !c.is_whitespace()
        {
            let word = format!("{}{c}", held.word);
            if commands::is_command_name(&word) {
                self.slash = None;
                self.give_prompt_keys();
                self.editor.set_text(&format!("/{word}"));
                return true;
            }
            if commands::is_command_name_prefix(&word) {
                held.keys.push(key);
                held.word = word;
                return true;
            }
        }
        self.replay_slash(now);
        self.side_key(key, now)
    }

    /// Gives the column the keys held after a `/`: they were not a command's name. A paste does this too, so it lands in
    /// the filter the `/` opens.
    pub(super) fn replay_slash(&mut self, now: Instant) {
        for held_key in self.slash.take().into_iter().flat_map(|held| held.keys) {
            self.side_key_now(held_key, now);
        }
    }

    /// The held `/` when the column loses the keys (a click elsewhere): its keys go to the prompt, as typed.
    pub(super) fn settle_slash(&mut self) {
        let Some(held) = self.slash.take() else {
            return;
        };
        for key in held.keys {
            self.editor.handle_key(key);
        }
    }

    /// The prompt takes the keys: the column gives them back, and the Agents run panel's focus goes with them.
    pub(super) fn give_prompt_keys(&mut self) {
        self.side.set_focused(false);
        self.rail.focus = Focus::Prompt;
        self.dirty = true;
    }
}
