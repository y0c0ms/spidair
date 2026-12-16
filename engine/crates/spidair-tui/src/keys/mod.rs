//! Keyboard bindings: one table of Pi's app actions (their Node names, default keys and descriptions), the user's
//! overrides from `keybindings.json` (Node's format), and the lookup the app uses for every key.
//!
//! [`TABLE`] is the single source of the app's keys, and [`PANEL`] of the side panel's (the Diagrams, the browser's and
//! the two panel tabs' — Git and Notes — per context): the keys, `/hotkeys` (see `commands::hotkeys`) and the tests all
//! read them. An action the user binds replaces its default keys; an empty list unbinds it. A file entry that does not
//! read is ignored and reported in [`Keymap::notices`].

mod chord;

use std::io;
use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub use chord::Chord;

/// What a key can do in the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Esc: abort the running turn; twice on an empty editor, open `/tree`.
    Interrupt,
    /// Ctrl+C: the first press keeps the text and asks for a second; the second within two seconds quits.
    Clear,
    /// Ctrl+D on an empty editor: quit.
    Exit,
    /// Ctrl+P: the next model.
    CycleForward,
    /// Shift+Ctrl+P: the previous model.
    CycleBackward,
    /// Ctrl+L: the model selector (`/model`).
    SelectModel,
    /// Ctrl+O: expand or collapse tool output.
    ToolsExpand,
    /// Ctrl+T: show or hide thinking blocks.
    ThinkingToggle,
    /// Ctrl+G: edit the prompt in the external editor.
    EditorExternal,
    /// Ctrl+F or Ctrl+Shift+F: the find bar over the view on show (the transcript, or the edit pane's file).
    Find,
    /// Alt+Enter while the agent runs: queue a follow-up message.
    FollowUp,
    /// Alt+Up: take the queued messages back into the editor, to edit them (Pi's restore of queued messages).
    Dequeue,
    /// Ctrl+V: an image on the clipboard goes into the prompt as a file (its path; the message sends the image).
    PasteImage,
    /// Page Up: scroll the transcript up a page.
    PageUp,
    /// Page Down: scroll the transcript down a page.
    PageDown,
    /// Shift+Up: scroll the transcript up a line (not a Pi binding).
    ScrollLineUp,
    /// Shift+Down: scroll the transcript down a line (not a Pi binding).
    ScrollLineDown,
    /// Ctrl+End: jump to the newest output (not a Pi binding).
    ScrollEnd,
    /// Alt+\: collapse the side panel to its icon rail, or expand it.
    ToggleSidePanel,
    /// Ctrl+Alt+E or F7: show or hide the edit view (the file pane in the main area). The prompt keeps its keys while
    /// the pane is open.
    ToggleEditView,
    /// Alt+M: the next main view — the Agent's transcript, the files open in the edit pane, a run's transcript — wrapping
    /// (not a Pi binding; alt+0 is the side panel's focus key).
    CycleMainView,
}

impl Action {
    /// The transcript views: they win over dialogs and the editor, as they always did.
    pub fn is_view(self) -> bool {
        matches!(
            self,
            Self::ToolsExpand
                | Self::ThinkingToggle
                | Self::PageUp
                | Self::PageDown
                | Self::ScrollLineUp
                | Self::ScrollLineDown
                | Self::ScrollEnd
        )
    }
}

/// One action's row of [`TABLE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    /// The action.
    pub action: Action,
    /// The name in `keybindings.json` (Node's name).
    pub name: &'static str,
    /// Default key ids, in the grammar of [`Chord::parse`].
    pub keys: &'static [&'static str],
    /// What `/hotkeys` shows.
    pub description: &'static str,
}

