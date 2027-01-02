//! The side panel: one view at a time in a column on the right, chosen from an icon strip in its header.
//!
//! [`SidePanel`] owns the views (boxed [`SideView`]s, Agents first by convention), the current one, the focus, the
//! width and the badges. Its header row shows the current view's icon, name and meta on the left and the icon strip
//! of every view on the right (see [`header`]); the body is the view's [`SideView::render`].
//!
//! Switching views slides the body for [`SLIDE`] toward the side of the new tab; with low motion the switch is
//! instant. [`SidePanel::tick`] and [`SidePanel::next_deadline`] drive the slide, the pulsing dots and the loading
//! shimmer the same way [`crate::panel::RunPanel`] does: a sleeper asks for the deadline and ticks when it passes;
//! nothing animates, and no deadline is returned, while nothing moves.
//!
//! The panel collapses to an icon rail (see [`collapsed`]): [`SidePanel::collapsed`] is the user's choice (sticky;
//! [`SidePanel::select`] never expands), [`SidePanel::set_narrow`] is the app saying the screen is too narrow, and
//! [`SidePanel::shows_rail`] is either. While the rail shows, [`SidePanel::width`] is [`SidePanel::rail_width`], the
//! focus is gone, new unseen content marks the current view too (it is not visible) and the rail shows the dot, and
//! the keys `alt+1`…`alt+9`, and `alt+0` expand the panel first, then act; `alt+-`/`alt+=` change the
//! width (the app saves it) and stay collapsed. The toggle key (`alt+\`) is the app's: it calls [`SidePanel::toggle_collapsed`].
//! On a narrow screen an expanded column the operator asked for takes the whole body over ([`SidePanel::takes_over`]):
//! `Esc` gives the keys back and the takeover stays; the header's collapse button and `alt+\` collapse it back to the
//! rail, and no divider is drawn on it.
//! Expanded, the header has a collapse button at its right edge; on the rail a click on an icon expands on that tab, a
//! click on the expand button on the current tab, and the wheel does nothing. A click on a tab's glyph (the rail's icons
//! too) hands the panel the keys, the tab already open included; only the collapse button and `alt+\` put it away.
//!
//! Every view's keys are at the foot of its body and read the same way (`key action · key action`, lowercase keys, `P`
//! for a shifted key as it prints, `esc …` last, at most two rows), drawn through [`foot`] and [`foot_row`] so they also
//! truncate the same way; the panel's own key hint is the row under the rule, below them.
//!
//! Keys (see [`SidePanel::handle_key`]): `alt+1`…`alt+9` select a view (the wheel over the header steps with wrap; `alt+←`/`alt+→` stay the editor's word movement), `alt+-` and
//! `alt+=` narrow and widen the panel by 4 %, `alt+0` selects the Settings tab and gives it the keys (it has no number:
//! its key is `alt+0` whatever tabs come before it). Focused, `Esc` unfocuses and every other key
//! goes to the view — except that a view whose box is open ([`SideView::modal`]) gets every key first, `Esc` and
//! `alt+0` included, and the panel only acts on the keys the view did not use. Mouse (see
//! [`SidePanel::handle_mouse`]): a click on an icon selects it and takes the keys, the wheel over the header steps, a
//! press on the divider (the panel's left two columns) starts a resize drag, and the body gets the rest. The foot row says
//! who has the keys: [`HINT`] while the prompt does, [`HINT_FOCUSED`] while the column does.

mod divider;
pub(crate) use divider::{DIVIDER_COLS, divider_at};

pub mod agents;
pub mod board;
mod collapsed;
pub mod diagrams;
pub mod document;
pub mod files;
pub mod git;
mod header;
pub mod icons;
pub mod jobs;
mod jobs_usage;
pub mod live_browser;
pub mod markdown_page;
mod mouse;
mod panel_terminal;
pub mod path_line;
pub mod settings;
mod slide;
pub mod todo;

use std::any::Any;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Clear, Widget};
use unicode_width::UnicodeWidthStr;

pub use icons::ViewIcon;

use crate::keyboard::{KeyOwner, Keyboard};
use crate::panel::image::{Caps, ImageMode};
use crate::panel::motion;
use crate::panel::wheel::Wheel;
use crate::prompt_frame::icons::IconMode;
use crate::text;
use crate::theme::{Theme, Token};
use header::{Clock, Header, Look, Slot};
use slide::blit;

/// How long a view switch slides.
pub const SLIDE: Duration = Duration::from_millis(motion::SLIDE_MS);
/// Narrowest the user can make the panel, in percent of the screen. Below this the chrome is drawn but nothing inside
/// it is legible: Notes' hint rows need 36 columns, Files' and Git's two foot rows need a body wider than their labels,
/// and the header gives [`header::MIN_LEFT`] columns to the name before the strip keeps a single icon. 26 % is the
/// narrowest that keeps a body row and a whole hint legible at 100 columns.
pub const WIDTH_MIN_PCT: u16 = 26;
/// Widest the user can make the panel, in percent of the screen.
pub const WIDTH_MAX_PCT: u16 = 65;
/// Width of the panel before the user changes it, in percent of the screen.
pub const DEFAULT_WIDTH_PCT: u16 = 30;
/// Columns (percent) one `alt+-` / `alt+=` step changes the width by.
const WIDTH_STEP_PCT: u16 = 4;
/// The id of the Settings tab, which `alt+0` selects.
const SETTINGS_ID: &str = "settings";
/// The key hint at the foot of the column while the prompt has the keys (never wrapped: whole items are dropped when the
/// column is narrower). It names the one key that gives the column the keys without a mouse.
const HINT: &str = "alt+0 settings · alt+1-9 tabs · alt+\\ hide";
/// The hint while the column has the keys: `Esc` is the way back, so it comes first.
const HINT_FOCUSED: &str = "esc back to prompt · alt+1-9 tabs · alt+\\ hide";
/// The hint while a takeover has the keys: `Esc` gives back the chat, not the prompt alone.
const HINT_TAKEN_OVER: &str = "esc back to chat · alt+1-9 tabs · alt+\\ hide";
/// The hint while the focused tab has an inner state `Esc` closes first (see [`SideView::takes_esc`]): the first `Esc`
/// closes it, the second gives the keys back.
const HINT_INNER_ESC: &str = "esc closes it, esc again back to prompt · alt+1-9 tabs · alt+\\ hide";
/// One key a view answers in its focused pane, and what it does there. A view lists its own keys (see
/// [`SideView::key_help`]); the `?` overlay and the foot hint show them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyHelp {
    /// The key as the foot prints it (`↑↓ j k`, `enter`, `esc`).
    pub key: &'static str,
    /// What the key does in the focused pane (`move`, `open`).
    pub action: &'static str,
}
/// The `?` overlay of a view that lists no keys: the panel's own, which every tab answers.
const PANEL_KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "esc",
        action: "back one level, then to the prompt",
    },
    KeyHelp {
        key: "alt+1-9",
        action: "switch tab",
    },
    KeyHelp {
        key: "alt+\\",
        action: "hide the panel",
    },
    KeyHelp {
        key: "?",
        action: "this list",
    },
];
/// Shortest column that keeps the header rule, the foot rule and the hint row, with one body row left.
const CHROME_MIN_HEIGHT: u16 = 5;

/// Where a `/` typed while the side panel has the keys goes (see [`SidePanel::slash_route`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlashRoute {
    /// A text field of the view has the keys, or the view takes the `/` as its own key: the `/` goes to the view.
    View,
    /// The view's list has the keys and opens its filter on `/`, unless the word after it names a slash command.
    Filter,
    /// The view has no filter: the `/` goes to the prompt, which takes the focus.
    Prompt,
}

/// A file type a side tab opens (its extension and what the tab is called), with the extension pack that provides the
/// tab. A file of this type opens in the tab that accepts it ([`SideView::accepts`]); without the pack the app says
/// which pack to install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabFileType {
    /// The file extension, lower case, without the dot.
    pub ext: &'static str,
    /// The name the notice gives the type (`PDF`).
    pub name: &'static str,
    /// The pack id `spidair ext install` takes (`pdf`).
    pub pack: &'static str,
}

/// The file types side tabs open. Only the PDF pack opens one today.
pub const TAB_FILE_TYPES: &[TabFileType] = &[
    TabFileType {
        ext: "pdf",
        name: "PDF",
        pack: "pdf",
    },
    TabFileType {
        ext: "docx",
        name: "Word",
        pack: "pdf",
    },
];

/// The tab file type of `path` by its extension, `None` for a file the tabs do not open.
#[must_use]
pub fn tab_file_type(path: &Path) -> Option<TabFileType> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    TAB_FILE_TYPES.iter().copied().find(|t| t.ext == ext)
}

/// The request a file row's `enter` sends: a tab file type or an image opens in its tab (the PDF view, the Diagrams
/// view), any other file in the edit view.
#[must_use]
pub fn open_request(path: PathBuf) -> ViewRequest {
    if tab_file_type(&path).is_some() || diagrams::is_image_file(&path) {
        ViewRequest::OpenFile { path }
    } else {
        ViewRequest::OpenEditView { path, line: None }
    }
}

/// The badge of a view's icon.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Badge {
    /// No badge.
    #[default]
    None,
    /// A soft pulsing dot: the view has content the user has not seen yet (shown only while unseen and not current).
    Dot,
    /// A count, shown while non-zero (nine and up show as `+`).
    Count(u32),
    /// A red dot: the view holds a failure the operator has not seen (see [`SideView::alert`]). Shown only while unseen
    /// and not current, and before the count.
    Alert,
    /// A still green dot: something of the view goes on behind its icon (see [`SideView::runs`]).
    Runs,
}

/// What a view gets besides its area and buffer while it draws.
pub struct RenderCtx<'a> {
    /// The colours.
    pub theme: &'a Theme,
    /// Low motion: draw animations still (a view's own shimmer or spinner stays put).
    pub low_motion: bool,
    /// The time of this frame.
    pub now: Instant,
    /// The glyph set the strip draws its icons in (a view's own glyphs follow it).
    pub icons: IconMode,
}

