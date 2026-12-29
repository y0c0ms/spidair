//! Tool call blocks in the work view (Node's view-mode, see `view.rs`): bash and write are boxes with the call header in
//! the top border and the output in the box; other tools are a header line with their result under it. A call is one
//! line, its output is bounded, and the arguments show in full only when expanded (ctrl+o).

mod diff;
mod diff_view;

use std::time::{Duration, Instant};

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;
use spidair_types::{ContentBlock, ToolOutput};

use super::ask;
use super::block::{Ctx, content_text};
use super::card::{CARD_MIN_WIDTH, card, inner_width, line_width};
use super::ending;
use super::line_text;
use super::subagent::{SubagentInfo, exchange_lines, subagent_call_rows, subagent_info};
use super::view::{
    CallState, HeaderInfo, Live, Outcome, PULSE_MS, RESULT_INDENT, ResultInput, Row, Seg, card_running_label, glyph,
    header_row, live_tail_rows, own_rows, quiet_row, result_rows, running_row, running_text, seg, text_rows,
};
use crate::markdown::pad;
use crate::prompt_frame::icons::IconMode;
use crate::text;
use crate::theme::{Theme, Token};

/// Tools drawn as a box (Node's `CARD_TOOLS`): their output is the point.
const CARD_TOOLS: [&str; 2] = ["bash", "write"];
/// A running call shows its quiet hint after this long without output (piped output comes at the end).
const QUIET_AFTER_MS: u64 = 1500;
/// Subagent tasks shown collapsed; the rest are one line.
const TASKS_COLLAPSED: usize = 3;
const EXPAND_HINT: &str = "ctrl+o to expand";
/// The row of a check that ended green because its output went through a pipe.
const HIDDEN_FAILURE: &str = "! failed: green is only the pipe's exit code";

/// Whether `output` is the receipt of a call that went to the background (it names its job).
fn is_receipt(output: &ToolOutput) -> bool {
    output.details.as_ref().is_some_and(|d| d.get("jobId").is_some())
}

/// A tool call (or a background job result, or a `!command`) and what it produced so far.
pub(super) struct Tool {
    pub(super) name: String,
    pub(super) args: Value,
    /// Header text instead of the one derived from name and arguments.
    pub(super) title: Option<String>,
    /// Partial output while running, the result when done.
    pub(super) output: Option<ToolOutput>,
    pub(super) done: bool,
    /// When the call started running.
    pub(super) started: Option<Instant>,
    /// How long the call ran, once done.
    pub(super) duration: Option<Duration>,
    /// The call's result was a job's receipt: its work goes on in the background. Kept here because a job's updates
    /// (a subagent's run tree) replace the receipt.
    in_job: bool,
    /// The user ran the command themselves (`!command`): no call of the agent.
    pub(super) user: Option<UserShell>,
}

/// A command the user ran themselves.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct UserShell {
    /// The model is not told of it (`!!command`).
    pub(super) hidden: bool,
    /// The user stopped it.
    pub(super) stopped: bool,
    /// What is said under its output once it has ended (see `shell_notes`).
    pub(super) notes: Vec<(String, Token)>,
}

impl UserShell {
    /// What was typed in front of the command.
    fn marks(&self) -> &'static str {
        if self.hidden { "!!" } else { "!" }
    }

    /// The bottom border of the card: while it runs its time and the key that stops it, then who else reads the output.
    fn label(&self, live: Option<Live>) -> Row {
        let text = match live {
            Some(live) => match running_text(live) {
                Some(running) => format!("{running} · esc stops it"),
                None => "esc stops it".to_owned(),
            },
            None if self.hidden => "not sent to the model".to_owned(),
            None => "the model reads this too".to_owned(),
        };
        vec![seg(text, Token::Dim)]
    }

    /// What it printed, so far or in all, and how it ended.
    fn body(&self, output: &str, ctx: &Ctx<'_>) -> Vec<Row> {
        let mut rows = own_rows(output, ctx.tools_expanded, ctx.cap, EXPAND_HINT);
        let notes = self.notes.iter();
        rows.extend(notes.map(|(note, tone)| vec![seg(format!("{RESULT_INDENT}{note}"), *tone)]));
        rows
    }

    /// The header of a bash card, with what the user typed in place of the tool's name: the glyph, then the marks in
    /// place of ` bash` and the `  $ ` prompt, then the highlighted command.
    fn header(&self, mut header: Row) -> Row {
        if let [_, name, prompt, ..] = header.as_mut_slice() {
            *name = seg(format!(" {}", self.marks()), Token::BashMode).bold();
            *prompt = seg(" ", Token::BashMode);
        } else {
            debug_assert!(false, "a bash header has a glyph, a name and a prompt: {header:?}");
        }
        header
    }
}