/// Every app action with its defaults, in `/hotkeys` order. Defaults are Pi's (`pi-coding-agent`'s
/// `keybindings.js`), except the three marked as not Pi's.
pub const TABLE: &[Row] = &[
    Row {
        action: Action::Interrupt,
        name: "app.interrupt",
        keys: &["escape"],
        description: "Abort the running turn; twice on an empty editor, open /tree",
    },
    Row {
        action: Action::Clear,
        name: "app.clear",
        keys: &["ctrl+c"],
        description: "Press twice to quit (the first keeps the prompt)",
    },
    Row {
        action: Action::Exit,
        name: "app.exit",
        keys: &["ctrl+d"],
        description: "Quit when the editor is empty",
    },
    Row {
        action: Action::CycleForward,
        name: "app.model.cycleForward",
        keys: &["ctrl+p"],
        description: "Next model",
    },
    Row {
        action: Action::CycleBackward,
        name: "app.model.cycleBackward",
        keys: &["shift+ctrl+p"],
        description: "Previous model",
    },
    Row {
        action: Action::SelectModel,
        name: "app.model.select",
        keys: &["ctrl+l"],
        description: "Open the model selector",
    },
    Row {
        action: Action::ToolsExpand,
        name: "app.tools.expand",
        keys: &["ctrl+o"],
        description: "Expand or collapse tool output",
    },
    Row {
        action: Action::ThinkingToggle,
        name: "app.thinking.toggle",
        keys: &["ctrl+t"],
        description: "Show or hide thinking blocks",
    },
    Row {
        action: Action::EditorExternal,
        name: "app.editor.external",
        keys: &["ctrl+g"],
        description: "Edit the prompt in $VISUAL or $EDITOR",
    },
    Row {
        action: Action::Find,
        name: "app.find",
        keys: &["ctrl+f", "shift+ctrl+f"],
        description: "Find in the transcript, or in the open file of the edit view (esc closes the bar)",
    },
    Row {
        action: Action::FollowUp,
        name: "app.message.followUp",
        keys: &["alt+enter"],
        description: "Queue a follow-up message while the agent runs",
    },
    Row {
        action: Action::Dequeue,
        name: "app.message.dequeue",
        keys: &["alt+up"],
        description: "Take the queued messages back into the editor",
    },
    Row {
        action: Action::PasteImage,
        name: "app.clipboard.pasteImage",
        keys: &["ctrl+v"],
        description: "Paste an image from the clipboard (its file goes into the prompt; the message sends it)",
    },
    Row {
        action: Action::PageUp,
        name: "tui.editor.pageUp",
        keys: &["pageUp", "ctrl+pageUp"],
        description: "Scroll the transcript up a page",
    },
    Row {
        action: Action::PageDown,
        name: "tui.editor.pageDown",
        keys: &["pageDown", "ctrl+pageDown"],
        description: "Scroll the transcript down a page",
    },
    Row {
        action: Action::ScrollLineUp,
        name: "app.transcript.lineUp",
        keys: &["shift+up"],
        description: "Scroll the transcript up a line",
    },
    Row {
        action: Action::ScrollLineDown,
        name: "app.transcript.lineDown",
        keys: &["shift+down"],
        description: "Scroll the transcript down a line",
    },
    Row {
        action: Action::ScrollEnd,
        name: "app.transcript.end",
        keys: &["ctrl+end"],
        description: "Jump to the newest output",
    },
    Row {
        action: Action::ToggleSidePanel,
        name: "app.sidePanel.toggle",
        keys: &["alt+\\"],
        description: "Collapse or expand the side panel",
    },
    Row {
        action: Action::ToggleEditView,
        name: "app.editView.toggle",
        keys: &["ctrl+alt+e", "f7"],
        description: "Toggle the edit view (the file pane in the main area; the prompt keeps its keys)",
    },
    Row {
        action: Action::CycleMainView,
        name: "app.mainView.cycle",
        keys: &["alt+m"],
        description: "Next main view: the Agent, an open file, a run's transcript (wraps)",
    },
];

/// Where a panel key is live. [`PanelContext::Column`] while the side panel is drawn (its view switch and width keys);
/// [`PanelContext::Focused`] while the panel has the keys (Esc gives them back); [`PanelContext::Diagrams`] while the
/// Diagrams tab is current and focused; [`PanelContext::Git`] while the Git tab is current and focused;
/// [`PanelContext::Notes`] while the Notes tab is current and focused; [`PanelContext::Browser`] while the Browser tab is
/// current and shown. The side panel itself takes its keys (see `panel::side`); this table is what `/hotkeys` lists, and
/// the app maps the rows it handles itself (Ctrl+X) with [`panel_action`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelContext {
    /// The side panel is drawn.
    Column,
    /// The side panel has the keys.
    Focused,
    /// The Diagrams tab is current and the panel is focused.
    Diagrams,
    /// The Git tab is current and the panel is focused; its view takes nearly every key itself (see `panel/side/git.rs`).
    Git,
    /// The Notes tab is current and the panel is focused; its view takes nearly every key itself (see
    /// `panel/side/notes.rs`).
    Notes,
    /// The Browser tab is current and shown.
    Browser,
    /// The Agents tab is current and has the keys; `o` opens the selected run in the main area.
    Agents,
}