/// What a view's key press asks the app to do on its behalf: the things a view cannot do itself, because they are the
/// app's (open the main area's edit pane, put text in the prompt, copy to the clipboard). A view hands the request over
/// with [`SideView::take_request`], and the app takes it with [`SidePanel::take_request`] after the key. Views never
/// touch the host and never block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewRequest {
    /// A click on a built PDF's page: the source line `SyncTeX` places there, from 1.
    ShowSource {
        /// The PDF's folder.
        root_dir: PathBuf,
        /// The source file.
        file: PathBuf,
        /// Its line.
        line: u32,
    },
    /// Open the edit pane on this file, at this line (1-based) when one is known.
    OpenEditView {
        /// The file to open.
        path: PathBuf,
        /// The line to put the cursor on, `None` for the top of the file.
        line: Option<u32>,
    },
    /// Open a commit's diff in the main area, in a tab of its own: the graph's `enter` or click on a commit.
    OpenCommit {
        /// The repository the Git tab shows, which may not be the session's.
        repo: PathBuf,
        /// The full hash.
        hash: String,
        /// The subject, for the tab's title.
        subject: String,
    },
    /// Open the compare view of `branch` with `current` (the checked-out branch) in the main area: the Git tab's `enter`
    /// or click on a branch row.
    OpenCompare {
        /// The repository the Git tab shows, which may not be the session's.
        repo: PathBuf,
        /// The branch to compare.
        branch: String,
        /// The branch it is compared with.
        current: String,
    },
    /// Open this file in the edit pane's marked view: the whole file with its unstaged changes marked, scrolled to the
    /// first (the Git tab's `enter`, `o` and a double click on a file row).
    OpenMarked {
        /// The file's absolute path.
        path: PathBuf,
    },
    /// Put this text in the prompt (the notes tab's `s`). The prompt gains it at the cursor; the view does not send it.
    InsertPrompt(String),
    /// Put this quote of a page in the prompt and give the prompt the keys, for the operator's comment. A comment spoken
    /// in voice mode carries the quote while it is in the prompt.
    CommentQuote(String),
    /// Send this approval of a quote to the agent now; the prompt's draft stays.
    ApproveQuote(String),
    /// Save one setting of the Settings tab where `save` names (settings.json, web-search.json, or the session). The
    /// app sends it to the host as [`crate::app::AppCommand::SaveSetting`]; the tab stays open.
    SaveSetting {
        /// Where the change is written.
        save: crate::settings::SaveKey,
        /// The new value.
        value: serde_json::Value,
    },
    /// Show the theme `name` on the whole screen without saving it (the Settings tab's Theme row, while the cursor moves
    /// through the choices). Enter saves it; Esc asks for the saved one again.
    PreviewTheme(String),
    /// Save the glyph tier to `save` (the Glyphs row) and draw with it. `None` is `auto`: the set the terminal gets,
    /// which the host works out and sends back after the save.
    SetGlyphs {
        /// Where the tier is saved (the user's settings file).
        save: crate::settings::SaveKey,
        /// The tier to draw with and save; `None` saves `auto`.
        mode: Option<IconMode>,
    },
    /// Run this slash command, without the slash, as if the operator had typed it (the Settings tab's buttons: `model`,
    /// `restart`, `update`).
    RunCommand(String),
    /// The word typed into a search field that `/` opened names a slash command and the search finds nothing: put
    /// `/word` in the prompt, when the prompt is empty, and give it the keys.
    TypeCommand(String),
    /// Copy this text to the clipboard (the notes tab's `y`, the edit pane's).
    CopyText(String),
    /// Copy this text to the clipboard without a notice: a copy in the browser, which says nothing in any browser.
    CopyQuietly(String),
    /// Show this subagent run's transcript in the main area, as a tab of its own (the Agents tab's Enter, a click on its
    /// row, or `o`): the run's id and the label its tab shows (its task label, see `panel::label::task_label`).
    OpenRun {
        /// The run's id, as the run panel's snapshot names it.
        id: String,
        /// The run's task label.
        label: String,
    },
    /// Give the keys back to the prompt (the Jobs tab's shell, on `ctrl+\`; the Files search's `esc` when `ctrl+p` opened
    /// it from the prompt): the panel is unfocused.
    GivePromptKeys,
    /// Ask the operator to confirm cancelling background job `id` (the Jobs tab's `c`); a yes sends the cancel.
    StopJob {
        /// The job's id.
        id: String,
        /// The job's title, for the confirm box.
        title: String,
    },
    /// Ask the operator to confirm stopping subagent run `id` for good (the Jobs tab's `c`); a yes sends the stop.
    StopRun {
        /// The run's id.
        id: String,
        /// The run's title, for the confirm box.
        title: String,
    },
    /// Open this web address in the operator's browser (an extension tab's `o`, such as a dashboard).
    OpenUrl(String),
    /// Ask the operator for the text to send to subagent run `id` (the Jobs tab's `s`): a reply when the run waits
    /// for one, else a steering message.
    ReplyRun {
        /// The run's id.
        id: String,
        /// The run's title, for the input box.
        title: String,
    },
    /// Send the operator's answer `answer` to question `id` (the Board's details: the option picked, or the text written
    /// with `e`). The answer goes to the session and to the agent as the operator's message.
    AnswerQuestion {
        /// The question's inbox id.
        id: String,
        /// The option picked, or the text written.
        answer: String,
    },
    /// Mark inbox item `id` done (the Todo tab's `d` on a question): the question leaves Needs you.
    DoneInbox {
        /// The thread's or question's inbox id.
        id: String,
    },
    /// Open the file `path` in the side tab that takes it (the Files tab's `enter` on a file another tab opens, such as a
    /// PDF or an image). The app selects the first view whose [`SideView::accepts`] says yes; when none does, it says which extension
    /// the file needs.
    OpenFile {
        /// The file's absolute path.
        path: PathBuf,
    },
    /// Attach an image to the prompt (a PDF view's Send page): the app saves it as a clipboard image and marks it in the
    /// prompt.
    AttachImage {
        /// The encoded image.
        bytes: Vec<u8>,
        /// Its MIME type, such as `image/png`.
        mime: String,
    },
}

/// A box a view wants drawn centred over the whole screen (the Git tab's commit and push boxes). The app draws it
/// after everything else — over the transcript, the side column, the prompt and the footer — with the cursor hidden,
/// and hands the keys to the view that owns it while [`SideView::modal`] is true.
pub trait ViewOverlay {
    /// Draws the box into `area` (the whole screen).
    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>);
}

