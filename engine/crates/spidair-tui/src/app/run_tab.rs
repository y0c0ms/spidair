//! A subagent run's transcript in the main area: the run's session file (the child's conversation, as Pi writes it) read
//! into the same [`Transcript`] the Agent's view draws. The events are the ones a resumed session replays
//! ([`SessionTail`] goes through [`history_events`](crate::source::history_events)), so markdown, tool blocks, diffs,
//! thinking, images and colours are the main transcript's. A run's tab that is on is read again every [`POLL`], so the
//! child's messages arrive as it writes them; scroll, find, copy and the scrollbar act on the transcript on show
//! ([`App::shown_transcript`]).

use std::collections::HashSet;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use spidair_subagents::{RunNode, RunStatus};
use spidair_types::{AgentEvent, ContentBlock, Message, ToolCall, blocks_text};

use super::App;
use crate::component::Component;
use crate::footer::FooterData;
use crate::panel::side::agents::AgentsView;
use crate::panel::tabs::Current;
use crate::panel::viewer;
use crate::panel::{fmt_elapsed, fmt_tokens, shorten, state_glyph, state_kind, status_word};
use crate::prompt_frame::icons::IconMode;
use crate::source::SessionTail;
use crate::theme::{Theme, Token};
use crate::transcript::Transcript;

/// The tool a child asks its supervisor with: its calls show as questions (`<agent> asks:`), not as tool blocks.
const SUPERVISOR_TOOL: &str = "contact_supervisor";

/// How often the run's tab that is on reads its session file again while the run is going.
const POLL: Duration = Duration::from_millis(300);

/// One run's transcript: what its tab draws, fed from the run's session file. The exchange with the supervisor is
/// labelled: what the parent sent (`from supervisor`), each question the child asked (`<agent> asks:`) and the report
/// once the run has ended (`<agent> done:`).
pub(super) struct RunTranscript {
    pub(super) transcript: Transcript,
    tail: SessionTail,
    /// When the file was last read (`None` before the first read).
    read_at: Option<Instant>,
    /// Whether a read has happened once the run had ended: its last messages are in, and polling stops.
    read_after_end: bool,
    /// The run's agent, the label of its questions and report.
    agent: String,
    /// How the run ended, once it has (its report is labelled `done`, `failed` or `ended`).
    outcome: Option<RunStatus>,
    /// The first line of the child's latest reply: its report once the run has ended.
    last_reply: String,
    /// The `contact_supervisor` calls shown as questions; their results are left out with them.
    questions: HashSet<String>,
    /// Whether the report line is in (a run ends once).
    reported: bool,
    /// The run's model and thinking level, the line above the transcript (empty: none recorded).
    pub(super) header: String,
    /// The failure line of a failed run, read from its output file the first time the run shows as failed.
    failure: Option<String>,
    /// What the run's responses cost so far, in dollars (the frame's cost while the run's tab is in front).
    cost: f64,
    /// The context the run's last response used: its input and cache tokens (`None` before a response).
    context: Option<u64>,
}

impl RunTranscript {
    fn new(session: PathBuf, agent: String) -> Self {
        Self {
            transcript: Transcript::new(),
            tail: SessionTail::new(session),
            read_at: None,
            read_after_end: false,
            agent,
            outcome: None,
            last_reply: String::new(),
            questions: HashSet::new(),
            reported: false,
            header: String::new(),
            failure: None,
            cost: 0.0,
            context: None,
        }
    }

    /// Reads what the child appended since the last read into the transcript, at `now`; `ended` says whether the run
    /// has ended. True when the transcript changed.
    fn read(&mut self, now: Instant, ended: bool) -> bool {
        self.read_at = Some(now);
        self.read_after_end |= ended;
        // A revived run goes on: its next end is read, and reported, like the first one.
        if !ended {
            (self.read_after_end, self.reported) = (false, false);
        }
        let mut events = Vec::new();
        let rewound = self.tail.read(&mut events);
        if rewound {
            self.transcript = self.transcript.fresh_like();
            self.questions.clear();
            self.reported = false;
            self.cost = 0.0;
            self.context = None;
        }
        for event in &events {
            self.push(event, now);
        }
        let mut changed = rewound || !events.is_empty();
        if ended && !self.reported {
            self.reported = true;
            let verb = match self.outcome {
                Some(RunStatus::Done) => "done",
                Some(RunStatus::Failed) => "failed",
                _ => "ended",
            };
            if !self.last_reply.is_empty() {
                let line = format!("{} {verb}: {}", self.agent, self.last_reply);
                self.transcript.push_note(&line, Token::Accent, now);
                changed = true;
            }
        }
        changed
    }

