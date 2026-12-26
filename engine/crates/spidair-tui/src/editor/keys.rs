//! Key and paste handling of the [`Editor`]: Pi's bindings.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::text::{self, Pos};
use super::{Editor, Last, PASTE_MAX_CHARS, Paste};
use crate::component::Handled;
use crate::text::slice_or_empty;

impl Editor {
    pub(super) fn dispatch(&mut self, key: KeyEvent) -> Handled {
        if key.kind == KeyEventKind::Release {
            return Handled::Ignored;
        }
        let last = std::mem::replace(&mut self.last, Last::Other);
        let goal = self.preferred.take();
        let m = key.modifiers;
        let (ctrl, alt) = (m.contains(KeyModifiers::CONTROL), m.contains(KeyModifiers::ALT));
        match key.code {
            KeyCode::Char(c) if ctrl => return self.ctrl_key(c, last),
            KeyCode::Char(c) if alt => return self.alt_key(c, last),
            KeyCode::Char(c) => self.type_char(c, last),
            KeyCode::Enter if m.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL) => {
                self.insert_newline();
            }
            KeyCode::Enter => self.enter(),
            KeyCode::Backspace if alt || ctrl => self.kill(self.word_before(self.cursor), self.cursor, last),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left if alt || ctrl => self.cursor = self.word_before(self.cursor),
            KeyCode::Right if alt || ctrl => self.cursor = self.word_after(self.cursor),
            KeyCode::Left => self.cursor = self.before(self.cursor),
            KeyCode::Right => self.cursor = self.after(self.cursor),
            KeyCode::Home => self.cursor.col = 0,
            KeyCode::End => self.cursor.col = self.line().len(),
            KeyCode::Up => self.up(goal),
            KeyCode::Down => self.down(goal),
            _ => return Handled::Ignored,
        }
        Handled::Consumed
    }

    fn ctrl_key(&mut self, c: char, last: Last) -> Handled {
        let cur = self.cursor;
        match c {
            'a' => self.cursor.col = 0,
            'e' => self.cursor.col = self.line().len(),
            'b' => self.cursor = self.before(cur),
            'j' => self.insert_newline(),
            'k' => {
                let end = Pos {
                    col: self.line().len(),
                    ..cur
                };
                self.kill(cur, if cur == end { self.after(cur) } else { end }, last);
            }
            'u' => self.kill(
                if cur.col == 0 {
                    self.before(cur)
                } else {
                    Pos { col: 0, ..cur }
                },
                cur,
                last,
            ),
            'w' => self.kill(self.word_before(cur), cur, last),
            'y' => self.yank(),
            'd' if !self.is_empty() => self.delete(),
            // Ctrl+- arrives as Ctrl+_ or (crossterm's decoding of 0x1F) Ctrl+7.
            'z' | '-' | '_' | '7' => self.undo_step(),
            'c' if !self.is_empty() => {
                self.push_undo();
                self.edit(Pos::default(), self.end(), "");
            }
            _ => return Handled::Ignored,
        }
        Handled::Consumed
    }

    fn alt_key(&mut self, c: char, last: Last) -> Handled {
        match c {
            'b' => self.cursor = self.word_before(self.cursor),
            'f' => self.cursor = self.word_after(self.cursor),
            'd' => self.kill(self.cursor, self.word_after(self.cursor), last),
            _ => return Handled::Ignored,
        }
        Handled::Consumed
    }

    fn end(&self) -> Pos {
        let line = self.lines.len() - 1;
        Pos {
            line,
            col: self.lines[line].text.len(),
        }
    }

    /// Types one character; consecutive word characters form one undo step, each whitespace starts a new one.
    fn type_char(&mut self, c: char, last: Last) {
        if c.is_control() {
            return;
        }
        if c.is_whitespace() || last != Last::Typed {
            self.push_undo();
        }
        self.last = Last::Typed;
        self.edit(self.cursor, self.cursor, c.encode_utf8(&mut [0; 4]));
    }

    fn insert_newline(&mut self) {
        self.push_undo();
        self.edit(self.cursor, self.cursor, "\n");
    }

    /// Enter submits, unless the cursor follows a backslash: then the backslash becomes a newline.
    fn enter(&mut self) {
        let cur = self.cursor;
        if slice_or_empty(self.line(), ..cur.col).ends_with('\\') {
            self.push_undo();
            self.edit(
                Pos {
                    col: cur.col - 1,
                    ..cur
                },
                cur,
                "\n",
            );
        } else {
            self.submit();
        }
    }

    /// Deletes the grapheme before the cursor, or a whole paste marker.
    fn backspace(&mut self) {
        let cur = self.cursor;
        if cur == Pos::default() {
            return;
        }
        self.push_undo();
        let from = match self.marker_ending(slice_or_empty(self.line(), ..cur.col)) {
            Some(marker) => Pos {
                col: cur.col - marker.len(),
                ..cur
            },
            None => self.before(cur),
        };
        self.edit(from, cur, "");
    }

    /// Deletes the grapheme after the cursor, or a whole marker.
    fn delete(&mut self) {
        let cur = self.cursor;
        let next = match self.marker_starting(slice_or_empty(self.line(), cur.col..)) {
            Some(marker) => Pos {
                col: cur.col + marker.len(),
                ..cur
            },
            None => self.after(cur),
        };
        if next != self.cursor {
            self.push_undo();
            self.edit(self.cursor, next, "");
        }
    }

    /// Deletes `from..to` into the kill buffer; consecutive kills accumulate (backward kills prepend).
    fn kill(&mut self, from: Pos, to: Pos, last: Last) {
        if from == to {
            return;
        }
        let backward = to == self.cursor;
        self.push_undo();
        let removed = self.edit(from, to, "");
        if last != Last::Killed {
            self.killed.clear();
        }
        if backward {
            self.killed.insert_str(0, &removed);
        } else {
            self.killed.push_str(&removed);
        }
        self.last = Last::Killed;
    }

    fn yank(&mut self) {
        if !self.killed.is_empty() {
            self.push_undo();
            let killed = std::mem::take(&mut self.killed);
            self.edit(self.cursor, self.cursor, &killed);
            self.killed = killed;
        }
    }

    fn undo_step(&mut self) {
        if let Some(s) = self.undo.pop() {
            self.browsing = None;
            self.restore(&s);
        }
    }

    /// Up: previous visual row; on the first row older history (when empty, browsing or at column 0), else line start.
    fn up(&mut self, goal: Option<usize>) {
        let row = self.cursor_row();
        if row > 0 {
            self.move_to_row(row - 1, goal);
        } else if self.is_empty() || self.browsing.is_some() || self.cursor.col == 0 {
            self.browse(true);
        } else {
            self.cursor.col = 0;
        }
    }

    /// Down: next visual row; on the last row newer history while browsing, else line end.
    fn down(&mut self, goal: Option<usize>) {
        let row = self.cursor_row();
        if row + 1 < self.rows().len() {
            self.move_to_row(row + 1, goal);
        } else if self.browsing.is_some() {
            self.browse(false);
        } else {
            self.cursor.col = self.line().len();
        }
    }

    /// Moves to visual row `target`, keeping the display column the vertical move started at.
    fn move_to_row(&mut self, target: usize, goal: Option<usize>) {
        let from = self.cursor_row();
        let (cur, to) = (self.rows()[from], self.rows()[target]);
        let goal = goal.unwrap_or_else(|| text::width(slice_or_empty(self.line(), cur.start..self.cursor.col)));
        self.cursor = Pos {
            line: to.line,
            col: text::col_at(&self.lines[to.line].text, to, goal),
        };
        self.preferred = Some(goal);
    }

    /// Steps through the history; leaving it below the newest entry restores the draft.
    fn browse(&mut self, older: bool) {
        let index = match (&self.browsing, older) {
            (None, true) => 0,
            (Some((i, _)), true) if i + 1 < self.history.len() => i + 1,
            (Some((0, _)), false) => {
                if let Some((_, draft)) = self.browsing.take() {
                    self.restore(&draft);
                }
                return;
            }
            (Some((i, _)), false) => i - 1,
            _ => return,
        };
        let Some(entry) = self.history.get(index).map(str::to_owned) else {
            return;
        };
        let draft = if let Some((_, draft)) = self.browsing.take() {
            draft
        } else {
            self.push_undo();
            self.snapshot()
        };
        self.load_text(&entry, older);
        self.browsing = Some((index, draft));
    }

    /// Inserts pasted text: line ends normalised, tabs as four spaces, control characters dropped. A paste of at least
    /// `collapse_lines` lines (paste-file's `minLines`, 25) becomes a `[paste #N +L lines]` marker, one huge line of more
    /// than 20 000 characters a `[paste #N C chars]` marker; anything smaller is inserted as it is.
    pub(super) fn paste(&mut self, raw: &str) {
        let clean: String = raw
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\t', "    ")
            .chars()
            .filter(|&c| c == '\n' || !c.is_control())
            .collect();
        if clean.is_empty() {
            return;
        }
        self.live_pastes.push(clean.clone());
        self.push_undo();
        let lines = clean.split('\n').count();
        let chars = clean.chars().count();
        let insert = if lines >= self.collapse_lines || chars > PASTE_MAX_CHARS {
            self.paste_count += 1;
            let n = self.paste_count;
            let marker = if lines >= self.collapse_lines {
                format!("[paste #{n} +{lines} lines]")
            } else {
                format!("[paste #{n} {chars} chars]")
            };
            self.pastes.push(Paste {
                marker: marker.clone(),
                text: clean,
            });
            marker
        } else {
            clean
        };
        self.edit(self.cursor, self.cursor, &insert);
    }
}