impl Tool {
    pub(super) fn new(name: &str, args: Value) -> Self {
        Self {
            name: name.to_owned(),
            args,
            title: None,
            output: None,
            done: false,
            started: None,
            duration: None,
            in_job: false,
            user: None,
        }
    }

    /// A finished call with `output`.
    pub(super) fn finished(name: &str, args: Value, output: ToolOutput) -> Self {
        Self {
            output: Some(output),
            done: true,
            ..Self::new(name, args)
        }
    }

    /// The call started running at `now` (the first start counts).
    pub(super) fn start(&mut self, now: Instant) {
        self.started.get_or_insert(now);
    }

    /// True while the call runs and has started (its spinner and time move on).
    pub(super) fn is_running(&self) -> bool {
        !self.done && self.started.is_some()
    }

    /// Sets the result unless one is already there. `duration_ms` is the tool's own time when it reports one.
    pub(super) fn complete(&mut self, output: ToolOutput, now: Instant, duration_ms: Option<u64>) {
        if !self.done {
            self.duration = duration_ms
                .map(Duration::from_millis)
                .or_else(|| self.started.map(|s| now.saturating_duration_since(s)));
            self.in_job = is_receipt(&output);
            self.output = Some(output);
            self.done = true;
        }
    }

    /// The call's text for the find bar: its header as the row draws it, its title when it has one, then the whole
    /// output, collapsed or not.
    pub(super) fn search_text(&self, out: &mut String, icons: IconMode) {
        for seg in self.header(None, HeaderInfo::default(), icons) {
            out.push_str(&seg.text);
        }
        if let Some(title) = &self.title {
            out.push(' ');
            out.push_str(title);
        }
        out.push('\n');
        out.push_str(&self.text());
    }

    /// The call's header row (see [`header_row`]).
    fn header(&self, live: Option<Live>, info: HeaderInfo, icons: IconMode) -> Row {
        let header = header_row(&self.name, &self.args, self.state(), false, live, info, icons);
        match &self.user {
            Some(user) => user.header(header),
            None => header,
        }
    }

    /// The call's output so far, as text (images as labels).
    fn text(&self) -> String {
        self.output
            .as_ref()
            .map(|o| content_text(&o.content))
            .unwrap_or_default()
    }

    fn is_error(&self) -> bool {
        self.done && self.output.as_ref().is_some_and(|o| o.is_error)
    }

    fn state(&self) -> CallState {
        if !self.done {
            CallState::Running
        } else if self.is_error() {
            CallState::Error
        } else {
            CallState::Ok
        }
    }

    /// The diff an edit reports in its details, when the call did not fail.
    fn diff(&self) -> Option<&str> {
        let out = self.output.as_ref()?;
        if out.is_error {
            return None;
        }
        out.details.as_ref()?.get("diff")?.as_str()
    }