/// One view of the side panel. A view draws its body, takes the keys and mouse events it is given, and says what
/// its icon shows.
pub trait SideView: Any {
    /// Stable id (`"agents"`), used for the unseen set and for [`SidePanel::select`].
    fn id(&self) -> &'static str;
    /// Name shown next to the icon in the header.
    fn title(&self) -> &str;
    /// The icon in the strip.
    fn icon(&self) -> ViewIcon;
    /// Short text after the name in the header (`"2/3 running"`). Empty by default.
    fn meta(&self) -> String {
        String::new()
    }
    /// The entry on show, from 1, and how many the tab holds, when there is another to step to: the column draws a
    /// row over the body with a button each way, which press the view's `←` and `→`.
    fn items(&self) -> Option<(usize, usize)> {
        None
    }
    /// For a hosted view: its zoom level label (`"100%"`), appended to the host tab's meta in the header. `None` by
    /// default.
    fn zoom_label(&self) -> Option<String> {
        None
    }
    /// The icon's badge. [`Badge::None`] by default.
    fn badge(&self) -> Badge {
        Badge::None
    }
    /// Whether the view holds a failure the operator has not seen yet: its icon then shows a red dot ahead of the count
    /// (see [`Badge::Alert`]). `false` by default.
    fn alert(&self) -> bool {
        false
    }
    /// Whether the view is loading: its icon shimmers until the first content arrives. `false` by default.
    fn loading(&self) -> bool {
        false
    }
    /// Whether the view stays the last tab: a view registered later goes before it (the Settings tab). `false` by
    /// default.
    fn stays_last(&self) -> bool {
        false
    }
    /// Whether the view's icon in the strip and the rail shimmers (its loading mark). Defaults to [`SideView::loading`].
    fn icon_loading(&self) -> bool {
        self.loading()
    }
    /// Width the view wants on a `total`-column screen, or `None` for the user's width. The panel takes the larger
    /// of the two (see [`SidePanel::width`]).
    fn wanted_width(&self, _total: u16) -> Option<u16> {
        None
    }
    /// Draws the body into `area`.
    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>);
    /// A key while the panel is focused (not `Esc`, not `alt+0`). Returns whether the view used it.
    fn on_key(&mut self, _key: KeyEvent) -> bool {
        false
    }
    /// A mouse event over the body (`area` is the body; `wheel` the steps of one wheel event). Returns whether the view
    /// used it.
    fn on_mouse(&mut self, _ev: MouseEvent, _area: Rect, _wheel: Wheel) -> bool {
        false
    }
    /// A left button is down on the body at `at`, or it moved off or came up (`None`): a view lights the item under the
    /// button before the click, as the transcript's path links do. The click itself still comes through
    /// [`SideView::on_mouse`] on release. Does nothing by default.
    fn press_at(&mut self, _at: Option<Position>) {}
    /// The request this view's last key press left for the app ([`ViewRequest`]), taken once. `None` by default.
    fn take_request(&mut self) -> Option<ViewRequest> {
        None
    }
    /// Whether the view takes the file `path`, which the Files tab opens with [`ViewRequest::OpenFile`]. An extension's
    /// tab names its file types here. `false` by default.
    fn accepts(&self, _path: &Path) -> bool {
        false
    }
    /// Opens `path`, which [`SideView::accepts`] said yes to. Does nothing by default.
    fn open_file(&mut self, _path: &Path) {}
    /// The document the view shows, when it shows one (the PDF view's file).
    fn open_document(&self) -> Option<&Path> {
        None
    }
    /// Goes to the page that shows line `line` (from 1) of the source `file`, when the view's document has it.
    fn show_source_line(&mut self, _file: &Path, _line: u32) -> bool {
        false
    }
    /// The agent's open proposals, as (source file, old text): a view that shows that document boxes them.
    fn show_proposals(&mut self, _proposed: &[(PathBuf, String)]) {}
    /// Whether the tab shows documents: the panel draws the path line at its top ([`path_line`]). `false` by default.
    fn shows_documents(&self) -> bool {
        false
    }
    /// A call of the agent's `document` tool ([`document::DocCall`]): the view that shows documents takes it and answers it,
    /// now or when it can. Any other view hands it back, as the default does.
    fn agent_call(&mut self, call: document::DocCall) -> Option<document::DocCall> {
        Some(call)
    }
    /// The tab this view is hosted by, for a view with no tab of its own (the PDF view, hosted by the Canvas tab). A
    /// hosted view gets no icon in the strip; [`SidePanel::register`] gives it to the panel's hosted list. `None` by
    /// default.
    fn host(&self) -> Option<&'static str> {
        None
    }
    /// For a host tab: the id of the hosted view its selected entry shows, `None` when the entry is the tab's own. The
    /// panel then draws that hosted view in the tab and gives it the keys and mouse events first. `None` by default.
    fn hosted_shown(&self) -> Option<&'static str> {
        None
    }
    /// For a host tab: lists the hosted view `hosted` as an entry labelled `label` (the file it opened) and shows that
    /// entry. Does nothing by default.
    fn show_hosted(&mut self, _hosted: &'static str, _label: &str) {}
    /// Gives the view the terminal's image mode and capabilities for the images it draws. Does nothing by default.
    fn set_image_caps(&mut self, _mode: ImageMode, _caps: Caps) {}
    /// The kitty escapes the view queued while drawing, to write after the frame is flushed. `None` by default.
    fn take_kitty_write(&mut self) -> Option<Vec<u8>> {
        None
    }
    /// Whether the view has a picture (kitty or sixel) on the terminal's screen. The terminal would move it with the text
    /// when it scrolls rows, so the app scrolls none while this is `true`: every view that draws pictures says so here.
    /// `false` by default.
    fn shows_picture(&self) -> bool {
        false
    }
    /// Whether a sixel picture of the view moved or was removed, so the whole screen must be repainted once. `false` by
    /// default.
    fn take_full_repaint(&mut self) -> bool {
        false
    }
    /// Whether the view's body is a picture that lies under the text (the browser's page). Then nothing may be written over it:
    /// no slide brings another tab's text across it, and the `?` list takes it off the screen. `false` by default.
    fn is_picture(&self) -> bool {
        false
    }
    /// Removes the view's images from the terminal, for a view that is not drawn. Does nothing by default.
    fn hide_images(&mut self) {}
    /// Pasted text while the panel is focused. Returns whether the view took it; `false` by default.
    fn on_paste(&mut self, _text: &str) -> bool {
        false
    }
    /// The keys the focused pane answers, as the `?` overlay lists them and the foot hint names them (`move`, `open`,
    /// `esc back`): the list follows the view's own pane. Empty by default: the overlay then lists the panel's keys.
    fn key_help(&self) -> &'static [KeyHelp] {
        &[]
    }
    /// The foot's words while the column has the keys, for a view whose key list is too long for the foot: the `?` list
    /// still gives [`SideView::key_help`] whole. `None` by default: the foot names the keys of `key_help`.
    fn foot_hint(&self) -> Option<&'static str> {
        None
    }
    /// The view draws the panel's foot row itself, for buttons in it, and gets the mouse there. False: the panel writes its
    /// key hint, as for every view by default.
    fn draw_foot(&mut self, _row: Rect, _buf: &mut Buffer, _theme: &Theme) -> bool {
        false
    }
    /// Whether something of this view goes on while it is not on the screen (a browser): a still dot on its icon says so.
    fn runs(&self) -> bool {
        false
    }
    /// Whether the panel's foot draws this view's keys: the column has the focus and no takeover is up. Called before
    /// each draw. A view whose foot does not show them draws one key line of its own, so the keys show once. Nothing by
    /// default.
    fn set_foot_keys(&mut self, _shown: bool) {}
    /// Whether the view has a box open ([`ViewOverlay`]) and must keep every key: the panel then hands it `Esc` and
    /// `alt+0` too, and only does its own thing with a key the view did not use. `false` by default.
    fn modal(&self) -> bool {
        false
    }
    /// Whether the view has an inner focus that `Esc` should leave before the panel gives its keys back (the browser's
    /// URL line). `false` by default: `Esc` then unfocuses the panel, as it always has.
    fn takes_esc(&self) -> bool {
        false
    }
    /// Whether the view has the keys for `alt+1`..`alt+9` and `alt+0` (a focused terminal, which sends them to its program):
    /// the panel then changes no tab with them while the view has the focus. `false` by default.
    fn takes_alt_digits(&self) -> bool {
        false
    }
    /// Whether the view has the keys for `ctrl+c` and `ctrl+d` (a focused terminal sends them to its program): the app's
    /// Ctrl+C double press (quit) then does not run while the view has the focus. `false` by default.
    fn takes_quit_keys(&self) -> bool {
        false
    }
    /// Whether a text field of the view has the keys (a filter row, a name being typed, a picker's query): a `/` is then
    /// typed text. `false` by default.
    fn takes_text(&self) -> bool {
        false
    }
    /// The inner pane that has the keys, when the view has more than one (`list`, `path`): the prompt frame names it
    /// after the tab (`keys: side panel · Files · path`). `None` by default: a view with one pane is named by its tab.
    fn pane(&self) -> Option<&'static str> {
        None
    }
    /// Moves the keys to the next (`forward`) or the previous inner pane. Returns false when the view has no other pane
    /// to move to, and then Tab and Shift+Tab go on as they did (to the prompt). Called only for a Tab or Shift+Tab the
    /// view did not use. `false` by default.
    fn cycle_pane(&mut self, _forward: bool) -> bool {
        false
    }
    /// Called when the panel loses the keys (a click outside it, a collapse): a view with a focus of its own gives it
    /// up here. Does nothing by default.
    fn lost_focus(&mut self) {}
    /// Whether a press at `ev` over the body (`area` is the body) starts a drag the view takes: its moves and the
    /// release then come to [`SideView::on_mouse`] too. `false` by default.
    fn grabs_press(&self, _ev: MouseEvent, _area: Rect) -> bool {
        false
    }
    /// Whether a `/` while the view's list has the keys opens its filter (the Git and Files tabs). `false` by
    /// default: the `/` then goes to the prompt.
    fn slash_filters(&self) -> bool {
        false
    }
    /// Whether a `/` typed on the view's list goes straight into its search field, which then finds as the word is typed
    /// (the Settings tab): the app holds nothing back to see whether the word names a command. `false` by default.
    fn slash_searches(&self) -> bool {
        false
    }
    /// Empties the view's search field and leaves it. Does nothing by default.
    fn clear_search(&mut self) {}
    /// The box to draw over the whole screen, while the view has one. `None` by default.
    fn overlay(&mut self) -> Option<&mut dyn ViewOverlay> {
        None
    }
    /// A left press at `at` while the view's box ([`SideView::overlay`]) is on the screen: its buttons are the view's to run.
    /// Nothing by default.
    fn overlay_click(&mut self, _at: Position) {}
    /// The view as [`Any`], for [`SidePanel::view`].
    fn as_any(&self) -> &dyn Any;
    /// The view as mutable [`Any`], for [`SidePanel::view_mut`].
    fn as_any_mut(&mut self) -> &mut dyn Any;
    /// Advances the view's own timers to `now`. `shown` says whether the column draws this view now. Returns true when
    /// the screen must be drawn again. A view with no timers keeps the default.
    fn tick_shown(&mut self, _now: Instant, _shown: bool) -> bool {
        false
    }
    /// When the view next needs [`SideView::tick_shown`], given whether it is shown. `None` while it needs none.
    fn deadline_shown(&self, _now: Instant, _shown: bool) -> Option<Instant> {
        None
    }
}

/// What the panel did with a mouse event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseOutcome {
    /// Not the panel's: the caller may use it.
    Ignored,
    /// The panel or its view used it.
    Consumed,
    /// A resize drag set the width; carries the new width in percent (already applied, clamped).
    Resize(u16),
    /// A click on one of the rail's main-view icons (its index in the main views, see
    /// [`SidePanel::set_main_views`]): the app switches the main area's view, as a click on its tab does.
    MainView(usize),
}

/// The side panel. See the [module docs](self).
pub struct SidePanel {
    views: Vec<Box<dyn SideView>>,
    /// The line at the top of the tab that shows documents, where a path is typed or pasted (see [`path_line`]).
    path_line: path_line::PathLine,
    /// Where the path line was drawn last; empty while it is not shown.
    line_area: Rect,
    /// The buttons to the entry before and after, as last drawn (see [`SideView::items`]).
    item_buttons: Option<[Rect; 2]>,
    /// A request of the panel's own (the path line's file to open), taken before the view's.
    own_request: Option<ViewRequest>,
    /// The views hosted by another tab (see [`SideView::host`]). They have no tab of their own: the host draws them while
    /// its selected entry shows them. Not in [`SidePanel::view_ids`], not in the strip.
    hosted: Vec<Box<dyn SideView>>,
    current: usize,
    /// Whether the column has the keys is [`KeyOwner::Side`] here.
    keys: Keyboard,
    width_pct: u16,
    unseen: HashSet<&'static str>,
    slide: Option<Slide>,
    low_motion: bool,
    wheel: Wheel,
    icons: IconMode,
    /// The clock's zero: animation steps count from here.
    epoch: Instant,
    /// Where the last render put the panel (`None` before the first render).
    layout: Option<Layout>,
    /// Icon rectangles of the last render (header strip or rail), by view index.
    hits: Vec<(usize, Rect)>,
    /// The main area's views (see [`crate::panel::tabs`]), which the collapsed rail stacks at its bottom, and the one on
    /// show. The app sets them before each render.
    main: Vec<crate::panel::tabs::Slot>,
    /// Index in `main` of the view on show.
    main_selected: usize,
    /// The rail's main-view icon rectangles of the last render, by index in `main`.
    main_hits: Vec<(usize, Rect)>,
    /// Whether the rail shows instead of the panel, and whether the column was asked for.
    shape: Shape,
    /// A divider drag is in progress: the app sets it before each draw (see [`SidePanel::set_dragging`]).
    dragging: bool,
    /// The animation step the last [`SidePanel::tick`] saw.
    last_step: u64,
    /// A tab id asked for before its view was registered (see [`SidePanel::select_when_registered`]). Any selection
    /// clears it, so the operator's pick wins over a view that registers later.
    wanted: Option<String>,
    /// The `?` overlay is open: the focused panel shows the current tab's keys over its body until `Esc` or `?`.
    help: bool,
}

/// The shape of the column, and whether the operator asked for it.
#[derive(Debug, Clone, Copy, Default)]
struct Shape {
    /// Collapsed by the user (the choice; the rail may also show because the screen is narrow).
    collapsed: bool,
    /// The app says the screen is too narrow for the panel: the rail shows, or the column takes the body over once the
    /// operator expanded it (see [`SidePanel::takes_over`]).
    narrow: bool,
    /// Whether the column was asked for, and by whom.
    asked: Asked,
}