/// What a panel key does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelAction {
    /// alt+0: the side panel takes the keys.
    Focus,
    /// Esc while focused: the keys go back to the editor.
    Unfocus,
    /// alt+1 … alt+9: shows the view with that number (the strip's order).
    SelectView,
    /// alt+-: narrows the panel by 4 percent.
    Narrow,
    /// alt+=: widens the panel by 4 percent.
    Widen,
    /// ← (Diagrams, focused): the next newer diagram.
    PrevDiagram,
    /// → (Diagrams, focused): the next older diagram.
    NextDiagram,
    /// ↑ (Diagrams, focused): scrolls the diagram up a row.
    ScrollUp,
    /// ↓ (Diagrams, focused): scrolls the diagram down a row.
    ScrollDown,
    /// Shift+← or h (Diagrams, focused): scrolls the diagram left.
    ScrollLeft,
    /// Shift+→ or l (Diagrams, focused): scrolls the diagram right.
    ScrollRight,
    /// Page Up (Diagrams, focused): scrolls the diagram up a page.
    PageUp,
    /// Page Down (Diagrams, focused): scrolls the diagram down a page.
    PageDown,
    /// Ctrl+X: stop the agent while it drives the browser, resume it while it is paused.
    StopBrowser,
    /// F6 or Ctrl+L: focus the browser's URL line (Enter navigates, Esc cancels). Ctrl+L only while the page view or the
    /// URL line has the keys; otherwise it stays the model selector.
    FocusUrl,
    /// j, k, ↑ or ↓ (a panel tab): move the cursor by one row. The view takes it.
    Move,
    /// Space (Git tab): stage the row under the cursor, or unstage it when it is already staged; on a group header the
    /// whole group. The view takes it.
    Stage,
    /// The other half of Space (Git tab): unstage the row when it is already staged. The same key as [`PanelAction::Stage`],
    /// which the view picks by the row's state.
    Unstage,
    /// a (Git tab): stage every change. The view takes it.
    StageAll,
    /// u (Git tab): unstage everything staged. The view takes it.
    UnstageAll,
    /// c (Git tab): commit the staged changes in the box. The view takes it.
    Commit,
    /// P (Git tab): push in the box. The view takes it.
    Push,
    /// p (Git tab): pull, always `--ff-only`, in the box. The view takes it.
    Pull,
    /// b (Git tab): the branches pane. The view takes it.
    Branches,
    /// g (Git tab): switch to the branch under the cursor. The view takes it.
    SwitchBranch,
    /// l (Git tab): expand or collapse `origin` and its branches. The view takes it.
    Expand,
    /// Enter (Git tab): the file's diff in the edit view. The view takes it.
    OpenDiff,
    /// r (Git tab): refresh the status. The view takes it.
    Refresh,
    /// / (Git tab): filter the rows. The view takes it.
    Filter,
    /// Space (Notes tab): toggle the item done. The view takes it.
    ToggleNote,
    /// n (Notes tab): a new note, in an input row at the foot of the tab. The view takes it.
    NewNote,
    /// e (Notes tab): edit the item under the cursor. The view takes it.
    EditNote,
    /// J or K (Notes tab): reorder the item down or up. The view takes it.
    MoveNote,
    /// d (Notes tab): delete the item under the cursor. The view takes it.
    DeleteNote,
    /// u (Notes tab): undo the tab's last change. The view takes it.
    UndoNote,
    /// s (Notes tab): put the item's text in the prompt. The view takes it.
    NoteToPrompt,
    /// y (Notes tab): copy the notes file's path. The view takes it.
    CopyPath,
    /// o (Agents tab): open the selected run's transcript in the main area, as one of its tabs (Enter does too). The view
    /// takes it.
    OpenRun,
    /// o or Enter (Diagrams tab): the shown image in the system viewer. The view takes it; a diagram ignores it.
    OpenImage,
}

/// One panel key's row of [`PANEL`]: fixed bindings, not in `keybindings.json` yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelRow {
    /// The action.
    pub action: PanelAction,
    /// The context the keys are live in.
    pub context: PanelContext,
    /// Default key ids, in the grammar of [`Chord::parse`].
    pub keys: &'static [&'static str],
    /// What `/hotkeys` shows.
    pub description: &'static str,
}