    pub(super) fn layout(&self, ctx: &Ctx<'_>) -> Vec<Line<'static>> {
        if self.name == spidair_ask::TOOL_NAME {
            return self.ask_layout(ctx);
        }
        let theme = ctx.theme;
        let icons = ctx.thinking_style.icons;
        let width = usize::from(ctx.width);
        let state = self.state();
        let text = self.text();
        let outcome = if self.user.as_ref().is_some_and(|user| user.stopped) {
            Some(Outcome::Interrupted)
        } else if self.done && !(self.user.is_some() && self.is_error()) {
            ending::outcome(&self.name, &self.args, self.is_error(), &text)
        } else {
            None
        };
        let elapsed = self.started.map(|s| millis(ctx.now.saturating_duration_since(s)));
        let live = elapsed.filter(|_| !self.done).map(|e| Live {
            frame: e / PULSE_MS,
            elapsed_ms: e,
            stop_armed: ctx.stop_armed,
        });
        let duration_ms = self.duration.filter(|_| self.done).map(millis);
        let info = HeaderInfo {
            outcome,
            duration_ms,
            diff_stat: self.diff().map(diff_stat),
        };
        if self.name == "subagent" {
            let rows = self.subagent_rows(state, ctx, &text, icons);
            return plain_lines(&rows, theme, width, ctx.tools_expanded);
        }
        let mut head = vec![match &self.title {
            Some(t) => vec![
                glyph(state, &self.name, false, live, outcome, icons),
                seg(format!(" {t}"), Token::ToolTitle).bold(),
            ],
            None => self.header(live, info, icons),
        }];
        // A card carries the live state on its bottom border instead of a row under the header.
        let card = CARD_TOOLS.contains(&self.name.as_str());
        let card_live = live.filter(|_| card);
        if let Some(running) = live.filter(|_| !card).and_then(|l| running_row(&self.args, l, icons)) {
            head.push(running);
        }
        if let Some(diff) = self.diff().filter(|_| self.done && self.name == "edit") {
            // An edit's diff is drawn by `diff_view`: side by side when wide, unified below.
            let inner = usize::from(ctx.width.saturating_sub(2).max(1));
            let mut lines = plain_lines(&head, theme, width, ctx.tools_expanded);
            lines.extend(pad(
                diff_view::lines(diff, inner, ctx.tools_expanded, icons, theme),
                Style::new(),
            ));
            return lines;
        }
        let mut body = if let Some(user) = &self.user {
            user.body(&text, ctx)
        } else if self.done {
            let refused = outcome == Some(Outcome::NotRun);
            self.result_body(&text, ctx, refused, icons)
        } else {
            let tail = live_tail_rows(&text);
            if tail.is_empty() && elapsed.is_some_and(|e| e > QUIET_AFTER_MS) {
                vec![quiet_row()]
            } else {
                tail
            }
        };
        if ctx.tools_expanded {
            body.splice(0..0, self.expanded_command_rows());
        }
        // In sight whatever is folded below it.
        if outcome == Some(Outcome::HiddenFailure) {
            body.insert(0, vec![seg(format!("{RESULT_INDENT}{HIDDEN_FAILURE}"), Token::Warning)]);
        }
        if card {
            return self.card_lines(head, &body, outcome, card_live, ctx);
        }
        head.extend(body);
        plain_lines(&head, theme, width, ctx.tools_expanded)
    }

    /// A box for bash and write: the header in its top border, the rows inside, and the bottom border, which carries
    /// the running call's live state (`label`) while it runs.
    fn card_lines(
        &self,
        mut head: Vec<Row>,
        body: &[Row],
        outcome: Option<Outcome>,
        live: Option<Live>,
        ctx: &Ctx<'_>,
    ) -> Vec<Line<'static>> {
        let theme = ctx.theme;
        let icons = ctx.thinking_style.icons;
        // The live state sits on the bottom border, fitted to the box's inner width (the label is cut to it).
        let pad = usize::from(usize::from(ctx.width) > CARD_MIN_WIDTH);
        let avail = usize::from(ctx.width).saturating_sub(pad).saturating_sub(6);
        let label = match &self.user {
            Some(user) => Some(user.label(live)),
            None => {
                live.and_then(|l| card_running_label(&self.args, l, self.name == "bash", EXPAND_HINT, avail, icons))
            }
        }
        .map(|row| row_line(&row, theme));
        let rest: Vec<Row> = head.split_off(1);
        let header = row_line(&head[0], theme);
        // The border takes the state: warning when interrupted, accent while running, red on failure, else green.
        let token = if outcome.is_some_and(Outcome::warns) {
            Token::Warning
        } else if self.user.is_some() && !self.is_error() {
            Token::BashMode
        } else if !self.done {
            Token::Accent
        } else if self.is_error() || outcome == Some(Outcome::Timeout) {
            Token::Error
        } else {
            Token::Success
        };
        // Expanded, nothing is cut: a command the border cannot hold comes first inside the box, and long rows wrap.
        let inner = inner_width(usize::from(ctx.width));
        let command = self.args.get("command").and_then(Value::as_str).unwrap_or_default();
        let first = command.split('\n').next().unwrap_or_default();
        let cut = line_width(&header) > inner.saturating_sub(2) || !line_text(&header).contains(first);
        let first: Vec<Row> = if ctx.tools_expanded && self.name == "bash" && cut {
            text_rows(&[first.to_owned()], Token::ToolOutput)
        } else {
            Vec::new()
        };
        let rows = rest
            .iter()
            .chain(first.iter())
            .chain(body.iter())
            .map(|row| row_line(&unindent(row), theme))
            .flat_map(|line| {
                if ctx.tools_expanded {
                    text::wrap(&line, inner)
                } else {
                    vec![line]
                }
            });
        card(
            Some(header),
            rows.collect(),
            label,
            theme.fg(token),
            usize::from(ctx.width),
        )
    }