/// Whether the column was asked for. Asked-for, it stays on screen until it is collapsed, whether or not its view has
/// anything to show yet (a column that vanishes on its own reads as a key that did not work). Collapsing clears it;
/// `Esc` does not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Asked {
    /// Not asked for: the column shows only while its view has something to show.
    #[default]
    No,
    /// Open because a saved layout said so ([`SidePanel::mark_asked`]), and the operator has not touched it this
    /// session: the welcome screen may take the width back while it shows (see `App::welcome_needs_room`).
    Restored,
    /// The operator asked: a tab key, `alt+0`, `alt+\`, a click in it, or the keys given to it.
    Operator,
}

/// A view switch in flight.
#[derive(Debug, Clone, Copy)]
struct Slide {
    /// Index of the view that slides out.
    from: usize,
    /// `+1` when the new view comes from the right (a later tab), `-1` from the left.
    dir: i8,
    start: Instant,
}

/// Where the last render put the panel.
#[derive(Debug, Clone, Copy)]
struct Layout {
    /// The whole panel, divider included.
    area: Rect,
    /// The header row.
    header: Rect,
    /// The view's body.
    body: Rect,
    /// The collapse button of the header, or the expand button of the rail.
    button: Rect,
    /// This render drew the rail.
    rail: bool,
}

impl SidePanel {
    /// The panel's own alt keys: tabs, step, width, focus. `None` when the key is not chrome (the view may have it).
    fn chrome_key(&mut self, code: KeyCode) -> Option<bool> {
        Some(match code {
            KeyCode::Char('0') => self.settings_key(),
            KeyCode::Char('1'..='9') => self.tab_key(KeyEvent::new(code, KeyModifiers::ALT)),
            KeyCode::Char('-') => {
                self.set_width_pct(self.width_pct.saturating_sub(WIDTH_STEP_PCT));
                true
            }
            KeyCode::Char('=' | '+') => {
                self.set_width_pct(self.width_pct.saturating_add(WIDTH_STEP_PCT));
                true
            }
            _ => return None,
        })
    }

    /// `alt+0`: the Settings tab, shown and given the keys. With the keys already, it gives them back to the editor. False
    /// when no Settings tab is registered: the key is not the panel's then.
    fn settings_key(&mut self) -> bool {
        let Some(index) = self.views.iter().position(|v| v.id() == SETTINGS_ID) else {
            return false;
        };
        if self.focused() && self.current == index {
            self.keys.give_back(KeyOwner::Side);
            return true;
        }
        self.expand_on_ask();
        self.keys.take(KeyOwner::Side);
        self.select_index(index)
    }

    /// `alt+1`..`alt+9`: select a tab and hand it the keys. The Settings tab has no number (its key is `alt+0`), so a
    /// number that falls on it is not the panel's.
    fn tab_key(&mut self, key: KeyEvent) -> bool {
        let KeyCode::Char(c @ '1'..='9') = key.code else {
            return false;
        };
        let index = usize::from(u8::try_from(c).unwrap_or(b'1') - b'1');
        if index >= self.views.len() || self.views[index].id() == SETTINGS_ID {
            return false; // no such tab: the key is not the panel's
        }
        self.expand_on_ask();
        // Choosing a tab hands it the keys: its own letters (`n` in Notes, `/` in Files, `space` in Git) must reach
        // the view, not the prompt. Esc (or alt+0) gives them back — and the tab stays on screen, empty or not.
        self.keys.take(KeyOwner::Side);
        self.select_index(index)
    }

    /// Shows the view `id` and gives the column the keys, as `alt+N` does (the column expands if it was collapsed).
    /// False when no view has that id.
    pub fn focus_view(&mut self, id: &str) -> bool {
        let Some(index) = self.views.iter().position(|v| v.id() == id) else {
            return false;
        };
        self.expand_on_ask();
        self.keys.take(KeyOwner::Side);
        self.select_index(index)
    }

    /// A panel with `views` (the first one current), not focused, at the default width. `low_motion` turns every
    /// animation off: switches are instant and nothing pulses or shimmers.
    #[must_use]
    pub fn new(views: Vec<Box<dyn SideView>>, low_motion: bool) -> Self {
        Self {
            views,
            path_line: path_line::PathLine::default(),
            line_area: Rect::default(),
            item_buttons: None,
            own_request: None,
            hosted: Vec::new(),
            current: 0,
            keys: Keyboard::default(),
            width_pct: DEFAULT_WIDTH_PCT,
            unseen: HashSet::new(),
            slide: None,
            low_motion,
            wheel: Wheel::default(),
            icons: IconMode::Unicode,
            epoch: Instant::now(),
            layout: None,
            hits: Vec::new(),
            main: Vec::new(),
            main_selected: 0,
            main_hits: Vec::new(),
            shape: Shape::default(),
            dragging: false,
            last_step: 0,
            wanted: None,
            help: false,
        }
    }

    /// Adds `view` after the built-ins and the views registered before it, and returns its index. A view that
    /// [stays last](SideView::stays_last) keeps the end of the strip, so `view` goes before it. Its `alt+N` key is index
    /// `N-1`, so the built-ins keep their numbers; from index 8 on only a click on its header icon or the wheel over the
    /// header reach it. Returns `None` and leaves the panel as it is when a view with the same [`SideView::id`] is
    /// already there (ids must be unique: the unseen set and [`SidePanel::select`] go by id).
    ///
    /// A view that [`SideView::host`] names a tab is hosted by it: it has no tab, goes to the hosted list, and the index
    /// returned is its host's. A host that is not registered refuses it (`None`).
    ///
    /// The built-in Todo tab is not registered here: the host builds it in `side_panel()` (`app/side.rs`) with the
    /// other five views. Nothing calls `register` in the app today, because Node has no side-tab registration API
    /// (no `registerTab`, `registerView`, `registerPanel`, `sideTab`, `addTab` or `panelTab` in `extensions/`, `lib/`
    /// or `bin/`). It is the hook for a future extension bridge. The unit tests in `panel/side/tests.rs` cover it.
    pub fn register(&mut self, view: Box<dyn SideView>) -> Option<usize> {
        if self.views.iter().chain(&self.hosted).any(|v| v.id() == view.id()) {
            return None;
        }
        if let Some(host) = view.host() {
            let index = self.views.iter().position(|v| v.id() == host)?;
            self.hosted.push(view);
            return Some(index);
        }
        let id = view.id();
        let index = if view.stays_last() {
            self.views.len()
        } else {
            self.views
                .iter()
                .position(|v| v.stays_last())
                .unwrap_or(self.views.len())
        };
        // Views after `index` move one place: the current one and a slide in flight follow the view they showed.
        if !self.views.is_empty() && index <= self.current {
            self.current += 1;
        }
        if let Some(slide) = self.slide.as_mut()
            && index <= slide.from
        {
            slide.from += 1;
        }
        self.views.insert(index, view);
        if self.wanted.as_deref() == Some(id) {
            self.go_at(index, Instant::now());
        }
        Some(index)
    }