/// The panel keys. They win over [`TABLE`] in their context: while the panel is focused Esc gives the keys back (it
/// does not abort the run), and in the Diagrams tab Page Up and Page Down scroll the diagram (the transcript's wait).
/// `/hotkeys` lists them after [`TABLE`].
pub const PANEL: &[PanelRow] = &[
    PanelRow {
        action: PanelAction::Focus,
        context: PanelContext::Column,
        keys: &["alt+0"],
        description: "Focus the side panel (Esc or alt+0 gives the keys back)",
    },
    PanelRow {
        action: PanelAction::SelectView,
        context: PanelContext::Column,
        keys: &[
            "alt+1", "alt+2", "alt+3", "alt+4", "alt+5", "alt+6", "alt+7", "alt+8", "alt+9",
        ],
        description: "Show side panel view 1 to 9 (Agents, Diagrams, Files, Git, Notes, Todo, Jobs, Inbox: alt+4 Git, alt+5 Notes, alt+6 Todo; alt+9 Browser when panel.browserTab is on). On the welcome screen alt+1 to alt+3 resume the three recent sessions instead (when the row exists).",
    },
    PanelRow {
        action: PanelAction::Narrow,
        context: PanelContext::Column,
        keys: &["alt+-"],
        description: "Narrow the side panel by 4 percent",
    },
    PanelRow {
        action: PanelAction::Widen,
        context: PanelContext::Column,
        keys: &["alt+="],
        description: "Widen the side panel by 4 percent",
    },
    PanelRow {
        action: PanelAction::Unfocus,
        context: PanelContext::Focused,
        keys: &["escape"],
        description: "Leave the side panel (the keys go back to the editor)",
    },
    PanelRow {
        action: PanelAction::PrevDiagram,
        context: PanelContext::Diagrams,
        keys: &["left"],
        description: "Diagrams: the next newer diagram (wraps)",
    },
    PanelRow {
        action: PanelAction::NextDiagram,
        context: PanelContext::Diagrams,
        keys: &["right"],
        description: "Diagrams: the next older diagram (wraps)",
    },
    PanelRow {
        action: PanelAction::ScrollUp,
        context: PanelContext::Diagrams,
        keys: &["up"],
        description: "Diagrams: scroll up one row",
    },
    PanelRow {
        action: PanelAction::ScrollDown,
        context: PanelContext::Diagrams,
        keys: &["down"],
        description: "Diagrams: scroll down one row",
    },
    PanelRow {
        action: PanelAction::ScrollLeft,
        context: PanelContext::Diagrams,
        keys: &["shift+left", "h"],
        description: "Diagrams: scroll left 4 columns (a wide diagram)",
    },
    PanelRow {
        action: PanelAction::ScrollRight,
        context: PanelContext::Diagrams,
        keys: &["shift+right", "l"],
        description: "Diagrams: scroll right 4 columns (a wide diagram)",
    },
    PanelRow {
        action: PanelAction::PageUp,
        context: PanelContext::Diagrams,
        keys: &["pageUp"],
        description: "Diagrams: scroll up a page",
    },
    PanelRow {
        action: PanelAction::PageDown,
        context: PanelContext::Diagrams,
        keys: &["pageDown"],
        description: "Diagrams: scroll down a page",
    },
    PanelRow {
        action: PanelAction::StopBrowser,
        context: PanelContext::Browser,
        keys: &["ctrl+x"],
        description: "Stop the agent's browser run, or resume it when stopped or taken",
    },
    PanelRow {
        action: PanelAction::FocusUrl,
        context: PanelContext::Browser,
        keys: &["f6"],
        description: "Edit the browser's URL (Enter goes, Esc cancels). In the view: Alt+Left/Right, Ctrl+R",
    },
    PanelRow {
        action: PanelAction::FocusUrl,
        context: PanelContext::Browser,
        keys: &["ctrl+l"],
        description: "Edit the browser's URL while the page or URL line has the keys (else the model selector)",
    },
    PanelRow {
        action: PanelAction::OpenRun,
        context: PanelContext::Agents,
        keys: &["o"],
        description: "Agents: the selected run's transcript in the main area, as a tab (enter does too; the view takes it)",
    },
    PanelRow {
        action: PanelAction::OpenImage,
        context: PanelContext::Diagrams,
        keys: &["o", "enter"],
        description: "Diagrams: the shown image in the system viewer (a diagram ignores it)",
    },
    PanelRow {
        action: PanelAction::Move,
        context: PanelContext::Git,
        keys: &["j", "down", "k", "up"],
        description: "Git: move the cursor (the view takes it)",
    },
    PanelRow {
        action: PanelAction::Stage,
        context: PanelContext::Git,
        keys: &["space"],
        description: "Git: stage the row, or unstage it when it is staged; a group header takes the whole group (the view takes it)",
    },
    PanelRow {
        action: PanelAction::StageAll,
        context: PanelContext::Git,
        keys: &["a"],
        description: "Git: stage every change (the view takes it)",
    },
    PanelRow {
        action: PanelAction::UnstageAll,
        context: PanelContext::Git,
        keys: &["u"],
        description: "Git: unstage everything staged (the view takes it)",
    },
    PanelRow {
        action: PanelAction::Commit,
        context: PanelContext::Git,
        keys: &["c"],
        description: "Git: commit the staged changes in the box (the view takes it)",
    },
    PanelRow {
        action: PanelAction::Push,
        context: PanelContext::Git,
        keys: &["shift+p"],
        description: "Git: push in the box (the view takes it)",
    },
    PanelRow {
        action: PanelAction::Pull,
        context: PanelContext::Git,
        keys: &["p"],
        description: "Git: pull --ff-only in the box (the view takes it)",
    },
    PanelRow {
        action: PanelAction::Branches,
        context: PanelContext::Git,
        keys: &["b"],
        description: "Git: the branches pane (the view takes it)",
    },
    PanelRow {
        action: PanelAction::SwitchBranch,
        context: PanelContext::Git,
        keys: &["g"],
        description: "Git: switch to the branch under the cursor (the view takes it)",
    },
    PanelRow {
        action: PanelAction::Expand,
        context: PanelContext::Git,
        keys: &["l"],
        description: "Git: expand or collapse origin (the view takes it)",
    },
    PanelRow {
        action: PanelAction::OpenDiff,
        context: PanelContext::Git,
        keys: &["enter"],
        description: "Git: the file's diff in the edit view (the view takes it)",
    },
    PanelRow {
        action: PanelAction::Refresh,
        context: PanelContext::Git,
        keys: &["r"],
        description: "Git: refresh (the view takes it)",
    },
    PanelRow {
        action: PanelAction::Filter,
        context: PanelContext::Git,
        keys: &["/"],
        description: "Git: filter the rows (the view takes it)",
    },
    PanelRow {
        action: PanelAction::Unfocus,
        context: PanelContext::Git,
        keys: &["escape"],
        description: "Git: back out of the branches or the filter, then out of the panel (the view takes it)",
    },
    PanelRow {
        action: PanelAction::Move,
        context: PanelContext::Notes,
        keys: &["j", "down", "k", "up"],
        description: "Notes: move the cursor (the view takes it)",
    },
    PanelRow {
        action: PanelAction::ToggleNote,
        context: PanelContext::Notes,
        keys: &["space"],
        description: "Notes: toggle the item done (the view takes it)",
    },
    PanelRow {
        action: PanelAction::NewNote,
        context: PanelContext::Notes,
        keys: &["n"],
        description: "Notes: a new note, in an input row at the foot of the tab (the view takes it)",
    },
    PanelRow {
        action: PanelAction::EditNote,
        context: PanelContext::Notes,
        keys: &["e"],
        description: "Notes: edit the item under the cursor (the view takes it)",
    },
    PanelRow {
        action: PanelAction::Expand,
        context: PanelContext::Notes,
        keys: &["enter"],
        description: "Notes: expand or collapse a multi-line item (the view takes it)",
    },
    PanelRow {
        action: PanelAction::MoveNote,
        context: PanelContext::Notes,
        keys: &["shift+j", "shift+k"],
        description: "Notes: reorder the item down or up (the view takes it)",
    },
    PanelRow {
        action: PanelAction::DeleteNote,
        context: PanelContext::Notes,
        keys: &["d"],
        description: "Notes: delete the item under the cursor (the view takes it)",
    },
    PanelRow {
        action: PanelAction::UndoNote,
        context: PanelContext::Notes,
        keys: &["u"],
        description: "Notes: undo the tab's last change (the view takes it)",
    },
    PanelRow {
        action: PanelAction::NoteToPrompt,
        context: PanelContext::Notes,
        keys: &["s"],
        description: "Notes: put the item's text in the prompt (the view takes it)",
    },
    PanelRow {
        action: PanelAction::CopyPath,
        context: PanelContext::Notes,
        keys: &["y"],
        description: "Notes: copy the notes file's path (the view takes it)",
    },
];