    /// Applies one event of the child's session, labelling the parent's messages and the child's questions.
    fn push(&mut self, event: &AgentEvent, now: Instant) {
        match event {
            AgentEvent::MessageEnd { message } => match message.as_ref() {
                Message::User(_) => {
                    self.transcript.push_note("from supervisor", Token::Muted, now);
                    self.transcript.push(event, now);
                }
                Message::Assistant(assistant) => {
                    self.cost += assistant.usage.cost.total;
                    self.context =
                        Some(assistant.usage.input + assistant.usage.cache_read + assistant.usage.cache_write);
                    let reply = blocks_text(&assistant.content);
                    if let Some(line) = reply.lines().map(str::trim).find(|l| !l.is_empty()) {
                        line.clone_into(&mut self.last_reply);
                    }
                    let asks: Vec<&ToolCall> = assistant
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            ContentBlock::ToolCall(call) if call.name == SUPERVISOR_TOOL => Some(call),
                            _ => None,
                        })
                        .collect();
                    self.questions.extend(asks.iter().map(|call| call.id.clone()));
                    let mut shown = assistant.clone();
                    shown
                        .content
                        .retain(|block| !matches!(block, ContentBlock::ToolCall(call) if call.name == SUPERVISOR_TOOL));
                    let shown = AgentEvent::MessageEnd {
                        message: Box::new(Message::Assistant(shown)),
                    };
                    self.transcript.push(&shown, now);
                    for call in asks {
                        let line = format!("{} asks: {}", self.agent, question_line(&call.arguments));
                        self.transcript.push_note(&line, Token::Accent, now);
                    }
                }
                Message::ToolResult(result) if self.questions.contains(&result.tool_call_id) => {}
                _ => self.transcript.push(event, now),
            },
            AgentEvent::ToolExecutionEnd { tool_call_id, .. } if self.questions.contains(tool_call_id) => {}
            _ => self.transcript.push(event, now),
        }
    }
}

