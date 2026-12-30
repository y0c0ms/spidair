//! Transcript view: renders the conversation from the `AgentEvent` stream.
//!
//! Each user prompt, assistant text or thinking block, tool call, job and note is one block. A block caches its
//! lines for the last width; a render lays out only the blocks it shows, walking up from the newest one (or down
//! from the scroll position), so a long history costs nothing until it is scrolled to. Assistant text and thinking
//! are revealed smoothly with [`StreamReveal`](spidair_anim::StreamReveal): call [`Transcript::tick`] before drawing
//! and wake up at [`Transcript::next_deadline`].
//!
//! Scrolling: at the bottom the view follows new output; scrolled up, it stays on the text it shows whatever arrives and
//! whatever the size, and a button at its foot says that something new came in below (see [`place`]).

mod ask;
mod bar;
mod block;
mod brief;
mod card;
mod ending;
mod find;
mod history;
#[cfg(test)]
mod history_tests;
mod links;
#[cfg(test)]
mod links_tests;
mod place;
#[cfg(test)]
mod place_tests;
mod shell;
mod subagent;
mod thinking;
mod tool;
mod view;

use std::collections::HashMap;
use std::mem::take;
use std::time::{Duration, Instant};

use crate::text::slice_or_empty;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use serde_json::{Value, json};
use spidair_anim::FRAME_CAP;
use spidair_types::{
    AgentEvent, AssistantEvent, AssistantMessage, BashExecutionMessage, ContentBlock, Message, RequestWait, StopReason,
    ToolOutput, ids, without_voice_note,
};

use self::block::{Block, Ctx, Kind, Reveal, content_text};
pub(crate) use self::block::{image_label, size_text};
use self::find::Finds;
use self::history::Older;
pub use self::history::{OlderHistory, OlderPiece};
pub(crate) use self::links::PathText;
use self::place::Place;
use self::thinking::{ThinkingStyle, next_step_ms};
use self::tool::{Tool, UserShell};
use crate::component::Component;
use crate::panel::diagram;
use crate::panel::viewer::DiagramId;
use crate::prompt_frame::icons::IconMode;
use crate::scrollbar;
use crate::text;
use crate::theme::{Theme, Token};

/// [`Component::height`] counts at most this many rows (more than any screen; counting all would lay out the
/// whole history).
const HEIGHT_PROBE: usize = 512;

/// The scrollbar counts at most this many rows above and below the screen: a bar of a few dozen cells cannot tell
/// four thousand rows from forty thousand, and laying out every block to find out is the one thing this view never
/// does (see [`HEIGHT_PROBE`]). Both ends of the conversation stay exact: nothing above the first row, nothing below
/// the last one.
const ROWS_PROBE: usize = 2048;

/// How often the find bar counts its matches again while new output arrives: a streaming answer changes the text on
/// every frame, and a session of 240k tokens must stay responsive.
const FIND_RECHECK: Duration = Duration::from_millis(120);

/// Where the view is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scroll {
    /// At the bottom, following new output.
    Tail,
    /// The top row shows line `line` of block `block`.
    At { block: usize, line: usize },
}

/// What the last render showed.
#[derive(Debug, Clone, Copy)]
struct View {
    width: u16,
    height: u16,
    /// Block and line of the top row.
    top: (usize, usize),
    /// Where its first cell is on the screen.
    at: Position,
}

impl View {
    /// The view of a frame in `area` whose text is `width` columns wide.
    fn of(area: Rect, width: u16, top: (usize, usize)) -> Self {
        Self {
            width,
            height: area.height,
            top,
            at: area.as_position(),
        }
    }
}

/// The lines under the output of the user's own command: where the rest of a long one is, and how it ended.
fn shell_notes(b: &BashExecutionMessage) -> Vec<(String, Token)> {
    let mut notes = Vec::new();
    if b.truncated {
        let rest = match (&b.full_output_path, &b.full_output_error) {
            (Some(path), _) => format!("only the end is shown, all of it is in {path}"),
            (None, Some(why)) => format!("only the end is shown, all of it could not be saved: {why}"),
            (None, None) => "only the end is shown".to_owned(),
        };
        notes.push((rest, Token::Muted));
    }
    if b.cancelled {
        notes.push(("stopped".to_owned(), Token::Warning));
    } else if let Some(code) = b.exit_code.filter(|code| *code != 0) {
        notes.push((format!("exit {code}"), Token::Error));
    } else if b.output.trim().is_empty() {
        notes.push(("no output".to_owned(), Token::Muted));
    }
    notes
}

/// The conversation view.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent view switches: thinking, tool output, the scrollbar, the news below and the armed stop hint"
)]
pub struct Transcript {
    blocks: Vec<Block>,
    /// The older history of a resumed session, as the events it was read as, in order: all of it precedes every block.
    /// It is turned into blocks only when the view needs it (see [`Transcript::load_history`]).
    pending: Vec<AgentEvent>,
    /// What came before `pending`, still where it is stored (see [`Transcript::set_older`]).
    older: Option<Older>,
    /// Blocks that history added in front of the others, in all (see [`Transcript::prepended`]).
    prepended: usize,
    /// Block of each tool call id.
    tools: HashMap<String, usize>,
    /// Blocks of the assistant message being streamed, by content index.
    message: Vec<Option<usize>>,
    /// Blocks whose text is still being revealed.
    live: Vec<usize>,
    /// The block of the model request that waits now, and its wait (see [`Transcript::wait_started`]).
    wait: Option<(usize, RequestWait)>,
    /// When the reveal started moving: its frames are on a [`FRAME_CAP`] grid from here.
    epoch: Instant,
    now: Instant,
    show_thinking: bool,
    thinking_label: Option<String>,
    thinking_style: ThinkingStyle,
    tools_expanded: bool,
    /// One esc press has armed the stop of the run (see [`Transcript::set_stop_armed`]).
    stop_armed: bool,
    theme: Theme,
    /// The widest diagram that stays a placeholder (see [`Transcript::set_diagram_cap`]).
    diagram_cap: u16,
    scroll: Scroll,
    /// The text a scrolled-up view keeps on its top row (see [`Transcript::hold_place`]).
    place: Option<Place>,
    /// Something new came in below a view that does not show the end (see [`Transcript::note_news`]).
    news: bool,
    /// The row of the "new messages" button the last render drew.
    news_row: Option<Rect>,
    view: Option<View>,
    /// The layout row (block, line) each screen row of the last render drew (see [`Transcript::row_key`]).
    keys: Vec<(usize, usize)>,
    /// Whether the last render kept a column of its area for the scrollbar (see [`Transcript::text_width`]).
    bar: bool,
    /// Where the last render drew the scrollbar and the window it showed; `None` without one (see [`bar`]).
    drawn_bar: Option<bar::Drawn>,
    /// The find bar's matches, while one searches this transcript (see [`Transcript::find`]).
    find: Option<Finds>,
}