/// The key as the character it types. Windows reports `AltGr` (the Right Alt that layouts such as pt-PT and de-DE type
/// `@ { } [ ] \ €` with) as Control and Alt together, on the character itself. A letter with both is a chord (Ctrl+Alt+E
/// is a binding); any other character with both is text, so both flags are dropped. The app applies it to every key before
/// the keymap, and the burst rule applies it before it judges a paste.
pub fn strip_altgr(key: KeyEvent) -> KeyEvent {
    let both = KeyModifiers::CONTROL | KeyModifiers::ALT;
    match key.code {
        KeyCode::Char(c) if key.modifiers.contains(both) && !c.is_ascii_alphabetic() => KeyEvent {
            modifiers: key.modifiers.difference(both),
            ..key
        },
        _ => key,
    }
}

/// The panel action a key event is in `context`; `None` when the key is not a panel key there.
pub fn panel_action(event: KeyEvent, context: PanelContext) -> Option<PanelAction> {
    let chord = Chord::of(event);
    PANEL
        .iter()
        .filter(|row| row.context == context)
        .find(|row| row.keys.iter().any(|id| Chord::parse(id) == Some(chord)))
        .map(|row| row.action)
}

/// The effective bindings: [`TABLE`]'s defaults, with the user's overrides applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    /// The chords of each row of [`TABLE`], in its order.
    chords: Vec<Vec<Chord>>,
    /// What the user's file got wrong, one line each; the entries concerned were ignored.
    notices: Vec<String>,
}

impl Keymap {
    /// Pi's default bindings. Reads nothing.
    pub fn defaults() -> Self {
        let chords = TABLE
            .iter()
            .map(|row| row.keys.iter().filter_map(|id| Chord::parse(id)).collect())
            .collect();
        Self {
            chords,
            notices: Vec::new(),
        }
    }