    /// The id of the hosted view the current view's selected entry shows (see [`SideView::hosted_shown`]).
    fn hosted_shown_id(&self) -> Option<&'static str> {
        self.views.get(self.current)?.hosted_shown()
    }

    /// The index in `hosted` of the hosted view the current view shows.
    fn hosted_index(&self) -> Option<usize> {
        let id = self.hosted_shown_id()?;
        self.hosted.iter().position(|v| v.id() == id)
    }

    /// The view on show: the hosted view its host shows, else the current view. `None` without views.
    fn active(&self) -> Option<&dyn SideView> {
        match self.hosted_index() {
            Some(i) => self.hosted.get(i).map(AsRef::as_ref),
            None => self.views.get(self.current).map(AsRef::as_ref),
        }
    }

    /// Tells the view on show where the held left button is (see [`SideView::press_at`]).
    pub(crate) fn press_at(&mut self, at: Option<Position>) {
        if let Some(view) = self.active_mut() {
            view.press_at(at);
        }
    }

    /// The view on show, mutably (see [`SidePanel::active`]).
    fn active_mut(&mut self) -> Option<&mut dyn SideView> {
        match self.hosted_index() {
            Some(i) => self.hosted.get_mut(i).map(AsMut::as_mut),
            None => self.views.get_mut(self.current).map(AsMut::as_mut),
        }
    }

    /// The id of the view on show (see [`SidePanel::active`]): the current view, or the hosted view its tab shows.
    #[must_use]
    pub fn active_id(&self) -> Option<&'static str> {
        self.active().map(SideView::id)
    }

    /// Tells the host of hosted view `hosted` that the view opened `label`: the host lists it as an entry and shows it
    /// (see [`SideView::show_hosted`]). Returns whether `hosted` is a hosted view with a host on the panel.
    pub fn show_in_host(&mut self, hosted: &str, label: &str) -> bool {
        let Some(view) = self.hosted.iter().find(|v| v.id() == hosted) else {
            return false;
        };
        let (id, Some(host)) = (view.id(), view.host()) else {
            return false;
        };
        let Some(index) = self.views.iter().position(|v| v.id() == host) else {
            return false;
        };
        self.views[index].show_hosted(id, label);
        true
    }

    /// Selects the view with `id`, or, when no view has that id yet, remembers it: the view that registers with the id
    /// later is selected then (unless a selection came in between). Returns whether the view was there already.
    pub fn select_when_registered(&mut self, id: &str) -> bool {
        if self.select(id) {
            return true;
        }
        self.wanted = Some(id.to_owned());
        false
    }

    /// Sets the icon set of the strip (the `nerd` config value gives [`IconMode::Nerd`]).
    pub fn set_icon_mode(&mut self, mode: IconMode) {
        self.icons = mode;
    }

    /// The icon set the strip draws with: a view that replaces another (the Files tab, once the session folder is
    /// known) takes its glyphs from here, so the choice the app made before it existed is not lost.
    #[must_use]
    pub fn icon_mode(&self) -> IconMode {
        self.icons
    }

    /// The wheel steps the views scroll by (`panel.wheelLines`, `panel.wheelRows`).
    pub fn set_wheel(&mut self, wheel: Wheel) {
        self.wheel = wheel;
    }

    /// Turns animations off (`true`) or on.
    pub fn set_low_motion(&mut self, low_motion: bool) {
        self.low_motion = low_motion;
        if low_motion {
            self.slide = None;
        }
    }

    /// The id of the current view, `None` without views.
    #[must_use]
    pub fn current_id(&self) -> Option<&'static str> {
        self.views.get(self.current).map(|v| v.id())
    }

    /// The ids of the views in strip order: the order of the expanded header's tabs and of the collapsed rail's icons.
    #[must_use]
    pub fn view_ids(&self) -> Vec<&'static str> {
        self.views.iter().map(|v| v.id()).collect()
    }

    /// `1 Agents · 2 Canvas · 3 Browser · …`: each tab with the `alt+N` key that selects it, in strip order (the
    /// first nine; the rest are reached by a click or the wheel over the header). What the first expand of a session prints, so the header's numbers
    /// and the foot hint's `alt+1-9` mean something.
    #[must_use]
    pub fn tab_order(&self) -> String {
        self.views
            .iter()
            .enumerate()
            .take(9)
            .map(|(i, v)| format!("{} {}", i + 1, v.title()))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// Selects the view with `id`. Returns whether there is such a view.
    pub fn select(&mut self, id: &str) -> bool {
        match self.views.iter().position(|v| v.id() == id) {
            Some(i) => self.go_at(i, Instant::now()),
            None => false,
        }
    }

    /// Selects view `index`. Returns whether there is such a view. Selecting the current view only clears its unseen
    /// mark.
    pub fn select_index(&mut self, index: usize) -> bool {
        self.go_at(index, Instant::now())
    }

    /// Moves `delta` views on (negative: back), wrapping at both ends. Returns whether there are views.
    pub fn step(&mut self, delta: isize) -> bool {
        let len = self.views.len();
        if len == 0 {
            return false;
        }
        let len = isize::try_from(len).unwrap_or(isize::MAX);
        let to = (isize::try_from(self.current).unwrap_or(0) + delta).rem_euclid(len);
        self.go_at(usize::try_from(to).unwrap_or(0), Instant::now())
    }

    /// Whether the user collapsed the panel (it may show the rail without this, see [`SidePanel::shows_rail`]).
    #[must_use]
    pub fn collapsed(&self) -> bool {
        self.shape.collapsed
    }

    /// Collapses (`true`) or expands the panel. Collapsing takes the focus away; expanding clears the current view's
    /// unseen mark (it is visible now, unless the screen is narrow).
    pub fn set_collapsed(&mut self, collapsed: bool) {
        let was = self.shows_rail();
        self.shape.collapsed = collapsed;
        if collapsed {
            // Collapsing is the one thing that unasks for the column (Esc only gives the keys back).
            self.shape.asked = Asked::No;
        }
        self.after_shape(was);
    }

    /// Flips the column: returns the new state (`true` = collapsed). Where a rail shows (collapsed by the user, or the
    /// screen is narrow) the key expands it and asks for it, so it stays on screen with its tab's empty state even
    /// while the view has nothing to show yet; a narrow screen's column then takes the body over and has the keys. A
    /// restored column the welcome screen holds as the rail opens this way too: the key that opens a rail must not
    /// first collapse what only looks collapsed. Otherwise the key collapses.
    pub fn toggle_collapsed(&mut self) -> bool {
        if self.shows_rail() {
            self.expand_on_ask();
            if self.takes_over() {
                self.keys.take(KeyOwner::Side);
            }
        } else {
            self.set_collapsed(true);
        }
        self.shape.collapsed
    }

    /// Expands the column on the operator's ask (a key or a click): it is asked for and no longer collapsed, so the
    /// rail gives way to it at once (to the takeover on a narrow screen, see [`SidePanel::takes_over`]).
    fn expand_on_ask(&mut self) {
        let was = self.shows_rail();
        self.shape.collapsed = false;
        self.ask();
        self.after_shape(was);
    }

    /// Expands the column for a view something asked to show. A column only set to "not collapsed" hides again when the
    /// view on it has nothing to show yet. False on a screen too narrow to hold it beside the chat: nothing changes then,
    /// the chat is not taken off the screen for a request the operator did not make.
    pub fn expand_for_view(&mut self) -> bool {
        if self.shape.narrow && !self.takes_over() {
            self.set_collapsed(false);
            return false;
        }
        self.expand_on_ask();
        true
    }

    /// The app says whether the screen is too narrow for the panel: the rail shows even while expanded is chosen,
    /// unless the operator expanded the column (see [`SidePanel::takes_over`]).
    pub fn set_narrow(&mut self, narrow: bool) {
        let was = self.shows_rail();
        self.shape.narrow = narrow;
        self.after_shape(was);
    }

    /// Gives the body back to what the operator just opened in it: a column that has taken it over goes back to its rail.
    /// Without this the opened file had the keys behind a column that covered it (`x`, `y` in the marked view discarded a
    /// change nobody saw). A column beside the main view stays.
    pub fn step_aside(&mut self) {
        if self.takes_over() {
            self.shape.asked = Asked::Restored;
            self.after_shape(false);
        }
    }

    /// Whether the rail shows instead of the panel: collapsed by the user, or the screen is too narrow and the column
    /// is not taken over.
    #[must_use]
    pub fn shows_rail(&self) -> bool {
        self.shape.collapsed || (self.shape.narrow && !self.takes_over())
    }

    /// Whether the column takes the whole body over: the screen is narrower than the panel needs (`set_narrow`), and
    /// the operator asked for the column and has not collapsed it. The chat is not drawn then, and the column has the keys
    /// (`Esc` gives them back). Only the header's collapse button or `alt+\` gives the chat back. A narrow screen with
    /// nothing asked for keeps the rail, and a screen wide enough never takes over.
    #[must_use]
    pub fn takes_over(&self) -> bool {
        self.shape.narrow && !self.shape.collapsed && self.shape.asked == Asked::Operator
    }

    /// Columns of the rail in the current icon mode: 3 (Nerd, unicode) or 4 (ascii).
    #[must_use]
    pub fn rail_width(&self) -> u16 {
        collapsed::width(self.icons)
    }

    /// Applies what a change from `was` rail to the current state means: the rail takes the focus and any drag away,
    /// the panel coming back clears the current view's unseen mark.
    fn after_shape(&mut self, was: bool) {
        if self.shows_rail() {
            self.keys.give_back(KeyOwner::Side);
            self.dragging = false;
            self.lose_focus();
        } else if was && let Some(v) = self.views.get(self.current) {
            self.unseen.remove(v.id());
        }
    }

    /// Whether the panel has the keys.
    #[must_use]
    /// Whether the current view wants `Esc` for its own inner focus (see [`SideView::takes_esc`]).
    pub fn view_takes_esc(&self) -> bool {
        self.line_has_keys() || self.active().is_some_and(SideView::takes_esc)
    }

    /// Where a `/` typed while the panel has the keys goes: into a text field of the view, to the view's filter, or to
    /// the prompt (see [`SlashRoute`]).
    #[must_use]
    pub fn slash_route(&self) -> SlashRoute {
        match self.active() {
            _ if self.line_has_keys() => SlashRoute::View,
            Some(v) if v.takes_text() || v.slash_searches() => SlashRoute::View,
            Some(v) if v.slash_filters() => SlashRoute::Filter,
            _ => SlashRoute::Prompt,
        }
    }

    /// The inner pane of the current view that has the keys (see [`SideView::pane`]), `None` for a one-pane view.
    #[must_use]
    pub fn current_pane(&self) -> Option<&'static str> {
        self.active().and_then(SideView::pane)
    }

    /// The title of the current view (`Git`), `None` with no view.
    #[must_use]
    pub fn current_title(&self) -> Option<&str> {
        self.views.get(self.current).map(|v| v.title())
    }

    /// Whether the panel has the keys.
    pub fn focused(&self) -> bool {
        self.keys.is(KeyOwner::Side)
    }

    /// Shares the app's [`Keyboard`], in place of the panel's own.
    pub(crate) fn share_keys(&mut self, keys: Keyboard) {
        self.keys = keys;
    }

    /// Gives the panel (`true`) or takes back (`false`) the keys. A column that is given the keys was asked for: it stays
    /// on screen when the keys leave again (see [`SidePanel::asked`]).
    pub fn set_focused(&mut self, focused: bool) {
        if focused {
            self.keys.take(KeyOwner::Side);
            self.ask();
        } else {
            self.keys.give_back(KeyOwner::Side);
            self.lose_focus();
        }
    }

    /// The current view is told the panel lost the keys (see [`SideView::lost_focus`]).
    fn lose_focus(&mut self) {
        self.path_line.set_focused(false);
        if let Some(view) = self.active_mut() {
            view.lost_focus();
        }
    }

    /// Whether a press at `ev` over the body starts a drag the current view takes (see [`SideView::grabs_press`]).
    #[must_use]
    pub fn grabs_press(&self, ev: MouseEvent) -> bool {
        let Some(layout) = self.layout else {
            return false;
        };
        !self.shows_rail()
            && layout.body.contains(Position::new(ev.column, ev.row))
            && self.active().is_some_and(|view| view.grabs_press(ev, layout.body))
    }

    /// The moves and the release of a drag the current view took (see [`SideView::grabs_press`]): they go to the view
    /// wherever the pointer is, so a thumb or a card follows it out of the body and the release is not lost.
    pub fn drag_view(&mut self, ev: MouseEvent) {
        let Some(layout) = self.layout else {
            return;
        };
        let wheel = self.wheel;
        if let Some(view) = self.active_mut() {
            view.on_mouse(ev, layout.body, wheel);
        }
    }

    /// Whether the operator asked for the column (a tab key, `alt+0`, `alt+\` or a click in it) and has not collapsed it
    /// since. The app draws the column for an asked-for panel even while its view has nothing to show: see
    /// [`SidePanel::set_collapsed`]. Collapsing clears it; the rail's own showing is [`SidePanel::shows_rail`].
    #[must_use]
    pub fn asked(&self) -> bool {
        self.shape.asked != Asked::No
    }

    /// Marks the column as asked for, as a tab key does: a restored expanded layout uses it (see
    /// `App::with_side_layout`). Collapsing clears it.
    pub fn mark_asked(&mut self) {
        self.shape.asked = if self.shape.collapsed {
            Asked::No
        } else {
            Asked::Restored
        };
    }

    /// The operator asked for the column this session (a key or a click): it is theirs now, not the saved layout's.
    pub(crate) fn ask(&mut self) {
        self.shape.asked = Asked::Operator;
    }

    /// Whether the column is open only because the saved layout restored it (the operator has not touched it yet).
    #[must_use]
    pub fn open_by_restore(&self) -> bool {
        self.shape.asked == Asked::Restored
    }

    /// Marks view `id` as having unseen content. The current view never shows it as unseen, and selecting a view
    /// clears its mark; while the rail shows the current view is not visible either, so it is marked too. Unknown ids
    /// are ignored.
    pub fn mark_unseen(&mut self, id: &str) {
        let rail = self.shows_rail();
        if let Some((i, v)) = self.views.iter().enumerate().find(|(_, v)| v.id() == id)
            && (i != self.current || rail)
        {
            self.unseen.insert(v.id());
        }
    }

    /// The main area's views, in tab order, and the index of the one on show: what the collapsed rail stacks at its
    /// bottom (see [`crate::panel::tabs::Tabs::items`]). The app sets them before each render.
    pub fn set_main_views(&mut self, slots: Vec<crate::panel::tabs::Slot>, selected: usize) {
        self.main = slots;
        self.main_selected = selected;
    }

    /// The rail's main-view icons as the last render placed them, by index in the main views (see
    /// [`SidePanel::set_main_views`]): the rectangles a click switches the main area's view from.
    #[must_use]
    pub fn main_icon_hits(&self) -> &[(usize, Rect)] {
        &self.main_hits
    }

    /// The panel's width in percent of the screen, before a view's wanted width.
    #[must_use]
    pub fn width_pct(&self) -> u16 {
        self.width_pct
    }

    /// Sets the width in percent, clamped to [`WIDTH_MIN_PCT`]..=[`WIDTH_MAX_PCT`].
    pub fn set_width_pct(&mut self, pct: u16) {
        self.width_pct = pct.clamp(WIDTH_MIN_PCT, WIDTH_MAX_PCT);
    }

    /// The first view of type `T`, if there is one.
    #[must_use]
    pub fn view<T: Any>(&self) -> Option<&T> {
        self.views
            .iter()
            .chain(&self.hosted)
            .find_map(|v| v.as_any().downcast_ref::<T>())
    }

    /// The first view of type `T`, mutably, if there is one.
    pub fn view_mut<T: Any>(&mut self) -> Option<&mut T> {
        self.views
            .iter_mut()
            .chain(self.hosted.iter_mut())
            .find_map(|v| v.as_any_mut().downcast_mut::<T>())
    }

    /// Every view, in tab order and then the hosted ones, for the calls each view takes (the image mode, the kitty
    /// escapes, the files it opens).
    pub fn views_mut(&mut self) -> impl Iterator<Item = &mut dyn SideView> {
        self.views.iter_mut().chain(self.hosted.iter_mut()).map(AsMut::as_mut)
    }

    /// Handles a key. Returns whether the panel used it (the caller passes the rest on).
    ///
    /// While the current view is [`SideView::modal`] the panel is focused and the view gets every key first, `Esc` and
    /// `alt+0` included: its box keeps the keys until it closes.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if !self.focused() {
            self.help = false;
        }
        let modal = self.modal();
        if modal && self.view_key(key) {
            return true;
        }
        // The panel's own chrome stays its own whether or not a view has the keys: alt+1..9 (tabs),
        // alt+-/= (width), alt+0 (focus). Choosing a tab hands the view the keys, and a view must never swallow the key
        // that changes tabs or gives the keys back. A view that takes the alt digits (a focused terminal) keeps them.
        let view_takes_digits = self.focused()
            && matches!(key.code, KeyCode::Char('0'..='9'))
            && self.active().is_some_and(SideView::takes_alt_digits);
        if key.modifiers.contains(KeyModifiers::ALT)
            && !view_takes_digits
            && let Some(used) = self.chrome_key(key.code)
        {
            return used;
        }
        if self.focused() {
            if let Some(used) = self.path_line_key(key) {
                return used;
            }
            // The `?` overlay has the keys until it closes: `Esc` or `?` closes it, the rest is kept from the view.
            if self.help {
                self.help = !matches!(key.code, KeyCode::Esc | KeyCode::Char('?'));
                return true;
            }
            // Esc is the panel's unless the view is using it for an inner focus (the browser's URL line): the first Esc
            // leaves the field, the next hands the keys back to the prompt. On a takeover it hands them back too, and the
            // takeover stays on screen (its foot names the way back to the chat).
            if key.code == KeyCode::Esc && !self.view_takes_esc() {
                self.keys.give_back(KeyOwner::Side);
                return true;
            }
            if self.view_key(key) {
                return true;
            }
            // Tab and Shift+Tab the view did not use move the keys between its inner panes (see `SideView::cycle_pane`).
            if let Some(forward) = pane_direction(key)
                && self.active_mut().is_some_and(|v| v.cycle_pane(forward))
            {
                return true;
            }
            // A `?` the view does not use opens the tab's key list (a view's text field took it above).
            if key.code == KeyCode::Char('?') && !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
                self.help = true;
                return true;
            }
            return false;
        }
        false
    }

    /// Whether the `?` overlay is drawn: it belongs to the focused panel.
    fn help_open(&self) -> bool {
        self.focused() && self.help
    }

    /// The foot hint: who has the keys. A takeover names the way back to the chat, whether or not the column has the keys;
    /// a view that takes `Esc` gets its own inner hint instead, so its `Esc` reaches it first. The column with the keys
    /// names its focused pane's keys.
    fn chrome_hint(&self, takeover: bool) -> String {
        match (takeover, self.focused()) {
            (true, _) if self.view_takes_esc() => HINT_INNER_ESC.to_owned(),
            // A view that has Esc and the tab keys (the browser) names its own way back.
            (true, true) if self.keeps_its_keys() => self.focused_hint(),
            (true, _) => HINT_TAKEN_OVER.to_owned(),
            (false, true) => self.focused_hint(),
            (false, false) => HINT.to_owned(),
        }
    }

    /// Whether the current view has Esc and `alt+1`..`alt+9` for itself and says which key gives them back.
    fn keeps_its_keys(&self) -> bool {
        self.active()
            .is_some_and(|view| view.takes_alt_digits() && !view.key_help().is_empty())
    }

    /// The foot hint while the column has the keys: the focused pane's keys when the view lists them (see
    /// [`SideView::key_help`]), else the panel's own. The keys come after `esc back to prompt`, which is the way out.
    fn focused_hint(&self) -> String {
        if let Some(hint) = self.active().and_then(SideView::foot_hint) {
            return hint.to_owned();
        }
        if self.view_takes_esc() {
            return HINT_INNER_ESC.to_owned();
        }
        let view = self.active();
        let keys = view.map_or(&[][..], |v| v.key_help());
        if keys.is_empty() {
            return HINT_FOCUSED.to_owned();
        }
        let rows: Vec<String> = keys.iter().map(|k| format!("{} {}", k.key, k.action)).collect();
        // A view that keeps every key (a box, a focused shell) takes `Esc` itself, so it names no way back to the prompt,
        // and the `?` is not offered either: the view has that key.
        let (back, help) = if view.is_some_and(SideView::modal) {
            ("", "")
        } else {
            ("esc back to prompt · ", " · ? keys")
        };
        format!("{back}{}{help}", rows.join(" · "))
    }

    /// The `?` overlay over `body`: the current tab's keys (its own list, else the panel's), with the key column
    /// aligned, and how to close it on the last row.
    fn draw_help(&self, body: Rect, buf: &mut Buffer, theme: &Theme) {
        let Some(view) = self.active() else {
            return;
        };
        let keys = match view.key_help() {
            [] => PANEL_KEYS,
            own => own,
        };
        Clear.render(body, buf);
        let title = format!("{} keys", view.title());
        buf.set_stringn(
            body.x,
            body.y,
            &title,
            usize::from(body.width),
            theme.fg(Token::Accent).add_modifier(ratatui::style::Modifier::BOLD),
        );
        let key_cols = keys.iter().map(|k| k.key.width()).max().unwrap_or(0) + 2;
        for (i, k) in keys.iter().enumerate() {
            let Ok(row) = u16::try_from(i + 2) else {
                break;
            };
            let y = body.y.saturating_add(row);
            if y >= body.bottom() {
                break;
            }
            buf.set_stringn(body.x, y, k.key, usize::from(body.width), theme.fg(Token::Text));
            let action_x = body.x.saturating_add(u16::try_from(key_cols).unwrap_or(u16::MAX));
            if action_x < body.right() {
                buf.set_stringn(
                    action_x,
                    y,
                    k.action,
                    usize::from(body.right() - action_x),
                    theme.fg(Token::Dim),
                );
            }
        }
        foot_row(body, body.bottom() - 1, buf, theme, "esc or ? closes", Token::Dim);
    }

    /// Hands a key to the view on show; a hosted view's key it does not use goes on to its host (the Canvas tab's
    /// entry keys, `←`/`→`, still switch the entries while the PDF view is shown).
    fn view_key(&mut self, key: KeyEvent) -> bool {
        if let Some(i) = self.hosted_index()
            && self.hosted[i].on_key(key)
        {
            return true;
        }
        match self.views.get_mut(self.current) {
            Some(v) => v.on_key(key),
            None => false,
        }
    }

    /// The request the current view left for the app ([`ViewRequest`]), taken once; `None` when it left none or there
    /// is no view. The app calls this after every key it handed to the panel.
    pub fn take_request(&mut self) -> Option<ViewRequest> {
        if let Some(request) = self.own_request.take() {
            return Some(request);
        }
        self.active_mut()?.take_request()
    }

    /// Empties the current view's search field (see [`SideView::clear_search`]).
    pub(crate) fn clear_search(&mut self) {
        if let Some(view) = self.active_mut() {
            view.clear_search();
        }
    }

    /// Pasted text, to the current view. Returns whether it took the text. A text field of a view that has no paste of its own
    /// gets it as typed characters, in one line.
    pub fn paste(&mut self, text: &str) -> bool {
        if self.line_has_keys() {
            self.path_line.paste(text);
            return true;
        }
        let Some(view) = self.active_mut() else { return false };
        if view.on_paste(text) {
            return true;
        }
        if !view.takes_text() {
            return false;
        }
        for c in text.trim_end().chars().map(|c| if c.is_control() { ' ' } else { c }) {
            view.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        true
    }

    /// Whether a text field of the current view has the keys: the panel is focused and [`SideView::takes_text`] says so.
    #[must_use]
    pub fn takes_text(&self) -> bool {
        self.line_has_keys() || (self.focused() && self.active().is_some_and(SideView::takes_text))
    }

    /// Whether the operator types in a field of the column that is not in the tab that shows documents.
    pub(crate) fn types_elsewhere(&self) -> bool {
        let documents = self.views.get(self.current).is_some_and(|view| view.shows_documents());
        !documents && self.types()
    }

    /// Whether a field or a box of the column has the keys.
    pub(crate) fn types(&self) -> bool {
        self.takes_text() || self.modal()
    }

    /// Whether the current view has a box open and must keep every key: the panel is focused and
    /// [`SideView::modal`] says so.
    #[must_use]
    pub fn modal(&self) -> bool {
        self.focused() && self.active().is_some_and(SideView::modal)
    }

    /// Whether the focused view has the keys for `ctrl+c` and `ctrl+d` (see [`SideView::takes_quit_keys`]).
    pub fn takes_quit_keys(&self) -> bool {
        self.focused() && self.active().is_some_and(SideView::takes_quit_keys)
    }

    /// The current view's box ([`ViewOverlay`]) to draw over the whole screen; `None` while the rail shows (there is
    /// no view on screen then) or when the view has none.
    pub fn overlay(&mut self) -> Option<&mut dyn ViewOverlay> {
        if self.shows_rail() {
            return None;
        }
        self.active_mut()?.overlay()
    }

    /// A left press while the current view's box is on the screen: the box takes it, wherever it is, and keeps the keys.
    /// False when there is no box.
    pub fn overlay_click(&mut self, at: Position) -> bool {
        if self.overlay().is_none() {
            return false;
        }
        self.set_focused(true);
        if let Some(view) = self.active_mut() {
            view.overlay_click(at);
        }
        true
    }

    /// Whether a takeover has the body, and tells the current view whether the foot draws its keys: the column has the
    /// focus and no takeover is up (see [`SideView::set_foot_keys`]).
    fn takes_over_and_sync_foot_keys(&mut self) -> bool {
        let takeover = self.takes_over();
        // The foot names the inner `Esc` instead of the keys while the view takes `Esc` (see `focused_hint`): then the
        // view draws its own key line.
        let foot_keys = self.focused() && !takeover && !self.view_takes_esc();
        if let Some(view) = self.active_mut() {
            view.set_foot_keys(foot_keys);
        }
        takeover
    }

    /// Draws the panel into `area`: the divider on its left columns, the header row, and the current view's body (or
    /// the slide of the last switch). A column of [`CHROME_MIN_HEIGHT`] rows or more also gets the rule under the
    /// header, and at the foot a rule and the key hint; the body gets the rows left.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, now: Instant) {
        if area.width <= DIVIDER_COLS || area.height == 0 {
            self.layout = None;
            self.hits.clear();
            return;
        }
        let takeover = self.takes_over_and_sync_foot_keys();
        // A takeover has the whole body and no divider: a width drag there would change nothing on screen.
        let edge = if takeover { 0 } else { DIVIDER_COLS };
        if !takeover {
            self.draw_divider(area, buf, theme);
        }
        let slots: Vec<Slot> = (0..self.views.len()).map(|i| self.slot(i)).collect();
        let clock = Clock {
            ms: self.clock_ms(now),
            low_motion: self.low_motion,
        };
        let look = Look {
            mode: self.icons,
            clock,
            theme,
        };
        if self.shows_rail() {
            self.render_rail(area, buf, &slots, look);
            return;
        }
        let inner = Rect::new(area.x + edge, area.y, area.width - edge, area.height);
        let header_row = Rect::new(inner.x, inner.y, inner.width, 1);
        // Chrome (the rule under the header, the rule and key hint at the foot) needs a body row of its own; a column
        // shorter than `CHROME_MIN_HEIGHT` drops all three and keeps the header and the body.
        let chrome = inner.height >= CHROME_MIN_HEIGHT;
        let body = if chrome {
            Rect::new(inner.x, inner.y + 2, inner.width, inner.height - 4)
        } else {
            Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 1)
        };
        if chrome {
            let row = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
            let own = self.active_mut().is_some_and(|view| view.draw_foot(row, buf, theme));
            let hint = if own { String::new() } else { self.chrome_hint(takeover) };
            draw_chrome(inner, buf, theme, &hint, self.focused());
        }

        let names: Vec<String> = self.views.iter().map(|v| v.title().to_owned()).collect();
        let (button, hits) = self.draw_header(header_row, buf, look, &slots, &names);
        self.hits = hits;
        self.layout = Some(Layout {
            area,
            header: header_row,
            body,
            button,
            rail: false,
        });

        Clear.render(body, buf);
        if body.height == 0 || self.views.is_empty() {
            return;
        }
        let body = self.draw_path_line(body, buf, theme);
        let body = self.draw_items_row(body, buf, theme);
        if let Some(layout) = self.layout.as_mut() {
            layout.body = body;
        }
        let cx = RenderCtx {
            theme,
            low_motion: self.low_motion,
            now,
            icons: self.icons,
        };
        // The key list takes the whole body, so the view under it is not painted: it would queue its pictures again.
        if self.help_open() {
            if let Some(view) = self.active_mut().filter(|view| view.is_picture()) {
                view.hide_images();
            }
            self.draw_help(body, buf, theme);
            return;
        }
        match self.slide {
            Some(s) if s.from < self.views.len() => self.render_slide(s, body, buf, &cx),
            _ => self.render_active(body, buf, &cx),
        }
    }

    /// Whether the last render painted the current view's body: not as the rail, not with no rows (a dialog or the
    /// prompt taking the whole screen), and not under the key list. A view's pictures are not in the cells, so they may
    /// stay on the terminal only while this holds.
    #[must_use]
    pub fn body_painted(&self) -> bool {
        self.layout.is_some_and(|l| !l.rail && l.body.height > 0) && !self.help_open()
    }

    /// Draws the rail into `area` and records its hits.
    /// Draws the panel header row: the current view's icon, name and meta (with a hosted view's zoom level appended),
    /// and the strip of tabs. Returns the collapse button's rect and the strip's hit rectangles.
    fn draw_header(
        &self,
        header_row: Rect,
        buf: &mut Buffer,
        look: Look<'_>,
        slots: &[Slot],
        names: &[String],
    ) -> (Rect, Vec<(usize, Rect)>) {
        let Some(view) = self.views.get(self.current) else {
            return (Rect::default(), Vec::new());
        };
        let hosted_zoom = self.hosted_index().and_then(|i| self.hosted[i].zoom_label());
        let meta = with_zoom(view.meta(), hosted_zoom.as_deref());
        let hdr = Header {
            title: view.title(),
            meta: &meta,
            icon: view.icon(),
            slots,
            selected: self.current,
            keys: self.focused(),
            names,
        };
        let drawn = header::draw(header_row, buf, &hdr, look);
        (drawn.button, drawn.slots)
    }

    fn render_rail(&mut self, area: Rect, buf: &mut Buffer, slots: &[Slot], look: Look<'_>) {
        let main: Vec<collapsed::MainSlot> = self
            .main
            .iter()
            .map(|slot| collapsed::MainSlot {
                icon: crate::panel::tabs::glyph(&slot.view, self.icons),
                dirty: slot.dirty,
            })
            .collect();
        let rail = collapsed::Rail {
            slots,
            selected: self.current,
            main: &main,
            main_selected: self.main_selected,
        };
        let hits = collapsed::draw(area, buf, &rail, look);
        self.main_hits.clone_from(&hits.main);
        self.layout = Some(Layout {
            area,
            header: Rect::default(),
            body: Rect::default(),
            button: hits.button,
            rail: true,
        });
        self.hits = hits.icons;
    }

    /// Draws the view on show into `area`: the hosted view its tab shows, else the current view.
    /// Draws the row that steps between the current view's entries (see [`SideView::items`]) at the top of `body`, and
    /// returns what is left under it.
    fn draw_items_row(&mut self, body: Rect, buf: &mut Buffer, theme: &Theme) -> Rect {
        self.item_buttons = None;
        let Some((at, count)) = self.views.get(self.current).and_then(|view| view.items()) else {
            return body;
        };
        if body.height < 3 {
            return body;
        }
        let surface = theme.fg(Token::Text).patch(theme.bg(Token::SelectedBg));
        let (before, after) = (" ‹ ← ", " → › ");
        let counter = format!(" item {at} of {count} ");
        let end = body.right();
        let (x, _) = buf.set_stringn(body.x, body.y, before, usize::from(end - body.x), surface);
        let previous = Rect::new(body.x, body.y, x - body.x, 1);
        let (x, _) = buf.set_stringn(
            x,
            body.y,
            &counter,
            usize::from(end.saturating_sub(x)),
            theme.fg(Token::Dim),
        );
        let (next_end, _) = buf.set_stringn(x, body.y, after, usize::from(end.saturating_sub(x)), surface);
        self.item_buttons = Some([previous, Rect::new(x, body.y, next_end - x, 1)]);
        Rect::new(body.x, body.y + 1, body.width, body.height - 1)
    }

    /// A press on a button of that row steps the entry; false anywhere else.
    fn press_item_button(&mut self, pos: Position) -> bool {
        let Some([previous, next]) = self.item_buttons else {
            return false;
        };
        let code = if previous.contains(pos) {
            KeyCode::Left
        } else if next.contains(pos) {
            KeyCode::Right
        } else {
            return false;
        };
        if let Some(view) = self.views.get_mut(self.current) {
            view.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        }
        true
    }

    fn render_active(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        if let Some(view) = self.active_mut() {
            view.render(area, buf, cx);
        }
    }

    /// Draws both views of a switch in flight. The new view moves from [`motion::slide_start`] columns toward its side
    /// to rest; the old one follows the same path, that many columns behind.
    fn render_slide(&mut self, s: Slide, body: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let elapsed = u64::try_from(cx.now.saturating_duration_since(s.start).as_millis()).unwrap_or(u64::MAX);
        let rest = motion::slide_offset(body.width, elapsed, s.dir, self.low_motion);
        let dir = i32::from(s.dir);
        let old = rest - dir * motion::slide_start(body.width);
        let mut scratch = Buffer::empty(body);
        self.views[s.from].render(body, &mut scratch, cx);
        blit(&scratch, body, buf, old);
        let mut scratch = Buffer::empty(body);
        if let Some(view) = self.active_mut() {
            view.render(body, &mut scratch, cx);
        }
        blit(&scratch, body, buf, rest);
    }

    /// Advances the panel to `now`: ends a finished switch, and reports whether the screen must be drawn again (a
    /// switch moved, or an animated badge or shimmer reached its next frame). `false` while nothing moves.
    pub fn tick(&mut self, now: Instant) -> bool {
        let mut moved = false;
        if let Some(s) = self.slide {
            moved = true;
            if now.saturating_duration_since(s.start) >= SLIDE {
                self.slide = None;
            }
        }
        let step = self.clock_ms(now) / self.frame_ms(now);
        if step != self.last_step {
            self.last_step = step;
            moved |= self.animating(now);
        }
        moved
    }

    /// When the panel next needs a tick: the next frame ([`motion::FRAME_MS`] apart) while a switch, a shimmer or a
    /// pulsing dot runs, never later than the end of a switch. `None` while nothing moves, which is always the case
    /// with low motion (a switch is instant then, and nothing shimmers or pulses).
    #[must_use]
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        if !self.animating(now) {
            return None;
        }
        let frame = self.frame_ms(now);
        let next = self.epoch + Duration::from_millis((self.clock_ms(now) / frame + 1) * frame);
        let end = self.slide.map(|s| s.start + SLIDE).filter(|&e| e > now);
        Some(end.map_or(next, |e| e.min(next)))
    }

    /// Ticks every view's own timers ([`SideView::tick_shown`]). `shown` is the tab the column draws now, if any. A hosted
    /// view is shown when its host is and its entry is selected.
    pub fn tick_views(&mut self, now: Instant, shown: Option<&str>) -> bool {
        let on_show = self.hosted_shown_id();
        let mut moved = false;
        for view in &mut self.views {
            moved |= view.tick_shown(now, shown == Some(view.id()));
        }
        for view in &mut self.hosted {
            moved |= view.tick_shown(now, hosted_draws(view.as_ref(), shown, on_show));
        }
        moved
    }

    /// The earliest of the views' own deadlines (see [`SideView::deadline_shown`]).
    #[must_use]
    pub fn views_deadline(&self, now: Instant, shown: Option<&str>) -> Option<Instant> {
        let on_show = self.hosted_shown_id();
        let strip = self
            .views
            .iter()
            .filter_map(|view| view.deadline_shown(now, shown == Some(view.id())));
        let hosted = self
            .hosted
            .iter()
            .filter_map(|view| view.deadline_shown(now, hosted_draws(view.as_ref(), shown, on_show)));
        strip.chain(hosted).min()
    }

    /// Whether view `id` has unseen content (its tab carries the dot while it is not current).
    #[must_use]
    pub fn is_unseen(&self, id: &str) -> bool {
        self.unseen.contains(id)
    }

    /// The width of the panel on a `total`-column screen: [`SidePanel::rail_width`] while the rail shows. Else the
    /// user's width, unless the current view wants more: then
    /// what it wants, up to `max_pct` percent of the screen. The cap is the view's: it never narrows the user's width.
    #[must_use]
    pub fn width(&self, total: u16, max_pct: u16) -> u16 {
        if self.shows_rail() {
            return self.rail_width();
        }
        let screen = u32::from(total);
        // The divider's columns beyond the first come out of the transcript, not the content: the content keeps the width
        // the percentage gives.
        let user = screen * u32::from(self.width_pct) / 100 + u32::from(DIVIDER_COLS - 1);
        let wanted = self.views.get(self.current).and_then(|v| v.wanted_width(total));
        let width = match wanted {
            None => user,
            Some(w) => {
                let cap = screen * u32::from(max_pct) / 100;
                user.max(u32::from(w).min(cap))
            }
        };
        u16::try_from(width).unwrap_or(u16::MAX)
    }

    /// Selects view `index` at `now`, starting a slide unless low motion is on.
    fn go_at(&mut self, index: usize, now: Instant) -> bool {
        if index >= self.views.len() {
            return false;
        }
        self.wanted = None;
        let id = self.views[index].id();
        if !self.shows_rail() {
            self.unseen.remove(id);
        }
        if index != self.current {
            let dir: i8 = if index > self.current { 1 } else { -1 };
            let from = self.current;
            self.current = index;
            let picture = [from, index].iter().any(|i| self.views[*i].is_picture());
            self.slide = (!self.low_motion && !picture).then_some(Slide { from, dir, start: now });
        }
        true
    }

    /// The strip's slot of view `i`, with its badge filtered by [`SidePanel::shown_badge`].
    fn slot(&self, i: usize) -> Slot {
        let v = &self.views[i];
        Slot {
            icon: v.icon(),
            badge: self.shown_badge(i),
            loading: v.icon_loading(),
        }
    }

    /// The badge that shows for view `i`, in this order: a red dot for an unseen failure, the count while it is
    /// non-zero, else a dot while the view has unseen content. Dots show only while the view is unseen and not current.
    fn shown_badge(&self, i: usize) -> Badge {
        let v = &self.views[i];
        let unseen_here = (i != self.current || self.shows_rail()) && self.unseen.contains(v.id());
        if v.alert() && unseen_here {
            return Badge::Alert;
        }
        match v.badge() {
            Badge::Count(n) if n > 0 => Badge::Count(n),
            Badge::Dot | Badge::Alert if unseen_here => Badge::Dot,
            _ if v.runs() && (i != self.current || self.shows_rail()) => Badge::Runs,
            _ => Badge::None,
        }
    }

    /// Whether a switch, a loading shimmer or a shown dot needs frames at `now` (always `false` with low motion).
    fn animating(&self, now: Instant) -> bool {
        let since = self
            .slide
            .map(|s| u64::try_from(now.saturating_duration_since(s.start).as_millis()).unwrap_or(u64::MAX));
        let loading = self.views.iter().any(|v| v.loading());
        let dot = (0..self.views.len()).any(|i| self.shown_badge(i) == Badge::Dot);
        motion::animating(since, loading, dot, self.low_motion)
    }

    /// The gap between two frames at `now`: [`motion::FRAME_MS`] while a switch slides or a view shimmers, half a pulse
    /// while only a dot pulses. The pulse is two still halves, so drawing it 20 times a second redrew an unchanged
    /// screen: a dot left on the Browser tab kept an idle session at 2 % CPU (2026-12-03).
    fn frame_ms(&self, now: Instant) -> u64 {
        let sliding = self
            .slide
            .is_some_and(|s| now.saturating_duration_since(s.start) < SLIDE);
        if sliding || self.views.iter().any(|v| v.loading()) {
            motion::FRAME_MS
        } else {
            motion::PULSE_PERIOD_MS / 2
        }
    }

    /// Milliseconds since the panel was made, at `now`.
    fn clock_ms(&self, now: Instant) -> u64 {
        u64::try_from(now.saturating_duration_since(self.epoch).as_millis()).unwrap_or(u64::MAX)
    }
}