impl Default for Transcript {
    fn default() -> Self {
        Self::new()
    }
}

impl Transcript {
    /// An empty transcript that draws its glyphs in `mode`. A transcript from [`Transcript::new`] draws in the unicode set,
    /// so a transcript the app makes again takes the mode in force from here.
    pub fn with_icon_mode(mode: IconMode) -> Self {
        let mut transcript = Self::new();
        transcript.set_icon_mode(mode);
        transcript
    }

    /// An empty transcript that shows things as this one does: what a replaced conversation keeps of the user's
    /// settings.
    #[must_use]
    pub fn fresh_like(&self) -> Self {
        let mut fresh = Self::new();
        fresh.show_thinking = self.show_thinking;
        fresh.thinking_label.clone_from(&self.thinking_label);
        fresh.thinking_style = self.thinking_style;
        fresh.tools_expanded = self.tools_expanded;
        fresh.theme = self.theme.clone();
        fresh.diagram_cap = self.diagram_cap;
        fresh
    }

    /// Whether low motion is on (see [`Transcript::set_low_motion`]).
    pub fn low_motion(&self) -> bool {
        self.thinking_style.low_motion
    }

    /// An empty transcript with thinking collapsed to its line, tools collapsed, following the bottom.
    pub fn new() -> Self {
        Self {
            blocks: Vec::new(),
            pending: Vec::new(),
            older: None,
            prepended: 0,
            tools: HashMap::new(),
            message: Vec::new(),
            live: Vec::new(),
            wait: None,
            epoch: Instant::now(),
            now: Instant::now(),
            show_thinking: false,
            thinking_label: None,
            thinking_style: ThinkingStyle {
                icons: IconMode::Unicode,
                low_motion: false,
            },
            tools_expanded: false,
            stop_armed: false,
            theme: Theme::default(),
            diagram_cap: u16::MAX,
            scroll: Scroll::Tail,
            place: None,
            news: false,
            news_row: None,
            view: None,
            keys: Vec::new(),
            bar: false,
            drawn_bar: None,
            find: None,
        }
    }

    /// Blocks that history added in front of the others, in all. A block index taken at count `n` is `k` blocks further
    /// on once `prepended()` has grown by `k` (less once it has shrunk: old history was dropped again), so whoever keeps
    /// block indices (a selection) shifts them by the difference.
    pub fn prepended(&self) -> usize {
        self.prepended
    }