    /// The defaults with the overrides of the file at `path`. A missing file is no overrides; one that cannot be read
    /// is a notice.
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_json(&text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self::defaults(),
            Err(e) => {
                let mut keymap = Self::defaults();
                keymap.notices.push(format!("keybindings.json not read: {e}"));
                keymap
            }
        }
    }

    /// The defaults with the overrides in `text` (a JSON object: action name to a key id or a list of them).
    /// Unknown actions, bad values and invalid key ids are notices; each such entry keeps its defaults.
    pub fn from_json(text: &str) -> Self {
        let mut keymap = Self::defaults();
        let text = text.trim_start_matches('\u{feff}');
        let entries = match serde_json::from_str::<serde_json::Value>(text) {
            Ok(serde_json::Value::Object(entries)) => entries,
            Ok(_) => {
                keymap
                    .notices
                    .push("keybindings.json is not a JSON object: ignored".to_owned());
                return keymap;
            }
            Err(e) => {
                keymap
                    .notices
                    .push(format!("keybindings.json is not valid JSON ({e}): ignored"));
                return keymap;
            }
        };
        for (name, value) in entries {
            if name == "$schema" {
                continue;
            }
            let Some(i) = TABLE.iter().position(|row| row.name == name) else {
                keymap
                    .notices
                    .push(format!("keybindings.json: unknown action {name}: ignored"));
                continue;
            };
            match parse_value(&value) {
                Ok(chords) => keymap.chords[i] = chords,
                Err(why) => keymap.notices.push(format!("keybindings.json: {name}: {why}: ignored")),
            }
        }
        keymap
    }

    /// The action bound to the key `event`; the first row of [`TABLE`] wins when two bind the same key.
    pub fn action(&self, event: KeyEvent) -> Option<Action> {
        let chord = Chord::of(event);
        TABLE
            .iter()
            .zip(&self.chords)
            .find(|(_, chords)| chords.contains(&chord))
            .map(|(row, _)| row.action)
    }

    /// What is wrong with the user's file, one line each (empty when nothing is).
    pub fn notices(&self) -> &[String] {
        &self.notices
    }

    /// The first key bound to `action`, spelt as Pi's hints spell it (`Alt+Up`: each part capitalised). `None` when
    /// nothing is bound.
    pub fn label(&self, action: Action) -> Option<String> {
        let i = TABLE.iter().position(|row| row.action == action)?;
        let id = self.chords[i].first()?.id()?;
        Some(
            id.split('+')
                .map(|part| {
                    let mut chars = part.chars();
                    chars
                        .next()
                        .map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
                })
                .collect::<Vec<_>>()
                .join("+"),
        )
    }
}