/// Whether hosted view `view` is drawn now: its host is the tab on show and its entry is the one `on_show` names.
fn hosted_draws(view: &dyn SideView, shown: Option<&str>, on_show: Option<&str>) -> bool {
    shown.is_some() && view.host() == shown && on_show == Some(view.id())
}

/// The direction a Tab or Shift+Tab key moves the keys between a view's panes: `Some(true)` forward, `Some(false)`
/// back, `None` for any other key.
fn pane_direction(key: KeyEvent) -> Option<bool> {
    match key.code {
        KeyCode::Tab if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() => {
            Some(!key.modifiers.contains(KeyModifiers::SHIFT))
        }
        KeyCode::BackTab => Some(false),
        _ => None,
    }
}

/// What an empty tab says: `text` is `what is missing · how it fills`. The first part is on its own row in the muted
/// colour, the second under it in the dim one, wrapped to `width`. Every tab's empty state is drawn from this, so a new
/// user reads the whole sentence at any width.
pub(crate) fn empty_lines(text: &str, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let (what, how) = text.split_once(" · ").unwrap_or((text, ""));
    let width = usize::from(width);
    let mut lines = text::wrap(&Line::styled(what.to_owned(), theme.fg(Token::Muted)), width);
    if !how.is_empty() {
        lines.extend(text::wrap(&Line::styled(how.to_owned(), theme.fg(Token::Dim)), width));
    }
    lines
}