    /// Number of blocks (user prompts, text and thinking blocks, tool calls, notes).
    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    /// True before the first block (and before any history waiting to become one).
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty() && !self.has_history()
    }

    /// The widest mermaid diagram the transcript draws as a placeholder (see [`Transcript::set_diagram_cap`]).
    pub fn diagram_cap(&self) -> u16 {
        self.diagram_cap
    }

    /// The widest mermaid diagram, in columns, that is drawn as a placeholder; a wider fence stays a raw code block.
    /// The app sets it from the full terminal width (not the transcript's width, which the viewer narrows), so the
    /// decision changes only when the terminal is resized. A change lays every block out again.
    pub fn set_diagram_cap(&mut self, cap: u16) {
        if cap != self.diagram_cap {
            self.diagram_cap = cap;
            self.reset(|_| true);
        }
    }

    /// Applies an agent event that arrived at `now`.
    pub fn push(&mut self, ev: &AgentEvent, now: Instant) {
        self.now = now;
        self.find_stale();
        match ev {
            AgentEvent::AgentStart
            | AgentEvent::AgentEnd { .. }
            | AgentEvent::AgentSettled { .. }
            | AgentEvent::TurnStart
            | AgentEvent::TurnEnd { .. }
            | AgentEvent::MessageStart { .. }
            | AgentEvent::QueueUpdate { .. }
            | AgentEvent::Compacted
            // A job's output line is for the Jobs tab, not the transcript.
            | AgentEvent::JobProgress { .. }
            | AgentEvent::JobPid { .. }
            // A repair or a local summary shows as the notice the retry carries (a custom message), not as the blocks it replaced.
            | AgentEvent::SessionRepairs { .. }
            | AgentEvent::SessionDrop { .. }
            | AgentEvent::SessionCompaction { .. } => {}
            AgentEvent::MessageUpdate {
                assistant_message_event: e,
            } => self.stream(e),
            AgentEvent::RequestWait { wait } => self.wait_started(wait),
            AgentEvent::RequestWaitEnd { resumed, waited_ms } => self.wait_ended(*resumed, *waited_ms),
            AgentEvent::MessageEnd { message } => self.message_end(message),
            AgentEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
            } => {
                let now = self.now;
                self.call_block(tool_call_id, tool_name);
                self.update_tool(tool_call_id, tool_name, |t| {
                    t.args.clone_from(args);
                    t.start(now);
                });
            }
            AgentEvent::ToolExecutionUpdate {
                tool_call_id,
                tool_name,
                partial_result,
            } => self.update_tool(tool_call_id, tool_name, |t| t.output = Some(partial_result.clone())),
            AgentEvent::ToolExecutionEnd {
                tool_call_id,
                tool_name,
                result,
                duration_ms,
            } => {
                let now = self.now;
                let ms = *duration_ms;
                self.update_tool(tool_call_id, tool_name, |t| t.complete(result.clone(), now, ms));
            }
            AgentEvent::JobStarted { job_id, summary, .. } => {
                self.add(Kind::Label(format!("job {job_id} started: {summary}"), Token::Muted));
            }
            AgentEvent::JobFinished {
                job_id,
                result,
                cancelled,
                ..
            } => {
                let mut tool = Tool::finished("job", json!({}), result.clone());
                let verb = match (*cancelled, result.is_error) {
                    (true, _) => "cancelled",
                    (false, true) => "failed",
                    (false, false) => "finished",
                };
                tool.title = Some(format!("job {job_id} {verb}"));
                self.add(Kind::Tool(Box::new(tool)));
            }
        }
    }

    /// Appends a one-line note at the end (the app's own notices, such as a plan answered).
    pub fn push_note(&mut self, text: &str, token: Token, now: Instant) {
        self.now = now;
        self.add(Kind::Label(text.to_owned(), token));
    }

    /// The user's own command (`!command`) `id` started: its card runs until [`Transcript::user_shell_ended`].
    pub fn user_shell_started(&mut self, id: u64, command: &str, hidden: bool, now: Instant) {
        self.now = now;
        self.find_stale();
        self.update_shell(id, |t| {
            t.args = json!({ "command": command });
            t.user = Some(UserShell {
                hidden,
                ..UserShell::default()
            });
            t.start(now);
        });
    }

    /// The output of the user's own command `id` so far.
    pub fn user_shell_output(&mut self, id: u64, output: &str, now: Instant) {
        self.now = now;
        self.find_stale();
        self.update_shell(id, |t| t.output = Some(ToolOutput::text(output)));
    }

    /// The user's own command ended. The session's own event for the message comes too, now or once the active run is over:
    /// whichever is first ends the card, and the other changes nothing.
    pub fn user_shell_ended(&mut self, message: &BashExecutionMessage, now: Instant) {
        self.now = now;
        self.find_stale();
        self.user_shell_done(message);
    }

    fn user_shell_done(&mut self, b: &BashExecutionMessage) {
        let output = ToolOutput {
            is_error: b.cancelled || b.exit_code.is_some_and(|code| code != 0),
            ..ToolOutput::text(b.output.clone())
        };
        let now = self.now;
        self.update_shell(b.timestamp, |t| {
            t.args = json!({ "command": b.command });
            t.user = Some(UserShell {
                hidden: b.exclude_from_context == Some(true),
                stopped: b.cancelled,
                notes: shell_notes(b),
            });
            t.complete(output, now, None);
        });
    }

    /// Changes the card of the user's own command `id`, unless it has ended.
    fn update_shell(&mut self, id: u64, f: impl FnOnce(&mut Tool)) {
        let key = format!("user-shell-{id}");
        let ended = self
            .tools
            .get(&key)
            .is_some_and(|&i| matches!(&self.blocks[i].kind, Kind::Tool(t) if t.done));
        if !ended {
            self.update_tool(&key, "bash", f);
        }
    }

    /// Appends `text` as finished markdown at the end (a whole plan, which must stay readable after the dialog).
    pub fn push_markdown(&mut self, text: &str, now: Instant) {
        self.now = now;
        self.add(Kind::Text(Reveal::done(text, now)));
    }

    /// Shows thinking blocks in full, or collapses them to their one-line label (the default; ctrl+t expands).
    pub fn set_show_thinking(&mut self, show: bool) {
        if self.show_thinking != show {
            self.show_thinking = show;
            self.reset(|k| matches!(k, Kind::Thinking(_)));
        }
    }

    /// The label of hidden thinking blocks (Pi `setHiddenThinkingLabel`); `None` restores `Thinking...`.
    pub fn set_thinking_label(&mut self, label: Option<String>) {
        if self.thinking_label != label {
            self.thinking_label = label;
            self.reset(|k| matches!(k, Kind::Thinking(_)));
        }
    }

    /// The icon set of every glyph the transcript draws: the spinner, the call marks, the prompt mark, the notices and
    /// the thinking dots. A change lays every block out again.
    pub fn set_icon_mode(&mut self, mode: IconMode) {
        if self.thinking_style.icons != mode {
            self.thinking_style.icons = mode;
            self.reset(|_| true);
        }
    }

    /// The icon set the transcript draws with.
    pub fn icon_mode(&self) -> IconMode {
        self.thinking_style.icons
    }

    /// Low motion: the thinking line keeps three still dim dots instead of the wave.
    pub fn set_low_motion(&mut self, on: bool) {
        if self.thinking_style.low_motion != on {
            self.thinking_style.low_motion = on;
            self.reset(|k| matches!(k, Kind::Thinking(_)));
        }
    }

    /// Shows tool output in full, or collapsed to its last lines.
    pub fn set_tools_expanded(&mut self, expanded: bool) {
        if self.tools_expanded != expanded {
            self.tools_expanded = expanded;
            self.reset(|k| matches!(k, Kind::Tool(_) | Kind::User(_, Some(_))));
        }
    }

    /// Whether one esc press has armed the stop of the run: the running calls then show `esc again to stop`, and
    /// their lines are laid out again.
    pub fn set_stop_armed(&mut self, on: bool) {
        if self.stop_armed != on {
            self.stop_armed = on;
            self.reset(|k| matches!(k, Kind::Tool(_)));
        }
    }

    /// Advances the streaming reveal to `now`, and the find bar's count when new output staled it. Returns true when
    /// the view changed (redraw).
    pub fn tick(&mut self, now: Instant) -> bool {
        self.now = now;
        let mut changed = false;
        let mut live = take(&mut self.live);
        live.retain(|&i| {
            let (moved, behind) = self.refresh(i);
            changed |= moved;
            behind
        });
        self.live = live;
        if self.find.as_ref().is_some_and(|finds| finds.stale && now >= finds.due) {
            self.find_recheck();
            changed = true;
        }
        changed
    }

    /// When the next frame is due for the reveal to move on (`None` when nothing is streaming): the next slot of a
    /// [`FRAME_CAP`] grid, so late wake-ups do not slow the frame rate down. A hidden thinking run that goes on wakes at
    /// the next step of the thinking line's wave instead. A find that new output staled asks for its recheck too.
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let into = now.saturating_duration_since(self.epoch).as_nanos() % FRAME_CAP.as_nanos();
        let into = Duration::from_nanos(u64::try_from(into).unwrap_or_default());
        let frames = self
            .live
            .iter()
            .any(|&i| self.next_step(i, now).is_none())
            .then(|| now + FRAME_CAP.saturating_sub(into));
        let steps = self.live.iter().filter_map(|&i| self.next_step(i, now)).min();
        [frames, steps, self.find_deadline()].into_iter().flatten().min()
    }

    /// When block `i` next changes by the clock alone: a running call at its spinner's next step, a hidden thinking run
    /// that goes on at the next step of its wave. `None` for a text that is being revealed.
    fn next_step(&self, i: usize, now: Instant) -> Option<Instant> {
        let (start, step): (_, fn(u64) -> u64) = match &self.blocks.get(i)?.kind {
            Kind::Tool(tool) if tool.is_running() => (tool.started?, |ms| {
                (ms / view::PULSE_MS + 1).saturating_mul(view::PULSE_MS)
            }),
            Kind::Thinking(r) if !self.show_thinking && r.ended.is_none() => (r.started?, next_step_ms),
            _ => return None,
        };
        let run_ms = u64::try_from(now.saturating_duration_since(start).as_millis()).unwrap_or(u64::MAX);
        Some(start + Duration::from_millis(step(run_ms)))
    }

    /// Scrolls by `lines`: negative toward older output, positive toward the bottom. Needs a previous render.
    pub fn scroll_by(&mut self, lines: i32) {
        let Some(view) = self.view else {
            return;
        };
        let n = usize::try_from(lines.unsigned_abs()).unwrap_or(usize::MAX);
        if lines < 0 {
            self.reveal_above(view.width, view.height, n + usize::from(view.height));
            let top = self.top_row(view.width, view.height);
            let (block, line) = self.up(top.0, top.1, n, view.width);
            // With nothing above to show the view did not move: it goes on following.
            if (block, line) != top {
                self.scroll = Scroll::At { block, line };
            }
        } else if lines > 0 && self.scroll != Scroll::Tail {
            let (block, line) = self.top_row(view.width, view.height);
            self.down(block, line, n, view);
        }
    }

    /// Scrolls up one screen (keeping one line of context).
    pub fn page_up(&mut self) {
        self.scroll_by(-self.page());
    }

    /// Scrolls down one screen.
    pub fn page_down(&mut self) {
        self.scroll_by(self.page());
    }

    /// Jumps to the bottom and follows new output again.
    pub fn scroll_to_bottom(&mut self) {
        self.scroll = Scroll::Tail;
    }

    /// Jumps to the first line (a document read from its start, such as a plan).
    pub fn scroll_to_top(&mut self) {
        self.reveal_all();
        self.scroll = Scroll::At { block: 0, line: 0 };
    }

    /// True when the view follows the bottom.
    pub fn is_at_bottom(&self) -> bool {
        self.scroll == Scroll::Tail
    }

    /// The top row the view shows: its scroll position (see [`Transcript::shown_top`]), or at the tail the top of the last
    /// render (the tail's top at `width` and `height` before the first one).
    fn top_row(&mut self, width: u16, height: u16) -> (usize, usize) {
        match (self.scroll, self.view) {
            (Scroll::Tail, Some(view)) => view.top,
            _ => self.shown_top(width, height),
        }
    }

    fn page(&self) -> i32 {
        let button = u16::from(self.news_row.is_some());
        self.view
            .map_or(1, |v| i32::from(v.height.saturating_sub(1 + button).max(1)))
    }

    fn stream(&mut self, e: &AssistantEvent) {
        match e {
            AssistantEvent::TextStart { content_index } => {
                let i = self.add(Kind::Text(Reveal::default()));
                self.map_content(*content_index, i);
            }
            AssistantEvent::ThinkingStart { content_index } => {
                let i = self.add(Kind::Thinking(Reveal::begun(self.now)));
                self.map_content(*content_index, i);
            }
            AssistantEvent::ThinkingEnd { content_index, .. } => {
                if let Some(i) = self.content_block(*content_index) {
                    self.end_run(i);
                }
            }
            AssistantEvent::TextDelta { content_index, delta }
            | AssistantEvent::ThinkingDelta { content_index, delta } => {
                if let Some(i) = self.content_block(*content_index) {
                    self.reveal_push(i, delta);
                }
            }
            AssistantEvent::ToolCallStart {
                content_index,
                id,
                name,
            } => {
                // A first piece with no id is a new call: its id comes with its end.
                if id.is_empty() {
                    self.tools.remove(id);
                }
                let i = self.call_block(id, name);
                self.map_content(*content_index, i);
            }
            AssistantEvent::ToolCallEnd {
                content_index,
                tool_call,
            } => {
                self.name_call(*content_index, &tool_call.id);
                self.update_tool(&tool_call.id, &tool_call.name, |t| {
                    t.args.clone_from(&tool_call.arguments);
                });
            }
            _ => {}
        }
    }

    /// The model request waits for a usage window or a refusal: one notice says why and until when. The next refusals of
    /// the same request change that notice, so hours of waiting leave one block, not one per try.
    fn wait_started(&mut self, wait: &RequestWait) {
        let kind = Kind::Notice(wait.notice(ids::now_ms(), "Esc"), Token::Warning);
        let block = match &self.wait {
            Some((i, _)) => {
                let i = *i;
                self.set_block(i, kind);
                i
            }
            None => self.add(kind),
        };
        self.wait = Some((block, wait.clone()));
    }

    /// The wait is over: its notice says how long it took and whether the turn went on.
    fn wait_ended(&mut self, resumed: bool, waited_ms: u64) {
        if let Some((block, wait)) = self.wait.take() {
            let text = wait.outcome(resumed, waited_ms);
            self.set_block(block, Kind::Notice(vec![text], Token::Dim));
        }
    }

    /// Shows `kind` in place of what block `i` holds.
    fn set_block(&mut self, i: usize, kind: Kind) {
        self.find_stale();
        self.note_news(i);
        if let Some(block) = self.blocks.get_mut(i) {
            block.kind = kind;
            block.reset();
        }
    }

    fn message_end(&mut self, message: &Message) {
        match message {
            Message::Assistant(a) => self.assistant_end(a),
            Message::User(u) => {
                let mut blocks = u.content.to_blocks();
                // The voice note in front of a spoken message is for the model, not for the screen.
                if let Some(ContentBlock::Text(first)) = blocks.first_mut() {
                    first.text = without_voice_note(&first.text).to_owned();
                }
                let brief = brief::take(&mut blocks);
                self.add(Kind::User(content_text(&blocks), brief));
            }
            Message::ToolResult(r) => {
                let output = ToolOutput {
                    content: r.content.clone(),
                    details: r.details.clone(),
                    is_error: r.is_error,
                };
                let now = self.now;
                self.update_tool(&r.tool_call_id, &r.tool_name, |t| t.complete(output, now, None));
            }
            Message::BashExecution(b) => self.user_shell_done(b),
            Message::Custom(c) if c.display => {
                let text = format!("[{}] {}", c.custom_type, c.content.text());
                self.add(Kind::Label(text, Token::CustomMessageLabel));
            }
            Message::BranchSummary(b) => {
                self.add(Kind::Label(
                    format!("[branch summary] {}", b.summary),
                    Token::CustomMessageLabel,
                ));
            }
            Message::CompactionSummary(c) => {
                let text = format!("[compaction: {} tokens summarized]", c.tokens_before);
                self.add(Kind::Label(text, Token::CustomMessageLabel));
            }
            _ => {}
        }
    }

    /// Completes the streamed blocks with the final message (or builds them when nothing streamed), then shows
    /// an error or abort.
    fn assistant_end(&mut self, a: &AssistantMessage) {
        for (ci, content) in a.content.iter().enumerate() {
            let existing = self.content_block(ci);
            match (content, existing) {
                (ContentBlock::Text(t), Some(i)) => {
                    self.reveal_complete(i, &t.text);
                    self.end_run(i);
                }
                (ContentBlock::Thinking(t), Some(i)) => {
                    self.reveal_complete(i, &t.thinking);
                    self.end_run(i);
                }
                (ContentBlock::Text(t), None) => {
                    let i = self.add(Kind::Text(Reveal::done(&t.text, self.now)));
                    self.end_run(i);
                }
                (ContentBlock::Thinking(t), None) => {
                    self.add(Kind::Thinking(Reveal::done(&t.thinking, self.now)));
                }
                (ContentBlock::ToolCall(c), _) => {
                    self.place_call(ci, &c.id, &c.name);
                    self.update_tool(&c.id, &c.name, |t| t.args.clone_from(&c.arguments));
                }
                (ContentBlock::Image(img), None) => {
                    self.add(Kind::Label(image_label(img), Token::Muted));
                }
                _ => {}
            }
        }
        self.message.clear();
        let error = a.error_message.as_deref();
        match a.stop_reason {
            StopReason::Error => {
                let text = format!("Error: {}", error.unwrap_or("unknown error"));
                self.add(Kind::Label(text, Token::Error));
            }
            StopReason::Aborted => {
                self.add(Kind::Label(
                    error.unwrap_or("Operation aborted").to_owned(),
                    Token::Error,
                ));
            }
            _ => {}
        }
    }

    fn add(&mut self, kind: Kind) -> usize {
        self.find_stale();
        self.blocks.push(Block::new(kind));
        let i = self.blocks.len() - 1;
        self.note_news(i);
        i
    }

    fn map_content(&mut self, content_index: usize, block: usize) {
        if self.message.len() <= content_index {
            self.message.resize(content_index + 1, None);
        }
        self.message[content_index] = Some(block);
    }

    fn content_block(&self, content_index: usize) -> Option<usize> {
        self.message.get(content_index).copied().flatten()
    }

    /// The block a call that begins is drawn in: its own. An id can come again (a server that numbers the calls of each
    /// answer, or sends none), and the call that ended under it keeps its block and its result.
    fn call_block(&mut self, id: &str, name: &str) -> usize {
        let ended = self
            .tools
            .get(id)
            .is_some_and(|&i| matches!(&self.blocks[i].kind, Kind::Tool(t) if t.done));
        if ended {
            self.tools.remove(id);
        }
        self.tool_block(id, name)
    }

    /// Gives the streamed block of content `content_index` the call's `id`: the first piece of a call may have had none.
    fn name_call(&mut self, content_index: usize, id: &str) {
        if let Some(i) = self.content_block(content_index) {
            self.tools.insert(id.to_owned(), i);
        }
    }

    /// The block of a call of the finished message: the one streamed at `content_index`, else one of its own.
    fn place_call(&mut self, content_index: usize, id: &str, name: &str) {
        if self.content_block(content_index).is_some() {
            self.name_call(content_index, id);
        } else {
            self.call_block(id, name);
        }
    }

    /// The block of tool call `id`, created when new.
    fn tool_block(&mut self, id: &str, name: &str) -> usize {
        if let Some(&i) = self.tools.get(id) {
            return i;
        }
        let i = self.add(Kind::Tool(Box::new(Tool::new(
            name,
            Value::Object(serde_json::Map::new()),
        ))));
        self.tools.insert(id.to_owned(), i);
        i
    }

    fn update_tool(&mut self, id: &str, name: &str, f: impl FnOnce(&mut Tool)) {
        let i = self.tool_block(id, name);
        let block = &mut self.blocks[i];
        if let Kind::Tool(t) = &mut block.kind {
            f(t);
        }
        block.invalidate();
        self.note_news(i);
        let block = &self.blocks[i];
        // A running call keeps its clock (spinner and time) moving: it stays in the live list until it ends.
        let running = matches!(&block.kind, Kind::Tool(t) if t.is_running());
        if running && !self.live.contains(&i) {
            self.live.push(i);
        }
    }

    fn reveal_mut(&mut self, i: usize) -> Option<&mut Reveal> {
        match &mut self.blocks.get_mut(i)?.kind {
            Kind::Text(r) | Kind::Thinking(r) => Some(r),
            _ => None,
        }
    }

    /// Marks the run of block `i` (a thinking run or a text) as over, at `self.now` (the first end counts). A text's
    /// layout depends on the end (an open mermaid fence falls back to its source), so the block is laid out again.
    fn end_run(&mut self, i: usize) {
        let now = self.now;
        if let Some(r) = self.reveal_mut(i) {
            r.ended.get_or_insert(now);
            if let Some(block) = self.blocks.get_mut(i) {
                block.invalidate();
            }
        }
    }

    /// Body lines received so far of the mermaid fence that the streamed answer is drawing, `None` when no streamed
    /// text ends inside one. The side panel shows it while the answer streams.
    pub fn drawing_lines(&self) -> Option<usize> {
        let text = self.blocks.iter().rev().find_map(|b| match &b.kind {
            Kind::Text(r) if r.ended.is_none() => Some(r.stream.text()),
            _ => None,
        })?;
        diagram::drawing_lines(text)
    }

    fn reveal_push(&mut self, i: usize, delta: &str) {
        self.find_stale();
        let now = self.now;
        if let Some(r) = self.reveal_mut(i) {
            r.stream.push(delta, now);
            if self.live.is_empty() {
                self.epoch = now;
            }
            if !self.live.contains(&i) {
                self.live.push(i);
            }
            self.refresh(i);
        }
    }

    /// Appends what the final text has beyond the streamed one (nothing when the stream was complete).
    fn reveal_complete(&mut self, i: usize, text: &str) {
        let rest = self
            .reveal_mut(i)
            .and_then(|r| text.strip_prefix(r.stream.text()))
            .filter(|rest| !rest.is_empty())
            .map(str::to_owned);
        if let Some(rest) = rest {
            self.reveal_push(i, &rest);
        }
    }

    /// Updates block `i` at `self.now`: (changed, still moving). A running call and a thinking run that is hidden
    /// while it goes on move with the clock; a text moves while its reveal is behind.
    fn refresh(&mut self, i: usize) -> (bool, bool) {
        let now = self.now;
        let show = self.show_thinking;
        let Some(block) = self.blocks.get_mut(i) else {
            return (false, false);
        };
        let r = match &mut block.kind {
            Kind::Tool(t) => return (t.is_running(), t.is_running()),
            Kind::Text(r) => r,
            Kind::Thinking(r) => {
                if !show && r.started.is_some() && r.ended.is_none() {
                    return (true, true);
                }
                r
            }
            _ => return (false, false),
        };
        let n = r.stream.visible_len(now);
        let behind = !r.stream.is_caught_up();
        if n == r.shown {
            return (false, behind);
        }
        r.shown = n;
        block.invalidate();
        self.note_news(i);
        (true, behind)
    }

    /// Lays the blocks `which` selects out from scratch (a toggle or the theme changed).
    fn reset(&mut self, which: impl Fn(&Kind) -> bool) {
        for b in self.blocks.iter_mut().filter(|b| which(&b.kind)) {
            b.reset();
        }
    }

    /// Height of block `i` at `width`, laying it out when needed.
    fn block_height(&mut self, i: usize, width: u16) -> usize {
        self.block_lines(i, width).len()
    }

    /// The lines of block `i` at `width`, laid out when needed.
    fn block_lines(&mut self, i: usize, width: u16) -> &[Line<'static>] {
        let expanded = self.tools_expanded || self.widened(i);
        let ctx = Ctx {
            theme: &self.theme,
            width,
            diagram_cap: self.diagram_cap,
            now: self.now,
            show_thinking: self.show_thinking,
            thinking_label: self.thinking_label.as_deref(),
            thinking_style: self.thinking_style,
            tools_expanded: expanded,
            cap: view::expanded_cap(self.widened(i)),
            stop_armed: self.stop_armed,
        };
        self.blocks[i].lines(&ctx)
    }

    /// The position `n` lines above (`block`, `line`), stopping at the top.
    fn up(&mut self, mut block: usize, mut line: usize, mut n: usize, width: u16) -> (usize, usize) {
        loop {
            if line >= n {
                return (block, line - n);
            }
            n -= line;
            if block == 0 {
                return (0, 0);
            }
            block -= 1;
            line = self.block_height(block, width);
        }
    }

    /// Moves `n` lines down from (`block`, `line`); back to following the tail when no more than a screen is left.
    fn down(&mut self, mut block: usize, mut line: usize, n: usize, view: View) {
        line += n;
        while block < self.blocks.len() && line >= self.block_height(block, view.width) {
            line -= self.block_height(block, view.width);
            block += 1;
        }
        self.scroll = if self.fills(block, line, view.width, view.height.saturating_add(1)) {
            Scroll::At { block, line }
        } else {
            Scroll::Tail
        };
    }

    /// True when at least `height` rows are left from (`block`, `line`) to the end.
    fn fills(&mut self, block: usize, line: usize, width: u16, height: u16) -> bool {
        let need = usize::from(height) + line;
        let mut have = 0;
        for i in block..self.blocks.len() {
            have += self.block_height(i, width);
            if have >= need {
                return true;
            }
        }
        false
    }

    /// The top row when the last line of the last block is on the bottom row.
    fn tail_top(&mut self, width: u16, height: u16) -> (usize, usize) {
        let mut need = usize::from(height);
        for i in (0..self.blocks.len()).rev() {
            let h = self.block_height(i, width);
            if h >= need {
                return (i, h - need);
            }
            need -= h;
        }
        (0, 0)
    }

    /// The width the text is drawn at, and whether the last column of the area is the scrollbar's. Only a
    /// conversation taller than the screen takes the column: one that fits keeps every column, and no line is ever
    /// drawn under the bar.
    fn text_width(&mut self, width: u16, height: u16) -> (u16, bool) {
        if width < 2 {
            return (width, false);
        }
        // Decided at the width the last render used, so a frame lays the text out at one width only: flipping to the
        // bar's width costs that one frame, and the two never trade places (a narrower text is taller, never shorter).
        let text = if self.bar { width - 1 } else { width };
        let over = self.overflows(text, height);
        match (over, self.bar) {
            (true, false) => (width - 1, true),
            (false, true) => (width, false),
            _ => (text, over),
        }
    }

    /// Whether the conversation is taller than `height` rows at `width`. Walks up from the newest block and stops one
    /// row past a screen, so it lays out only the blocks it reads.
    fn overflows(&mut self, width: u16, height: u16) -> bool {
        let want = usize::from(height) + 1;
        let mut have = 0;
        for i in (0..self.blocks.len()).rev() {
            have += self.block_height(i, width);
            if have >= want {
                return true;
            }
        }
        false
    }
}