/// One binding's value: a key id, or a list of them (empty unbinds). Any invalid id makes the whole entry invalid.
fn parse_value(value: &serde_json::Value) -> Result<Vec<Chord>, String> {
    let ids: Vec<&str> = match value {
        serde_json::Value::String(id) => vec![id],
        serde_json::Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().ok_or_else(|| "a key id must be a string".to_owned()))
            .collect::<Result<_, _>>()?,
        _ => return Err("expected a key id or a list of key ids".to_owned()),
    };
    ids.into_iter()
        .map(|id| Chord::parse(id).ok_or_else(|| format!("invalid key id \"{id}\"")))
        .collect()
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyModifiers};

    use super::*;

    #[test]
    fn altgr_characters_are_text_and_ctrl_alt_letters_stay_chords() {
        let both = KeyModifiers::CONTROL | KeyModifiers::ALT;
        // pt-PT and de-DE characters typed with AltGr: the flags go, the character stays.
        for c in ['@', '{', '}', '[', ']', '\\', '€', '|', '~'] {
            let key = strip_altgr(KeyEvent::new(KeyCode::Char(c), both));
            assert_eq!((key.code, key.modifiers), (KeyCode::Char(c), KeyModifiers::NONE), "{c}");
        }
        // A letter with Ctrl and Alt is a chord, as Ctrl+Alt+E is.
        let chord = KeyEvent::new(KeyCode::Char('e'), both);
        assert_eq!(strip_altgr(chord).modifiers, both);
        // Shift and the other keys are untouched.
        let shifted = KeyEvent::new(KeyCode::Char('@'), both | KeyModifiers::SHIFT);
        assert_eq!(strip_altgr(shifted).modifiers, KeyModifiers::SHIFT);
        let ctrl = KeyEvent::new(KeyCode::Char('['), KeyModifiers::CONTROL);
        assert_eq!(strip_altgr(ctrl).modifiers, KeyModifiers::CONTROL);
    }

    #[test]
    fn every_default_key_id_parses() {
        for row in TABLE {
            for id in row.keys {
                assert!(Chord::parse(id).is_some(), "{} default {id}", row.name);
            }
        }
    }

    #[test]
    fn names_and_actions_are_unique() {
        for (i, row) in TABLE.iter().enumerate() {
            assert!(
                TABLE[i + 1..]
                    .iter()
                    .all(|o| o.name != row.name && o.action != row.action)
            );
        }
    }

    #[test]
    fn panel_bindings_are_distinct_per_context() {
        for context in [
            PanelContext::Column,
            PanelContext::Focused,
            PanelContext::Diagrams,
            PanelContext::Git,
            PanelContext::Notes,
            PanelContext::Browser,
            PanelContext::Agents,
        ] {
            let rows: Vec<&PanelRow> = PANEL.iter().filter(|r| r.context == context).collect();
            let chords: Vec<Chord> = rows
                .iter()
                .flat_map(|r| r.keys.iter().map(|id| Chord::parse(id).unwrap()))
                .collect();
            for (i, chord) in chords.iter().enumerate() {
                assert!(
                    !chords[i + 1..].contains(chord),
                    "{chord:?} is bound twice in {context:?}"
                );
            }
        }
    }

    #[test]
    fn panel_keys_win_in_their_context_and_the_table_keeps_them_otherwise() {
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(panel_action(esc, PanelContext::Focused), Some(PanelAction::Unfocus));
        assert_eq!(panel_action(esc, PanelContext::Browser), None);
        assert_eq!(Keymap::defaults().action(esc), Some(Action::Interrupt));
        let right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(
            panel_action(right, PanelContext::Diagrams),
            Some(PanelAction::NextDiagram)
        );
        assert_eq!(panel_action(right, PanelContext::Column), None);
        diagrams_sideways_keys_are_shift_arrows_and_h_l_and_plain_arrows_still_step();
        let alt_two = KeyEvent::new(KeyCode::Char('2'), KeyModifiers::ALT);
        assert_eq!(
            panel_action(alt_two, PanelContext::Column),
            Some(PanelAction::SelectView)
        );
        let stop = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
        assert_eq!(
            panel_action(stop, PanelContext::Browser),
            Some(PanelAction::StopBrowser)
        );
        assert_eq!(panel_action(stop, PanelContext::Diagrams), None);
        assert_eq!(Keymap::defaults().action(stop), None);
        browser_url_key_is_f6_and_ctrl_l_is_the_url_line_in_the_browser_context();
    }

    /// Shift+←/→ and h/l scroll a diagram sideways; the plain arrows keep stepping, and the keys are not panel keys
    /// elsewhere.
    fn diagrams_sideways_keys_are_shift_arrows_and_h_l_and_plain_arrows_still_step() {
        let ev = |code, mods| KeyEvent::new(code, mods);
        let d = PanelContext::Diagrams;
        assert_eq!(
            panel_action(ev(KeyCode::Left, KeyModifiers::SHIFT), d),
            Some(PanelAction::ScrollLeft)
        );
        assert_eq!(
            panel_action(ev(KeyCode::Right, KeyModifiers::SHIFT), d),
            Some(PanelAction::ScrollRight)
        );
        assert_eq!(
            panel_action(ev(KeyCode::Char('h'), KeyModifiers::NONE), d),
            Some(PanelAction::ScrollLeft)
        );
        assert_eq!(
            panel_action(ev(KeyCode::Char('l'), KeyModifiers::NONE), d),
            Some(PanelAction::ScrollRight)
        );
        assert_eq!(
            panel_action(ev(KeyCode::Left, KeyModifiers::NONE), d),
            Some(PanelAction::PrevDiagram)
        );
        assert_eq!(
            panel_action(ev(KeyCode::Right, KeyModifiers::NONE), d),
            Some(PanelAction::NextDiagram)
        );
        assert_eq!(
            panel_action(ev(KeyCode::Char('h'), KeyModifiers::NONE), PanelContext::Focused),
            None
        );
    }

    /// F6 is the browser's URL line; Ctrl+L is the URL line too in the browser context (the app takes it only while the
    /// page or the URL line has the keys), and the model selector everywhere else.
    fn browser_url_key_is_f6_and_ctrl_l_is_the_url_line_in_the_browser_context() {
        let url = KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE);
        assert_eq!(panel_action(url, PanelContext::Browser), Some(PanelAction::FocusUrl));
        assert_eq!(panel_action(url, PanelContext::Diagrams), None);
        assert_eq!(Keymap::defaults().action(url), None);
        let model = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL);
        assert_eq!(panel_action(model, PanelContext::Browser), Some(PanelAction::FocusUrl));
        assert_eq!(panel_action(model, PanelContext::Diagrams), None);
        assert_eq!(Keymap::defaults().action(model), Some(Action::SelectModel));
    }

    #[test]
    fn browser_panel_keys_shadow_exactly_these_table_keys() {
        let defaults = Keymap::defaults();
        let mut shadowed: Vec<&str> = PANEL
            .iter()
            .filter(|r| r.context == PanelContext::Browser)
            .flat_map(|r| r.keys.iter().copied())
            .filter(|id| {
                let chord = Chord::parse(id).unwrap();
                defaults.chords.iter().any(|row| row.contains(&chord))
            })
            .collect();
        shadowed.sort_unstable();
        // Ctrl+L is the URL line while the page or the URL line has the keys (the app checks); else /model.
        assert_eq!(shadowed, ["ctrl+l"]);
    }

    #[test]
    fn panel_keys_shadow_exactly_these_table_keys_while_the_panel_has_the_keys() {
        let defaults = Keymap::defaults();
        let mut shadowed: Vec<&str> = PANEL
            .iter()
            .filter(|r| matches!(r.context, PanelContext::Focused | PanelContext::Diagrams))
            .flat_map(|r| r.keys.iter().copied())
            .filter(|id| {
                let chord = Chord::parse(id).unwrap();
                defaults.chords.iter().any(|row| row.contains(&chord))
            })
            .collect();
        shadowed.sort_unstable();
        assert_eq!(shadowed, ["escape", "pageDown", "pageUp"]);
    }

    #[test]
    fn no_default_key_is_bound_twice() {
        let defaults = Keymap::defaults();
        for (i, chords) in defaults.chords.iter().enumerate() {
            for chord in chords {
                let owners: Vec<&str> = defaults
                    .chords
                    .iter()
                    .enumerate()
                    .filter(|(_, other)| other.contains(chord))
                    .map(|(j, _)| TABLE[j].name)
                    .collect();
                assert_eq!(owners, [TABLE[i].name], "{chord:?} is bound twice");
            }
        }
    }

    /// Ctrl+Alt+E and F7 toggle the edit view, `/hotkeys` lists them, and `keymap.action` reads them back.
    #[test]
    fn the_edit_view_is_ctrl_alt_e_and_f7() {
        let row = TABLE
            .iter()
            .find(|r| r.action == Action::ToggleEditView)
            .expect("the edit view row is in TABLE");
        assert_eq!(row.name, "app.editView.toggle");
        assert_eq!(row.keys, ["ctrl+alt+e", "f7"]);
        assert_eq!(
            row.description,
            "Toggle the edit view (the file pane in the main area; the prompt keeps its keys)"
        );
        let defaults = Keymap::defaults();
        let ctrl_alt_e = KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL | KeyModifiers::ALT);
        assert_eq!(defaults.action(ctrl_alt_e), Some(Action::ToggleEditView));
        let f7 = KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE);
        assert_eq!(defaults.action(f7), Some(Action::ToggleEditView));
        // Not a transcript view: the dialogs and the editor keep their keys, as with the side panel's toggle.
        assert!(!Action::ToggleEditView.is_view());
    }

    /// The tab order is Agents, Diagrams, Files, Git, Notes, Todo: Git is alt+4, Notes alt+5, Todo alt+6.
    #[test]
    fn the_tab_order_text_names_git_before_notes_before_todo() {
        let row = PANEL
            .iter()
            .find(|r| r.action == PanelAction::SelectView)
            .expect("the view switch row is in PANEL");
        let text = row.description;
        let at = |name: &str| text.find(name).unwrap_or_else(|| panic!("{name} missing from {text}"));
        assert!(at("Git") < at("Notes"), "{text}");
        assert!(at("Notes") < at("Todo"), "{text}");
        assert!(text.contains("alt+4 Git"), "{text}");
        assert!(text.contains("alt+5 Notes"), "{text}");
        assert!(text.contains("alt+6 Todo"), "{text}");
    }

    /// The Git and Notes tabs list their keys in their own contexts, and those keys stay the table's elsewhere.
    #[test]
    fn the_git_and_notes_tabs_list_their_keys() {
        let d = PanelContext::Git;
        let ev = |code, mods| KeyEvent::new(code, mods);
        let none = KeyModifiers::NONE;
        assert_eq!(panel_action(ev(KeyCode::Char('j'), none), d), Some(PanelAction::Move));
        assert_eq!(panel_action(ev(KeyCode::Char(' '), none), d), Some(PanelAction::Stage));
        assert_eq!(
            panel_action(ev(KeyCode::Char('P'), KeyModifiers::SHIFT), d),
            Some(PanelAction::Push)
        );
        assert_eq!(panel_action(ev(KeyCode::Char('p'), none), d), Some(PanelAction::Pull));
        assert_eq!(panel_action(ev(KeyCode::Enter, none), d), Some(PanelAction::OpenDiff));
        assert_eq!(panel_action(ev(KeyCode::Esc, none), d), Some(PanelAction::Unfocus));
        let n = PanelContext::Notes;
        assert_eq!(
            panel_action(ev(KeyCode::Char('n'), none), n),
            Some(PanelAction::NewNote)
        );
        assert_eq!(
            panel_action(ev(KeyCode::Char('J'), KeyModifiers::SHIFT), n),
            Some(PanelAction::MoveNote)
        );
        assert_eq!(
            panel_action(ev(KeyCode::Char('y'), none), n),
            Some(PanelAction::CopyPath)
        );
        // Not panel keys in the other contexts, where they belong to the editor or the table.
        assert_eq!(panel_action(ev(KeyCode::Char('c'), none), PanelContext::Focused), None);
        assert_eq!(panel_action(ev(KeyCode::Char('n'), none), PanelContext::Diagrams), None);
        assert_eq!(panel_action(ev(KeyCode::Enter, none), PanelContext::Focused), None);
    }
}