    /// The header and the state of a subagent call, and its result rows once done. Collapsed, the header is one line
    /// and only the first few tasks show.
    fn subagent_rows(&self, state: CallState, ctx: &Ctx<'_>, text: &str, icons: IconMode) -> Vec<Row> {
        let expanded = ctx.tools_expanded;
        let info: Option<SubagentInfo> = self.done.then(|| {
            let details = self.output.as_ref().and_then(|o| o.details.as_ref());
            let mut info = subagent_info(details, &self.args);
            info.job = self.in_job;
            if self.in_job {
                info.run_id = started_ids(text).or(info.run_id);
            }
            info
        });
        let mut rows = subagent_call_rows(&self.args, state, info.as_ref(), false, expanded, icons);
        if !expanded {
            let tasks = rows.len().saturating_sub(2);
            if tasks > TASKS_COLLAPSED {
                let hidden = tasks - TASKS_COLLAPSED;
                let state_row = rows.pop().unwrap_or_default();
                rows.truncate(1 + TASKS_COLLAPSED);
                rows.push(vec![seg(
                    format!("{RESULT_INDENT}┄ {hidden} more tasks · ctrl+o ┄"),
                    Token::Muted,
                )]);
                rows.push(state_row);
            }
        }
        let details = self.output.as_ref().and_then(|o| o.details.as_ref());
        // The task rows above already say what was asked (agent and task), so the `asked <agent>:` exchange is not repeated
        // here: only what the rows do not show — steer and reply, the run's questions, its report or failure.
        let exchanges = exchange_lines(&self.args, self.done.then_some(details).flatten());
        rows.extend(
            exchanges
                .into_iter()
                .filter(|(line, _)| !line.starts_with("asked "))
                .map(|(line, tone)| vec![seg(format!("{RESULT_INDENT}{line}"), tone)]),
        );
        if self.done {
            rows.extend(self.result_body(text, ctx, false, icons));
        }
        rows
    }

    /// The body of a finished call: an edit's diff, else the result as the work view shows it.
    fn result_body(&self, text: &str, ctx: &Ctx<'_>, refused: bool, icons: IconMode) -> Vec<Row> {
        let image = self
            .output
            .as_ref()
            .is_some_and(|o| o.content.iter().any(|c| matches!(c, ContentBlock::Image(_))));
        let input = ResultInput {
            text,
            is_error: self.is_error(),
            refused,
            image,
            cap: ctx.cap,
        };
        result_rows(&self.name, &input, ctx.tools_expanded, EXPAND_HINT, icons)
    }

    /// Expanded, a multi-line command shows its lines after the first (the header has the first).
    fn expanded_command_rows(&self) -> Vec<Row> {
        if self.name != "bash" {
            return Vec::new();
        }
        let command = self.args.get("command").and_then(Value::as_str).unwrap_or_default();
        let lines: Vec<String> = command.split('\n').skip(1).map(str::to_owned).collect();
        text_rows(&lines, Token::ToolOutput)
    }