/// A row of text taken from the transcript: its layout position, the text as drawn (with the padding column), and the
/// separator that joins it to the row above when both are one paragraph (see [`soft_join`]).
pub struct TextRow {
    /// Block and line of the row.
    pub key: (usize, usize),
    /// The row's text as drawn.
    pub text: String,
    /// Joins the row to the one above (a wrapped line); `None` starts a new row.
    pub join: Option<&'static str>,
}

impl Transcript {
    /// The layout row (block, line) that screen row `row` of the last render drew; `None` below the content.
    pub fn row_key(&self, row: u16) -> Option<(usize, usize)> {
        self.keys.get(usize::from(row)).copied()
    }

    /// The rows from `from` to `to` (both block and line, inclusive) as they were wrapped by the last render, scrolled
    /// out or not. Empty before the first render.
    pub fn rows_text(&mut self, from: (usize, usize), to: (usize, usize)) -> Vec<TextRow> {
        let mut out = Vec::new();
        let Some(view) = self.view else {
            return out;
        };
        let wrap = usize::from(view.width.saturating_sub(2));
        for i in from.0..=to.0.min(self.blocks.len().saturating_sub(1)) {
            let expanded = self.tools_expanded || self.widened(i);
            let ctx = Ctx {
                theme: &self.theme,
                width: view.width,
                diagram_cap: self.diagram_cap,
                now: self.now,
                show_thinking: self.show_thinking,
                thinking_label: self.thinking_label.as_deref(),
                thinking_style: self.thinking_style,
                tools_expanded: expanded,
                cap: view::expanded_cap(self.widened(i)),
                stop_armed: self.stop_armed,
            };
            let texts: Vec<String> = self.blocks[i].lines(&ctx).iter().map(line_text).collect();
            let first = if i == from.0 { from.1 } else { 0 };
            let last = if i == to.0 { to.1 } else { usize::MAX };
            for l in first..texts.len().min(last.saturating_add(1)) {
                let join = l.checked_sub(1).and_then(|p| soft_join(&texts[p], &texts[l], wrap));
                out.push(TextRow {
                    key: (i, l),
                    text: texts[l].clone(),
                    join,
                });
            }
        }
        out
    }

