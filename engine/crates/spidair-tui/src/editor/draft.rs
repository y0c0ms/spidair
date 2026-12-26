//! What the prompt holds beyond its text: a paste or an image is a marker in the text, and its content is kept beside it.
//! Setting the prompt aside (a plan's feedback box) or carrying it over a restart takes both.

use serde::{Deserialize, Serialize};

use super::text::Pos;
use super::{Editor, Paste, Snapshot};

/// The prompt's content, taken out of the editor to be put back later.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EditorDraft {
    text: String,
    pastes: Vec<Paste>,
    paste_count: usize,
    image_count: usize,
    live_pastes: Vec<String>,
    kept_inline: Vec<String>,
    /// The cursor, the undo steps and the cut text stay in the process that set the draft aside.
    #[serde(skip)]
    cursor: Option<Pos>,
    #[serde(skip)]
    undo: Vec<Snapshot>,
    #[serde(skip)]
    killed: String,
}

impl EditorDraft {
    /// The text as the prompt showed it, markers not expanded.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// True when the text alone says everything: no marker in it stands for a content, and no part of it was pasted.
    pub fn is_plain(&self) -> bool {
        // A paste kept inline by choice was a big one: it has a marker.
        let in_text = |pasted: &String| self.text.contains(pasted.as_str());
        !self.pastes.iter().any(|paste| in_text(&paste.marker)) && !self.live_pastes.iter().any(in_text)
    }
}

impl Editor {
    /// A copy of the prompt's content.
    pub fn draft(&self) -> EditorDraft {
        EditorDraft {
            text: self.text(),
            pastes: self.pastes.clone(),
            paste_count: self.paste_count,
            image_count: self.image_count,
            live_pastes: self.live_pastes.clone(),
            kept_inline: self.kept_inline.clone(),
            cursor: Some(self.cursor),
            undo: self.undo.clone(),
            killed: self.killed.clone(),
        }
    }

    /// Takes the prompt's content out: the editor is empty, as a new one is.
    pub fn take_draft(&mut self) -> EditorDraft {
        let draft = self.draft();
        self.put_draft(EditorDraft::default());
        draft
    }

    /// Replaces the prompt's content with `draft`.
    pub fn put_draft(&mut self, draft: EditorDraft) {
        self.browsing = None;
        self.load_text(&draft.text, false);
        if let Some(cursor) = draft.cursor {
            self.cursor = cursor;
        }
        self.pastes = draft.pastes;
        self.paste_count = draft.paste_count;
        self.image_count = draft.image_count;
        self.live_pastes = draft.live_pastes;
        self.kept_inline = draft.kept_inline;
        self.undo = draft.undo;
        self.killed = draft.killed;
    }

    /// The text with every marker replaced by what it stands for.
    pub fn expanded_text(&self) -> String {
        self.expand(&self.text())
    }

    /// The pastes of the submitted prompt that were kept inline by choice: still pasted text, though not offered as a file.
    pub fn submitted_inline_pastes(&self) -> &[String] {
        &self.submitted_inline
    }

    /// Moves a cursor that a vertical move put inside a marker to the marker's edge in the move's direction: a key typed
    /// inside one would break it, and the stump would be sent instead of its content.
    pub(super) fn step_off_marker(&self, pos: Pos, down: bool) -> Pos {
        let line = &self.lines[pos.line].text;
        self.pastes
            .iter()
            .flat_map(|paste| line.match_indices(&paste.marker))
            .map(|(start, marker)| (start, start + marker.len()))
            .find(|&(start, end)| pos.col > start && pos.col < end)
            .map_or(pos, |(start, end)| Pos {
                col: if down { end } else { start },
                ..pos
            })
    }
}