/// The first useful line of a question's `message` argument.
fn question_line(arguments: &serde_json::Value) -> String {
    let message = arguments
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    message
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// The line above a run's transcript: its model and thinking level, as the run was started with them.
fn run_header(node: &RunNode) -> String {
    let thinking = node.thinking.map(|level| format!("thinking {}", level.as_str()));
    [node.model.clone(), thinking]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

impl App {
    /// Opens run `id`'s transcript in the main area, as its tab (a run that has a tab already is shown again). Nothing
    /// happens for a run the Agents tab does not list.
    pub(super) fn open_run_view(&mut self, id: String, label: String) {
        let Some(session) = self.run_session(&id) else {
            return;
        };
        let agent = self
            .side
            .view::<AgentsView>()
            .and_then(|agents| agents.runs.node(&id))
            .map(|node| node.agent.clone())
            .unwrap_or_default();
        let (icons, low_motion) = (self.transcript.icon_mode(), self.transcript.low_motion());
        let run = self
            .run_transcripts
            .entry(id.clone())
            .or_insert_with(|| RunTranscript::new(session, agent));
        run.transcript.set_icon_mode(icons);
        run.transcript.set_low_motion(low_motion);
        self.tabs.open_run(id, label);
        let view = self.tabs.current().clone();
        self.show_main(view);
    }

    /// Forgets the transcript of run `id`, whose tab was closed.
    pub(super) fn close_run_view(&mut self, id: &str) {
        self.run_transcripts.remove(id);
    }

    /// The session file of run `id` as the Agents tab lists it.
    fn run_session(&self, id: &str) -> Option<PathBuf> {
        self.side.view::<AgentsView>()?.runs.node(id).map(RunNode::session_file)
    }

    /// Whether run `id` has ended (or is no longer in the Agents tab).
    fn run_ended(&self, id: &str) -> bool {
        self.side
            .view::<AgentsView>()
            .and_then(|agents| agents.runs.node(id))
            .is_none_or(|node| node.status.is_final())
    }

    /// Reads run `id`'s session file into its transcript, at `now`. True when the transcript changed.
    pub(super) fn sync_run(&mut self, id: &str, now: Instant) -> bool {
        let node = self.side.view::<AgentsView>().and_then(|agents| agents.runs.node(id));
        let ended = node.is_none_or(|node| node.status.is_final());
        let (outcome, header) = (node.map(|node| node.status), node.map(run_header).unwrap_or_default());
        let Some(run) = self.run_transcripts.get_mut(id) else {
            return false;
        };
        run.outcome = outcome;
        run.header = header;
        let changed = run.read(now, ended);
        // The toggles of the Agent's transcript apply here too (a rewound transcript starts from them again).
        run.transcript.set_tools_expanded(self.toggles.tools_expanded);
        run.transcript.set_show_thinking(self.toggles.show_thinking);
        changed
    }

    /// The transcript the main area shows: the shown run's, else the Agent's (the file pane's keys act on the Agent's
    /// transcript as they always did).
    pub(super) fn shown_transcript(&self) -> &Transcript {
        match self.tabs.current() {
            Current::Run(id) => self
                .run_transcripts
                .get(id)
                .map_or(&self.transcript, |run| &run.transcript),
            Current::Plan => self
                .plan_view
                .as_ref()
                .map_or(&self.transcript, |plan| &plan.transcript),
            _ => &self.transcript,
        }
    }

    /// Whether the main area shows a transcript: the Agent's, a run's or the plan's, not a file.
    pub(super) fn chat_on_show(&self) -> bool {
        !matches!(self.tabs.current(), Current::File(_))
    }

    /// The transcript the main area shows, mutably (see [`App::shown_transcript`]).
    pub(super) fn shown_transcript_mut(&mut self) -> &mut Transcript {
        let shown = match self.tabs.current() {
            Current::Run(id) => self.run_transcripts.get_mut(id).map(|run| &mut run.transcript),
            Current::Plan => self.plan_view.as_mut().map(|plan| &mut plan.transcript),
            _ => None,
        };
        shown.unwrap_or(&mut self.transcript)
    }

    /// Applies the icon mode to every run's transcript, so a change of glyph set shows in all of them.
    pub(super) fn set_run_icon_mode(&mut self, mode: IconMode) {
        for run in self.run_transcripts.values_mut() {
            run.transcript.set_icon_mode(mode);
        }
    }

    /// Applies the Agent's tool and thinking toggles to every run's transcript, so a toggle shows in all of them.
    pub(super) fn toggle_run_views(&mut self) {
        for run in self.run_transcripts.values_mut() {
            run.transcript.set_tools_expanded(self.toggles.tools_expanded);
            run.transcript.set_show_thinking(self.toggles.show_thinking);
        }
    }

    /// Advances the shown run's transcript to `now`: reads its session file when it is due, then the reveal and the
    /// find. True when it changed. Nothing when the main area shows another view.
    pub(super) fn tick_run_view(&mut self, now: Instant) -> bool {
        let Current::Run(id) = self.tabs.current().clone() else {
            return false;
        };
        let ended = self.run_ended(&id);
        let Some(run) = self.run_transcripts.get(&id) else {
            return false;
        };
        let due = if ended {
            !run.read_after_end
        } else {
            run.read_at.is_none_or(|at| now >= at + POLL)
        };
        let read = due && self.sync_run(&id, now);
        let moved = self
            .run_transcripts
            .get_mut(&id)
            .is_some_and(|run| run.transcript.tick(now));
        read || moved
    }

    /// When the shown run's tab next needs a tick: its next read (every [`POLL`] while the run goes, and once more when
    /// it has ended), or its transcript's own deadline. `None` on other views and once a run's end is read.
    pub(super) fn run_view_deadline(&self, now: Instant) -> Option<Instant> {
        let Current::Run(id) = self.tabs.current() else {
            return None;
        };
        let run = self.run_transcripts.get(id)?;
        let read = if self.run_ended(id) {
            (!run.read_after_end).then_some(now)
        } else {
            Some(run.read_at.map_or(now, |at| at + POLL).max(now))
        };
        [read, run.transcript.next_deadline(now)].into_iter().flatten().min()
    }

    /// Sets the widest diagram each transcript draws as a placeholder (the Agent's, every run's and the plan's) from the
    /// screen width.
    pub(super) fn set_diagram_caps(&mut self, width: u16) {
        let cap = viewer::diagram_cap(width, &self.panel);
        self.transcript.set_diagram_cap(cap);
        for run in self.run_transcripts.values_mut() {
            run.transcript.set_diagram_cap(cap);
        }
        if let Some(plan) = self.plan_view.as_mut() {
            plan.transcript.set_diagram_cap(cap);
        }
    }

    /// The footer the prompt frame shows. While a run's tab is in front it is the run's own: its cost, its context from its
    /// last response, and its model and thinking level when it has a model of its own (else the main session's model, so
    /// the context window is still right and is kept).
    pub(super) fn prompt_footer(&self) -> FooterData {
        let mut data = self.footer.data.clone();
        let Current::Run(id) = self.tabs.current() else {
            return data;
        };
        let (Some(run), Some(node)) = (
            self.run_transcripts.get(id),
            self.side.view::<AgentsView>().and_then(|agents| agents.runs.node(id)),
        ) else {
            return data;
        };
        data.cost = run.cost;
        data.context_used = run.context;
        if let Some(model) = &node.model {
            data.model = Some(model.clone());
            data.thinking_level = node.thinking.map(|level| level.as_str().to_owned());
            // The run's own model's window is not known here: the context percentage stays hidden.
            data.context_window = 0;
        }
        data
    }

    /// Paints run `id`'s tab into `area`: the status row on top, then the run's transcript as the Agent's is painted.
    pub(super) fn paint_run(&mut self, id: &str, area: Rect, buf: &mut Buffer) {
        // A side column that takes the whole body over leaves the main area empty: a head drawn there would be on the
        // column's own header.
        if area.is_empty() {
            return;
        }
        let [head, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        let Some(run) = self.run_transcripts.get_mut(id) else {
            return;
        };
        if let Some(node) = self.side.view::<AgentsView>().and_then(|agents| agents.runs.node(id)) {
            if node.status == RunStatus::Failed {
                run.failure.get_or_insert_with(|| failure_line(&node.output));
            } else {
                run.failure = None;
            }
            let icons = self.side.icon_mode();
            let line = status_line(node, run, wall_ms(), icons, head.width, &self.theme);
            buf.set_line(head.x, head.y, &line, head.width);
        }
        run.transcript.render(body, buf, &self.theme);
    }
}

/// The current time in unix milliseconds (the clock a run's elapsed time is measured against).
fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The status row at the top of a run's tab, `width` columns wide: the state glyph and word, the elapsed time, the
/// model, then the question of a waiting run or the failure line of a failed one.
fn status_line(
    node: &RunNode,
    run: &RunTranscript,
    now_ms: u64,
    icons: IconMode,
    width: u16,
    theme: &Theme,
) -> Line<'static> {
    let failure = run.failure.as_deref();
    let elapsed = node.ended_ms.unwrap_or(now_ms).saturating_sub(node.started_ms);
    let model = if run.header.is_empty() {
        "the parent's model"
    } else {
        &run.header
    };
    let mut text = format!(
        "{} {} · {} · {model}",
        state_glyph(state_kind(node.status), icons),
        status_word(node.status),
        fmt_elapsed(elapsed)
    );
    // What the run costs (output, fresh input, cache writes) and its cache reads, which are cheap and shown apart.
    if node.tokens > 0 {
        let _ = write!(text, " · {} tok", fmt_tokens(node.tokens));
    }
    if node.cache_read > 0 {
        let _ = write!(text, " · {} cache read", fmt_tokens(node.cache_read));
    }
    let tail = match node.status {
        RunStatus::Waiting => node.question.as_deref().map(|question| format!("? {question}")),
        RunStatus::Failed => failure.map(|line| format!("! {line}")),
        _ => None,
    };
    if let Some(tail) = tail {
        text.push_str(" · ");
        text.push_str(&tail);
    }
    let token = match node.status {
        RunStatus::Failed => Token::Error,
        RunStatus::Waiting => Token::Warning,
        _ => Token::Text,
    };
    Line::styled(shorten(&text, usize::from(width)), theme.fg(token))
}

/// The failure line of a failed run: the first non-blank line under its last `## failed` heading in the output file (the
/// runner writes the reason there), or a plain statement when the file has none.
fn failure_line(output: &Path) -> String {
    let text = std::fs::read_to_string(output).unwrap_or_default();
    text.rsplit_once("## failed")
        .and_then(|(_, section)| section.lines().skip(1).find(|line| !line.trim().is_empty()))
        .unwrap_or("no reason was written")
        .trim()
        .to_owned()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs::OpenOptions;
    use std::io::Write as _;
    use std::time::Instant;

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use serde_json::{Value, json};
    use spidair_types::{AgentEvent, Message};

    use spidair_subagents::{RunNode, RunStatus};

    use super::*;
    use crate::app::UiRequest;
    use crate::component::Component;
    use crate::source::replay_messages;
    use crate::theme::{Theme, Token};

    /// A session entry line holding a user message with `text`.
    pub(crate) fn user_line(text: &str) -> String {
        json!({"type": "message", "id": text, "message": {
            "role": "user", "content": [{"type": "text", "text": text}], "timestamp": 1
        }})
        .to_string()
    }

    /// A session entry line holding an assistant text message with `text`, as the provider writes it.
    pub(crate) fn assistant_line(text: &str) -> String {
        json!({"type": "message", "id": text, "message": {
            "role": "assistant",
            "content": [{"type": "text", "text": text}],
            "api": "anthropic-messages",
            "provider": "anthropic",
            "model": "claude-test",
            "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
            "stopReason": "stop",
            "timestamp": 2
        }})
        .to_string()
    }

    /// Writes `lines` (one JSON entry each) as the session file at `path`.
    pub(crate) fn write_session(path: &Path, lines: &[String]) {
        std::fs::write(path, format!("{}\n", lines.join("\n"))).expect("session");
    }

    /// The rows of `buf` as text, trailing blanks trimmed.
    fn rows(buf: &Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    fn draw(transcript: &mut Transcript, area: Rect) -> Buffer {
        let mut buf = Buffer::empty(area);
        transcript.render(area, &mut buf, &Theme::default());
        buf
    }

    /// The session's messages as the history events of a resumed session draw them.
    /// The main transcript of `lines`, replayed. With `supervisor`, each user message gets the `from supervisor` label
    /// a run tab adds before it (the one line a run tab adds to the same messages).
    fn main_transcript(lines: &[String], now: Instant, supervisor: bool) -> Transcript {
        let messages: Vec<Message> = lines
            .iter()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|entry| entry["type"] == "message")
            .map(|entry| serde_json::from_value(entry["message"].clone()).expect("a message"))
            .collect();
        let mut transcript = Transcript::new();
        for event in &replay_messages(messages) {
            if supervisor
                && matches!(event, AgentEvent::MessageEnd { message } if matches!(message.as_ref(), Message::User(_)))
            {
                transcript.push_note("from supervisor", Token::Muted, now);
            }
            transcript.push(event, now);
        }
        transcript
    }

    #[test]
    fn a_run_tab_draws_its_session_exactly_as_the_main_transcript_draws_the_same_messages() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session.jsonl");
        let tool_call = json!({"type": "message", "id": "call", "message": {
            "role": "assistant",
            "content": [
                {"type": "text", "text": "**Bold** plan with `code`."},
                {"type": "toolCall", "id": "t1", "name": "bash", "arguments": {"command": "ls -1"}}
            ],
            "api": "anthropic-messages", "provider": "anthropic", "model": "claude-test",
            "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
            "stopReason": "toolUse", "timestamp": 2
        }})
        .to_string();
        let result = json!({"type": "message", "id": "result", "message": {
            "role": "toolResult", "toolCallId": "t1", "toolName": "bash",
            "content": [{"type": "text", "text": "Cargo.toml\nsrc"}], "isError": false, "timestamp": 3
        }})
        .to_string();
        let model =
            json!({"type": "model_change", "id": "m", "provider": "anthropic", "modelId": "claude-test"}).to_string();
        let lines = vec![
            model,
            user_line("map the panel crate"),
            tool_call,
            result,
            assistant_line("Three modules, see above."),
        ];
        write_session(&path, &lines);

        let now = Instant::now();
        let mut run = RunTranscript::new(path, "worker".into());
        assert!(run.read(now, false), "the session has messages");
        let area = Rect::new(0, 0, 60, 14);
        let from_run = draw(&mut run.transcript, area);
        let mut main = main_transcript(&lines, now, true);
        let from_main = draw(&mut main, area);
        assert_eq!(from_run, from_main, "the same screen, cell for cell");
        let text = rows(&from_run).join("\n");
        assert!(text.contains("map the panel crate"), "{text}");
        assert!(text.contains("Three modules"), "{text}");
    }

    #[test]
    fn the_run_tab_follows_the_session_as_the_child_appends_and_waits_for_a_whole_line() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session.jsonl");
        write_session(&path, &[user_line("first question")]);
        let now = Instant::now();
        let mut run = RunTranscript::new(path.clone(), "worker".into());
        assert!(run.read(now, false));
        assert!(!run.read(now, false), "nothing new: nothing changes");

        // The child writes its answer: the line is complete, so it shows on the next read.
        let mut file = OpenOptions::new().append(true).open(&path).expect("open");
        writeln!(file, "{}", assistant_line("first answer")).expect("append");
        drop(file);
        assert!(run.read(now, false));
        assert!(
            rows(&draw(&mut run.transcript, Rect::new(0, 0, 60, 10)))
                .join("\n")
                .contains("first answer")
        );

        // A line still being written has no newline yet: it waits.
        let line = assistant_line("second answer");
        let (head, tail) = line.split_at(line.len() / 2);
        let mut file = OpenOptions::new().append(true).open(&path).expect("open");
        write!(file, "{head}").expect("append");
        drop(file);
        assert!(!run.read(now, false), "a partial line is not read yet");
        let mut file = OpenOptions::new().append(true).open(&path).expect("open");
        writeln!(file, "{tail}").expect("append");
        drop(file);
        assert!(run.read(now, false));
        let text = rows(&draw(&mut run.transcript, Rect::new(0, 0, 60, 14))).join("\n");
        assert!(text.contains("second answer"), "{text}");
    }

    #[test]
    fn a_session_that_was_replaced_by_a_shorter_one_starts_the_view_over() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session.jsonl");
        write_session(&path, &[user_line("a long first session with plenty of text in it")]);
        let now = Instant::now();
        let mut run = RunTranscript::new(path.clone(), "worker".into());
        run.read(now, false);
        write_session(&path, &[user_line("new")]);
        assert!(run.read(now, false), "shorter than what was read: the view starts over");
        let text = rows(&draw(&mut run.transcript, Rect::new(0, 0, 60, 8))).join("\n");
        assert!(text.contains("new") && !text.contains("long first"), "{text}");
    }

    /// A run listed in the Agents tab, with its child's session file in `run_dir`.
    fn listed(run_dir: &Path, status: RunStatus) -> RunNode {
        RunNode {
            pid: None,
            id: "run-a".into(),
            parent: None,
            agent: "design".into(),
            model: None,
            thinking: None,
            task: "map the panel crate".into(),
            status,
            depth: 0,
            cwd: PathBuf::from("/w"),
            worktree: None,
            output: run_dir.join("output.md"),
            started_ms: 1_000,
            ended_ms: status.is_final().then_some(2_000),
            turns: 1,
            tool_calls: 0,
            tokens: 0,
            cache_read: 0,
            cost_usd: 0.0,
            subtree_tokens: 0,
            subtree_cost_usd: 0.0,
            allocation: None,
            activity: String::new(),
            question: None,
            children: Vec::new(),
        }
    }

    /// The main area's text as drawn on a 100x20 screen.
    fn screen(app: &mut App) -> String {
        let mut term = Terminal::new(TestBackend::new(100, 20)).expect("terminal");
        term.draw(|frame| app.draw(frame)).expect("draw");
        let buf = term.backend().buffer();
        (0..20)
            .map(|y| (0..100).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_shown_run_tab_shows_what_the_child_appends_and_stops_reading_once_the_run_has_ended() {
        let dir = tempfile::tempdir().expect("tempdir");
        let run_dir = dir.path().join("run-a");
        std::fs::create_dir_all(&run_dir).expect("run dir");
        let session = run_dir.join("session.jsonl");
        write_session(&session, &[user_line("map the panel crate")]);

        let now = Instant::now();
        let mut app = App::new(Theme::default());
        app.handle_ui(UiRequest::SetRuns(vec![listed(&run_dir, RunStatus::Running)]), now);
        app.open_run_view("run-a".into(), "map the panel crate".into());
        let shown = screen(&mut app);
        assert!(shown.contains("map the panel crate"), "{shown}");

        // The child answers while the run goes on: the next read is due a poll later and shows it.
        let mut file = OpenOptions::new().append(true).open(&session).expect("open");
        writeln!(file, "{}", assistant_line("The panel has three modules.")).expect("append");
        drop(file);
        let later = Instant::now() + POLL + Duration::from_millis(1);
        app.tick(later);
        let shown = screen(&mut app);
        assert!(shown.contains("The panel has three modules."), "{shown}");
        assert!(app.run_view_deadline(later).is_some(), "a running run is polled");

        // The run ends with one more message: the read after the end takes it, and the tab stops polling.
        let mut file = OpenOptions::new().append(true).open(&session).expect("open");
        writeln!(file, "{}", assistant_line("Done: the summary.")).expect("append");
        drop(file);
        app.handle_ui(UiRequest::SetRuns(vec![listed(&run_dir, RunStatus::Done)]), later);
        app.tick(later + POLL + Duration::from_millis(1));
        let shown = screen(&mut app);
        assert!(shown.contains("Done: the summary."), "the last message is in: {shown}");
        assert!(
            app.run_view_deadline(later).is_none(),
            "an ended run is not polled any more"
        );

        // The run is revived: it is polled again, and its next end is read and said like the first.
        app.handle_ui(UiRequest::SetRuns(vec![listed(&run_dir, RunStatus::Running)]), later);
        app.tick(later + POLL * 3);
        assert!(app.run_view_deadline(later).is_some(), "polled again");
        let mut file = OpenOptions::new().append(true).open(&session).expect("open");
        writeln!(file, "{}", assistant_line("Revived and finished.")).expect("append");
        drop(file);
        app.handle_ui(UiRequest::SetRuns(vec![listed(&run_dir, RunStatus::Done)]), later);
        app.tick(later + POLL * 5);
        let shown = screen(&mut app);
        assert!(shown.contains("done: Revived and finished."), "{shown}");
    }

    /// A run's tab scrolls on its own: the frame's hint, its click and End are the run's while its tab is in front.
    #[test]
    fn the_way_back_to_the_end_is_the_one_of_the_transcript_in_front() {
        let dir = tempfile::tempdir().expect("tempdir");
        let run_dir = dir.path().join("run-a");
        std::fs::create_dir_all(&run_dir).expect("run dir");
        let lines: Vec<String> = (0..60)
            .map(|i| assistant_line(&format!("step {i} of the run")))
            .collect();
        write_session(&run_dir.join("session.jsonl"), &lines);

        let now = Instant::now();
        let mut app = App::new(Theme::default());
        app.handle_ui(UiRequest::SetRuns(vec![listed(&run_dir, RunStatus::Running)]), now);
        app.open_run_view("run-a".into(), "map the panel crate".into());
        let hint = "scrolled up";
        assert!(!screen(&mut app).contains(hint));
        let key = |app: &mut App, code| app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), now);
        key(&mut app, KeyCode::PageUp);
        assert!(app.transcript.is_at_bottom(), "the Agent's transcript did not scroll");
        let shown = screen(&mut app);
        assert!(shown.contains(hint) && !shown.contains("step 59"), "{shown}");
        key(&mut app, KeyCode::End);
        let shown = screen(&mut app);
        assert!(!shown.contains(hint) && shown.contains("step 59"), "{shown}");

        key(&mut app, KeyCode::PageUp);
        let shown = screen(&mut app);
        let (row, text) = shown
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains(hint))
            .expect("the hint");
        let column = text.split(hint).next().expect("what is before it").chars().count();
        let press = crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: u16::try_from(column).expect("a column"),
            row: u16::try_from(row).expect("a row"),
            modifiers: KeyModifiers::NONE,
        };
        app.handle_terminal(Event::Mouse(press), now);
        assert!(screen(&mut app).contains("step 59"));
    }

    #[test]
    fn a_waiting_run_tab_names_its_state_model_and_question_on_its_status_row() {
        let dir = tempfile::tempdir().expect("tempdir");
        let run_dir = dir.path().join("run-a");
        std::fs::create_dir_all(&run_dir).expect("run dir");
        write_session(&run_dir.join("session.jsonl"), &[user_line("map the panel crate")]);
        let mut node = listed(&run_dir, RunStatus::Waiting);
        node.model = Some("anthropic/x".into());
        node.question = Some("which crate?".into());

        let mut app = App::new(Theme::default());
        app.handle_ui(UiRequest::SetRuns(vec![node]), Instant::now());
        app.open_run_view("run-a".into(), "map the panel crate".into());
        let shown = screen(&mut app);
        assert!(
            shown
                .lines()
                .any(|row| row.contains("? waiting") && row.contains("anthropic/x") && row.contains("? which crate?")),
            "{shown}"
        );
        assert!(
            shown.contains("map the panel crate"),
            "the transcript is still drawn: {shown}"
        );
    }

    #[test]
    fn the_status_row_shows_the_cost_tokens_and_the_cache_reads_apart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let run_dir = dir.path().join("run-a");
        std::fs::create_dir_all(&run_dir).expect("run dir");
        write_session(&run_dir.join("session.jsonl"), &[user_line("map the panel crate")]);
        let mut node = listed(&run_dir, RunStatus::Running);
        node.tokens = 12_300;
        node.cache_read = 3_100_000;

        let mut app = App::new(Theme::default());
        app.handle_ui(UiRequest::SetRuns(vec![node]), Instant::now());
        app.open_run_view("run-a".into(), "map the panel crate".into());
        let shown = screen(&mut app);
        assert!(
            shown
                .lines()
                .any(|row| row.contains("12.3k tok") && row.contains("3.1M cache")),
            "{shown}"
        );
    }

    #[test]
    fn a_run_tab_in_front_puts_the_runs_own_model_cost_and_context_in_the_prompt_frame() {
        let dir = tempfile::tempdir().expect("tempdir");
        let run_dir = dir.path().join("run-a");
        std::fs::create_dir_all(&run_dir).expect("run dir");
        let reply = json!({"type": "message", "id": "r", "message": {
            "role": "assistant", "content": [{"type": "text", "text": "done"}],
            "api": "anthropic-messages", "provider": "anthropic", "model": "x",
            "usage": {"input": 1200, "output": 30, "cacheRead": 500, "cacheWrite": 0, "totalTokens": 1730,
                "cost": {"input": 0.2, "output": 0.05, "cacheRead": 0, "cacheWrite": 0, "total": 0.25}},
            "stopReason": "stop", "timestamp": 2
        }})
        .to_string();
        write_session(
            &run_dir.join("session.jsonl"),
            &[user_line("map the panel crate"), reply],
        );
        let mut node = listed(&run_dir, RunStatus::Running);
        node.model = Some("opencode/deepseek-v4".into());
        node.thinking = Some(spidair_types::ThinkingLevel::High);

        let mut app = App::new(Theme::default());
        app.handle_ui(UiRequest::SetRuns(vec![node]), Instant::now());
        app.open_run_view("run-a".into(), "map the panel crate".into());
        app.sync_run("run-a", Instant::now());
        let footer = app.prompt_footer();
        assert_eq!(footer.model.as_deref(), Some("opencode/deepseek-v4"), "the run's model");
        assert_eq!(
            footer.thinking_level.as_deref(),
            Some("high"),
            "the run's thinking level"
        );
        assert!((footer.cost - 0.25).abs() < 1e-9, "the run's cost: {}", footer.cost);
        assert_eq!(
            footer.context_used,
            Some(1700),
            "the run's context: input and cache tokens of its last response"
        );
        assert_eq!(
            footer.context_window, 0,
            "the run's own model's window is not known: no percentage"
        );
        app.show_main(Current::Agent);
        assert_eq!(
            app.prompt_footer().model,
            app.footer.data.model,
            "the Agent's tab shows the main session"
        );
    }

    #[test]
    fn a_prompt_typed_in_a_run_tab_is_not_sent_and_its_text_stays_in_the_editor() {
        let dir = tempfile::tempdir().expect("tempdir");
        let run_dir = dir.path().join("run-a");
        std::fs::create_dir_all(&run_dir).expect("run dir");
        write_session(&run_dir.join("session.jsonl"), &[user_line("map the panel crate")]);
        let mut app = App::new(Theme::default());
        app.handle_ui(
            UiRequest::SetRuns(vec![listed(&run_dir, RunStatus::Running)]),
            Instant::now(),
        );
        app.open_run_view("run-a".into(), "map the panel crate".into());
        let now = Instant::now();
        for c in "hello".chars() {
            app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)), now);
        }
        let command = app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(command, None, "a run's tab sends nothing");
        assert_eq!(app.editor.text(), "hello", "the text stays for the Agent's tab");
        assert!(screen(&mut app).contains("read-only"), "a notice says so");
    }

    #[test]
    fn a_failed_run_tab_shows_its_failure_line_on_its_status_row() {
        let dir = tempfile::tempdir().expect("tempdir");
        let run_dir = dir.path().join("run-a");
        std::fs::create_dir_all(&run_dir).expect("run dir");
        write_session(&run_dir.join("session.jsonl"), &[user_line("map the panel crate")]);
        // The runner's report of the end: a `## failed` section whose first line is the reason.
        std::fs::write(
            run_dir.join("output.md"),
            "## failed 2026-12-05T00:00:00Z\n\nchild events ended\n\n",
        )
        .expect("output");

        let mut app = App::new(Theme::default());
        app.handle_ui(
            UiRequest::SetRuns(vec![listed(&run_dir, RunStatus::Failed)]),
            Instant::now(),
        );
        app.open_run_view("run-a".into(), "map the panel crate".into());
        let shown = screen(&mut app);
        assert!(
            shown
                .lines()
                .any(|row| row.contains("failed") && row.contains("! child events ended")),
            "{shown}"
        );
    }

    #[test]
    fn a_missing_session_file_is_an_empty_transcript_not_an_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut run = RunTranscript::new(dir.path().join("not-yet.jsonl"), "worker".into());
        assert!(!run.read(Instant::now(), false));
        assert!(run.transcript.is_empty());
    }

    /// A run's session as the supervisor exchange reads: what the parent sent is labelled `from supervisor` (the task
    /// and each steer or reply), each question the child asked is `<agent> asks:` in place of its tool call, and the
    /// report of a run that has ended is `<agent> done:`. All of it in the order the session has it.
    #[test]
    fn the_run_tab_labels_the_supervisor_exchange_in_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session.jsonl");
        let asking = json!({"type": "message", "id": "ask", "message": {
            "role": "assistant",
            "content": [
                {"type": "text", "text": "I need a decision."},
                {"type": "toolCall", "id": "call-1", "name": "contact_supervisor",
                 "arguments": {"reason": "need_decision", "message": "Which branch should I use?\nmain or release"}}
            ],
            "api": "anthropic-messages", "provider": "anthropic", "model": "claude-test",
            "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
            "stopReason": "toolUse", "timestamp": 2
        }})
        .to_string();
        let result = json!({"type": "message", "id": "res", "message": {
            "role": "toolResult", "toolCallId": "call-1", "toolName": "contact_supervisor",
            "content": [{"type": "text", "text": "Sent to your supervisor."}], "isError": false, "timestamp": 3
        }})
        .to_string();
        write_session(
            &path,
            &[
                user_line("fix the parser"),
                asking,
                result,
                user_line("use the release branch"),
                assistant_line("parser fixed"),
            ],
        );
        let now = Instant::now();
        let mut run = RunTranscript::new(path, "worker".into());
        run.outcome = Some(RunStatus::Done);
        assert!(run.read(now, true));
        let area = Rect::new(0, 0, 80, 30);
        let text = rows(&draw(&mut run.transcript, area)).join("\n");
        // Each line is found after the one before it: the order of the exchange is what is checked.
        let mut from = 0;
        for line in [
            "from supervisor",
            "fix the parser",
            "I need a decision.",
            "worker asks: Which branch should I use?",
            "from supervisor",
            "use the release branch",
            "parser fixed",
            "worker done: parser fixed",
        ] {
            let found = crate::text::slice_or_empty(&text, from..)
                .find(line)
                .unwrap_or_else(|| panic!("{line} is not shown after {from}:\n{text}"));
            from += found + line.len();
        }
        assert!(
            !text.contains("contact_supervisor"),
            "a question is not a tool block:\n{text}"
        );
        assert!(
            !text.contains("Sent to your supervisor"),
            "the question's result is left out:\n{text}"
        );
    }

    /// The line above the run's transcript names the model and the thinking level the run was started with.
    #[test]
    fn the_run_header_names_the_model_and_the_thinking_level() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut run = listed(dir.path(), RunStatus::Running);
        assert_eq!(run_header(&run), "");
        run.model = Some("anthropic/claude-sonnet-4-5".into());
        run.thinking = Some(spidair_types::ThinkingLevel::High);
        assert_eq!(run_header(&run), "anthropic/claude-sonnet-4-5 · thinking high");
    }
}