    /// The ask questionnaire has its own card; its receipt waits for the result, as in Node.
    fn ask_layout(&self, ctx: &Ctx<'_>) -> Vec<Line<'static>> {
        let theme = ctx.theme;
        let icons = ctx.thinking_style.icons;
        let bg = match (&self.output, self.done) {
            (Some(out), true) if out.is_error => Token::ToolErrorBg,
            (_, true) => Token::ToolSuccessBg,
            _ => Token::ToolPendingBg,
        };
        let inner = usize::from(ctx.width.saturating_sub(2).max(1));
        let mut lines = vec![Line::default()];
        let result = self.output.as_ref().filter(|_| self.done);
        lines.extend(pad(
            ask::card(&self.args, result, ctx.tools_expanded, theme, inner, icons),
            Style::new(),
        ));
        lines.push(Line::default());
        let bg = theme.bg(bg);
        lines.into_iter().map(|l| l.style(bg)).collect()
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// (added, removed) line counts of a unified diff.
fn diff_stat(diff: &str) -> (usize, usize) {
    let stats = diff::diff_stats(&diff::parse_display_diff(diff));
    (stats.added, stats.removed)
}

/// A body row without its result indent: a box's sides are the indent.
fn unindent(row: &Row) -> Row {
    let mut row = row.clone();
    if let Some(first) = row.first_mut().filter(|f| f.text.starts_with(RESULT_INDENT)) {
        first.text.drain(..RESULT_INDENT.len());
    }
    row
}

/// One row as a styled line. Output text keeps its own colours; other text is cleaned of tabs and control characters.
fn row_line(row: &Row, theme: &Theme) -> Line<'static> {
    Line::from(row.iter().flat_map(|s| seg_spans(s, theme)).collect::<Vec<_>>())
}

fn seg_spans(s: &Seg, theme: &Theme) -> Vec<Span<'static>> {
    let mut base = match (s.hex, s.tone) {
        (Some(color), _) => Style::new().fg(color),
        (None, Some(tone)) => theme.fg(tone),
        (None, None) => Style::new(),
    };
    if s.bold {
        base = base.add_modifier(Modifier::BOLD);
    }
    if s.ansi {
        return text::ansi_line(&s.text)
            .spans
            .into_iter()
            .map(|span| Span::styled(span.content.into_owned(), base.patch(span.style)))
            .collect();
    }
    let clean: String = s
        .text
        .replace('\t', "    ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    vec![Span::styled(clean, base)]
}

/// Rows as plain lines, indented one column. Collapsed, every row is one line cut to the width; expanded, rows wrap.
fn plain_lines(rows: &[Row], theme: &Theme, width: usize, expanded: bool) -> Vec<Line<'static>> {
    let inner = width.saturating_sub(1).max(1);
    let lines = rows
        .iter()
        .flat_map(|row| {
            let line = row_line(row, theme);
            if expanded {
                text::wrap(&line, inner)
            } else {
                vec![text::truncate(&line, inner, "…")]
            }
        })
        .collect();
    pad(lines, Style::new())
}

/// The run ids of a spawn's receipt, `Started r-1, r-2 (…`: the runs the operator can ask about.
fn started_ids(receipt: &str) -> Option<String> {
    let ids = receipt.strip_prefix("Started ")?.split_once(" (")?.0;
    (!ids.is_empty() && !ids.contains('\n')).then(|| ids.to_owned())
}

#[cfg(test)]
mod receipt_tests {
    use super::started_ids;

    #[test]
    fn only_a_receipt_of_runs_gives_ids() {
        assert_eq!(
            started_ids("Started r-1, r-2 (a, b). The result").as_deref(),
            Some("r-1, r-2")
        );
        assert_eq!(started_ids("Started  (nothing)"), None);
        assert_eq!(started_ids("Started the watcher\nfor the folder (as asked)"), None);
    }
}

#[cfg(test)]
mod user_shell_card_tests {
    use super::super::Transcript;
    use super::super::block::Kind;
    use super::super::thinking::ThinkingStyle;
    use super::*;
    use crate::prompt_frame::icons::IconMode;
    use crate::theme::{Theme, Token};
    use spidair_types::{AgentEvent, BashExecutionMessage, Message};

    /// The card of a user's own command: whether its result counts as an error, and the colour of its border.
    fn ended(t: &mut Transcript, msg: &BashExecutionMessage, now: Instant) -> (bool, ratatui::style::Color) {
        t.user_shell_ended(msg, now);
        let key = format!("user-shell-{}", msg.timestamp);
        let &i = t.tools.get(&key).expect("the card's tool");
        let Kind::Tool(tool) = &t.blocks[i].kind else {
            panic!("a tool call")
        };
        let theme = Theme::default();
        let ctx = Ctx {
            theme: &theme,
            width: 80,
            diagram_cap: 0,
            now,
            show_thinking: false,
            thinking_label: None,
            thinking_style: ThinkingStyle {
                icons: IconMode::Unicode,
                low_motion: false,
            },
            tools_expanded: false,
            cap: 20,
            stop_armed: false,
        };
        let lines = tool.layout(&ctx);
        let border = lines[0]
            .spans
            .iter()
            .find_map(|span| span.content.contains('╭').then_some(span.style.fg).flatten())
            .expect("the top border's colour");
        (tool.is_error(), border)
    }