/// Draws [`empty_lines`] at the top of `area`.
pub(crate) fn draw_empty(area: Rect, buf: &mut Buffer, theme: &Theme, text: &str) {
    for (y, line) in (area.y..area.bottom()).zip(empty_lines(text, area.width, theme)) {
        buf.set_line(area.x, y, &line, area.width);
    }
}

/// One foot hint row at `y`: `text` in `token`, by whole items when the column is narrower than the text (see
/// [`text::fit_hint`]). Every side view
/// draws its keys through this, so all of them read the same way (`key action · key action`, lowercase keys, `P` for a
/// shifted key as the key prints, `esc …` last, at most two rows) and truncate the same way. Rows outside `area` are
/// dropped.
pub fn foot_row(area: Rect, y: u16, buf: &mut Buffer, theme: &Theme, text: &str, token: Token) {
    if y < area.y || y >= area.bottom() {
        return;
    }
    let line = Line::styled(text::fit_hint(text, usize::from(area.width)), theme.fg(token));
    buf.set_line(area.x, y, &line, area.width);
}

/// `rows` as the dim foot of `area`: the last row of `rows` on the last row of `area` (see [`foot_row`]). The rows that
/// do not fit are dropped from the top, so the last line — the one with `esc` in it — always shows.
pub fn foot(area: Rect, buf: &mut Buffer, theme: &Theme, rows: &[&str]) {
    let count = u16::try_from(rows.len()).unwrap_or(u16::MAX);
    let first = area.bottom().saturating_sub(count).max(area.y);
    for (i, text) in rows.iter().enumerate() {
        let Ok(i) = u16::try_from(i) else { break };
        let y = first.saturating_add(i);
        if y >= area.bottom() {
            break;
        }
        foot_row(area, y, buf, theme, text, Token::Dim);
    }
}