    /// The diagram a click on row `row` of the last render opens: the id of a placeholder row, `None` otherwise.
    pub fn diagram_at(&self, row: u16) -> Option<DiagramId> {
        let view = self.view?;
        let target = usize::from(row);
        // Rows from the top of the view, in the order `render` draws them.
        let mut rows = self.blocks.iter().skip(view.top.0).enumerate().flat_map(|(n, block)| {
            let first = if n == 0 { view.top.1 } else { 0 };
            (first..block.rows()).map(move |l| block.diagram_at(l))
        });
        rows.nth(target).flatten()
    }
}

impl Component for Transcript {
    fn height(&mut self, width: u16) -> u16 {
        self.reveal_below_top(width, HEIGHT_PROBE);
        let mut total = 0;
        for i in (0..self.blocks.len()).rev() {
            total += self.block_height(i, width);
            if total >= HEIGHT_PROBE {
                break;
            }
        }
        u16::try_from(total.min(HEIGHT_PROBE)).unwrap_or(u16::MAX)
    }

    #[expect(
        clippy::excessive_nesting,
        reason = "the frame is two loops over the blocks and their rows; the find bar's highlight of a row is one \
                  block more inside them, and splitting the drawing would hide the row it draws"
    )]
    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        if *theme != self.theme {
            self.theme = theme.clone();
            self.reset(|_| true);
        }
        self.drawn_bar = None;
        self.news_row = None;
        if area.width == 0 || area.height == 0 {
            return;
        }
        let height = area.height;
        self.fit_history(area.width, height);
        let (width, bar) = self.text_width(area.width, height);
        self.bar = bar;
        self.hold_place(width);
        let top = self.shown_top(width, height);
        // News is what the screen does not show. The button gets a row of its own, so it covers no text.
        self.news = self.has_news() && self.fills(top.0, top.1, width, height.saturating_add(1));
        let rows = height - u16::from(self.news && height > 1);
        self.view = Some(View::of(area, width, top));
        // A search that ran before the view had a width (the first frame after ctrl+f) placed no match: place it now.
        if self.find.as_ref().is_some_and(|finds| finds.at.is_none()) {
            self.locate_current();
        }
        let first = top.0.min(self.blocks.len());
        self.keys.clear();
        let (mut y, end) = (area.y, area.y + rows);
        for i in first..self.blocks.len() {
            if y >= end {
                break;
            }
            let (skip, expanded) = (
                if i == first { top.1 } else { 0 },
                self.tools_expanded || self.widened(i),
            );
            let ctx = Ctx {
                theme: &self.theme,
                width,
                diagram_cap: self.diagram_cap,
                now: self.now,
                show_thinking: self.show_thinking,
                thinking_label: self.thinking_label.as_deref(),
                thinking_style: self.thinking_style,
                tools_expanded: expanded,
                cap: view::expanded_cap(self.widened(i)),
                stop_armed: self.stop_armed,
            };
            // The find bar's highlights: the query again over the rows of a block with matches, so a frame reads the
            // rows it draws and never the whole history.
            let query = self
                .find
                .as_ref()
                .filter(|finds| finds.marked.get(i).copied().unwrap_or(false))
                .map(|finds| finds.query.clone());
            let current = self.find.as_ref().and_then(|finds| finds.at);
            let lines = self.blocks[i].lines(&ctx);
            for (l, line) in lines.iter().enumerate().skip(skip).take(usize::from(end - y)) {
                buf.set_style(Rect::new(area.x, y, width, 1), line.style);
                buf.set_line(area.x, y, line, width);
                self.keys.push((i, l));
                // The find bar's matches on this row, when its block has any (see [`paint_hits`]).
                if let Some(query) = &query {
                    let lit = current.filter(|&(b, r, _)| b == i && r == l).map(|(_, _, nth)| nth);
                    find::paint_hits(buf, Rect::new(area.x, y, width, 1), line, query, lit, &self.theme);
                }
                y += 1;
            }
        }
        if rows < height {
            self.draw_news_button(Rect::new(area.x, end, width, 1), buf, theme);
        }
        if bar {
            // The bar follows the scroll: the thumb is the screen's window over the whole conversation.
            let column = Rect::new(area.x + width, area.y, 1, height);
            let visible = self.keys.len();
            let above = self.rows_above(width, top);
            let below = self.rows_below(width);
            let (thumb_top, thumb_size) =
                scrollbar::thumb(above + visible + below, visible, above, usize::from(height));
            scrollbar::paint(buf, column, &self.theme, thumb_top, thumb_size);
            self.drawn_bar = Some(bar::Drawn {
                column,
                above,
                visible,
                below,
            });
        }
    }
}