    #[test]
    fn a_user_command_card_takes_its_error_state_and_colour_from_how_it_ended() {
        let theme = Theme::default();
        let now = Instant::now();
        let mut t = Transcript::new();
        let cases = [
            (
                BashExecutionMessage {
                    command: "true".into(),
                    output: "ok".into(),
                    exit_code: Some(0),
                    timestamp: 1,
                    ..BashExecutionMessage::default()
                },
                false,
                Token::BashMode,
                "zero is no error: the user's own colour",
            ),
            (
                BashExecutionMessage {
                    command: "false".into(),
                    output: "bad".into(),
                    exit_code: Some(3),
                    timestamp: 2,
                    ..BashExecutionMessage::default()
                },
                true,
                Token::Error,
                "a non-zero code is an error",
            ),
            (
                BashExecutionMessage {
                    command: "sleep 9".into(),
                    output: String::new(),
                    exit_code: Some(0),
                    cancelled: true,
                    timestamp: 3,
                    ..BashExecutionMessage::default()
                },
                true,
                Token::Warning,
                "stopped: interrupted, in the warning colour",
            ),
        ];
        for (msg, error, token, why) in cases {
            t.user_shell_started(msg.timestamp, &msg.command, false, now);
            let (is_error, border) = ended(&mut t, &msg, now);
            assert_eq!(is_error, error, "{why}");
            assert_eq!(border, theme.color(token), "{why}");
        }
    }

    /// The cards of the user's own commands in the transcript, in order, as their command lines.
    fn shell_cards(t: &Transcript) -> Vec<String> {
        (0..t.blocks.len())
            .filter_map(|i| match &t.blocks[i].kind {
                Kind::Tool(tool) if tool.user.is_some() => Some(
                    tool.args
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                ),
                _ => None,
            })
            .collect()
    }

    /// A resumed session's `bashExecution` message, without a `Started` event, gets a card of its own.
    #[test]
    fn a_resumed_command_without_a_started_event_gets_a_card() {
        let now = Instant::now();
        let mut t = Transcript::new();
        let message = BashExecutionMessage {
            command: "make".into(),
            output: "ok".into(),
            exit_code: Some(0),
            timestamp: 9,
            ..BashExecutionMessage::default()
        };
        t.push(
            &AgentEvent::MessageEnd {
                message: Box::new(Message::BashExecution(message)),
            },
            now,
        );
        assert_eq!(shell_cards(&t), ["make"]);
    }

    /// An update for a card that has ended changes nothing: the result of the command stays as it was.
    #[test]
    fn an_update_to_an_ended_card_is_ignored() {
        let now = Instant::now();
        let mut t = Transcript::new();
        let message = BashExecutionMessage {
            command: "echo hi".into(),
            output: "hi".into(),
            exit_code: Some(0),
            timestamp: 7,
            ..BashExecutionMessage::default()
        };
        t.user_shell_ended(&message, now);
        t.user_shell_output(7, "later", now);
        let &i = t.tools.get("user-shell-7").expect("the card");
        let Kind::Tool(tool) = &t.blocks[i].kind else {
            panic!("a tool card")
        };
        assert_eq!(
            tool.output.as_ref().map(|o| format!("{o:?}")),
            Some(format!("{:?}", ToolOutput::text("hi")))
        );
    }

    /// The header of the user's card shows the marks and the command, not `bash` nor the `$` prompt of a call.
    #[test]
    fn a_user_commands_header_shows_the_marks_and_the_command() {
        let now = Instant::now();
        for (hidden, command, marks) in [(false, "echo hi", "!"), (true, "env", "!!")] {
            let mut t = Transcript::new();
            let message = BashExecutionMessage {
                command: command.into(),
                output: String::new(),
                exit_code: Some(0),
                timestamp: 1,
                exclude_from_context: hidden.then_some(true),
                ..BashExecutionMessage::default()
            };
            t.user_shell_started(1, command, hidden, now);
            t.user_shell_ended(&message, now);
            let &i = t.tools.get("user-shell-1").expect("the card");
            let Kind::Tool(tool) = &t.blocks[i].kind else {
                panic!("a tool card")
            };
            let theme = Theme::default();
            let ctx = Ctx {
                theme: &theme,
                width: 80,
                diagram_cap: 0,
                now,
                show_thinking: false,
                thinking_label: None,
                thinking_style: ThinkingStyle {
                    icons: IconMode::Unicode,
                    low_motion: false,
                },
                tools_expanded: false,
                cap: 20,
                stop_armed: false,
            };
            let lines = tool.layout(&ctx);
            let head: String = lines[0].spans.iter().map(|span| span.content.as_ref()).collect();
            assert!(head.contains(marks) && head.contains(command), "{head}");
            assert!(!head.contains("bash") && !head.contains('$'), "{head}");
        }
    }
}