/// The rule under the header, the rule above the foot and the key hint `hint`, in the column `inner` (divider
/// excluded). The hint follows the focus: a column that has the keys says how to give them back, one that has not says
/// how to take them.
/// `meta` with a hosted view's zoom level appended (`1/2 · 125%`, or the level alone when `meta` is empty).
fn with_zoom(meta: String, zoom: Option<&str>) -> String {
    match zoom {
        Some(zoom) if meta.is_empty() => zoom.to_owned(),
        Some(zoom) => format!("{meta} · {zoom}"),
        None => meta,
    }
}

fn draw_chrome(inner: Rect, buf: &mut Buffer, theme: &Theme, hint: &str, focused: bool) {
    let rule_token = if focused {
        Token::BorderAccent
    } else {
        Token::BorderMuted
    };
    let rule = theme.fg(rule_token);
    let line = "─".repeat(usize::from(inner.width));
    buf.set_stringn(inner.x, inner.y + 1, &line, usize::from(inner.width), rule);
    buf.set_stringn(inner.x, inner.bottom() - 2, &line, usize::from(inner.width), rule);
    foot_row(inner, inner.bottom() - 1, buf, theme, hint, Token::Dim);
}

#[cfg(test)]
pub(crate) mod bench_guard_tests;
#[cfg(all(test, feature = "tab-bench"))]
pub(crate) mod perf_tests;
#[cfg(test)]
mod tests;