/// The text of a line: its spans, styles dropped.
pub(super) fn line_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// Whether row `next` continues the paragraph of row `prev`, both laid out at `wrap` columns, and the separator that
/// joins them. Word wrapping breaks a line only when the next word does not fit on it, so the rows are one paragraph
/// when `prev` plus a space plus that word is wider than the line; the separator is nothing when the word is wider
/// than a whole line and `prev` fills it (a long word cut by the layout), else a space. Heuristic: rows of a quote
/// (`│ ` gutter) are compared without it; table rows, rules and rows that open a list, quote, heading or code fence
/// start a row of their own. A line of code that fills the width is taken for a wrapped one.
pub fn soft_join(prev: &str, next: &str, wrap: usize) -> Option<&'static str> {
    let (p, quoted) = content(prev)?;
    let (n, next_quoted) = content(next)?;
    if quoted != next_quoted || opens_block(n) {
        return None;
    }
    let limit = if quoted { wrap.checked_sub(2)? } else { wrap };
    let word = n.split(' ').next().unwrap_or_default();
    let (pw, ww) = (text::width(p), text::width(word));
    if pw + 1 + ww <= limit {
        return None;
    }
    Some(if ww > limit && pw + 1 >= limit { "" } else { " " })
}

/// A row's text without its padding and quote gutter, and whether it had one; `None` for rows that are not prose
/// (empty, rules, table rows).
fn content(row: &str) -> Option<(&str, bool)> {
    let t = row.trim();
    if t.is_empty() || t.contains(|c: char| "─┌┐└┘├┤┬┴┼".contains(c)) {
        return None;
    }
    match t.matches('│').count() {
        0 => Some((t, false)),
        1 => t.strip_prefix("│ ").map(|rest| (rest.trim(), true)),
        _ => None,
    }
}

/// Whether `text` starts a list item, a quote, a heading, a table or a code fence.
fn opens_block(text: &str) -> bool {
    if ["- ", "* ", "+ ", "> ", "# ", "|", "```", "~~~"]
        .iter()
        .any(|m| text.starts_with(m))
    {
        return true;
    }
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    digits > 0
        && slice_or_empty(text, digits..).starts_with(['.', ')'])
        && slice_or_empty(text, digits + 1..).starts_with(' ')
}
