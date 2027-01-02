//! The approval question of a tool call that needs the user's leave (approval modes ask, cached, write): the tool, what
//! the call does (the command, or the diff of an edit or write, see `spidair_approve`'s detail) and the choices. Keys:
//! `y` allow once, `a` allow for this session (only where the question offers it: modes cached and write), `n` deny;
//! arrows or Tab move, Enter picks, Esc denies. A question that is refused without an answer says how long it still waits.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use spidair_approve::AskRequest;
use spidair_approve::voice::{HeardAs, VoicePhase, VoiceStatus};

use super::{Chrome, DialogOutcome, is_chord, option_row};
use crate::component::{Component, Handled};
use crate::theme::{Theme, Token};
use crate::voice::strip::Hearing;

pub(super) mod popup;

/// The choices in the order the outcome's index names them: [`DialogOutcome::Selected`] with the index of the choice.
/// "Allow for this session" is listed only when the question offers it; deny is always last.
const HINTS_SESSION: &[(&str, &str)] = &[("y", "once"), ("a", "session"), ("n/esc", "deny"), ("enter", "select")];
const HINTS_ONCE: &[(&str, &str)] = &[("y", "once"), ("n/esc", "deny"), ("enter", "select")];

/// From this many seconds on the countdown is drawn as a warning.
const LAST_SECONDS: u64 = 10;

/// The approval question as a dialog. `outcome` is `Selected(i)` for the choice `i` of the list [`ApprovalDialog::new`]
/// made, `Cancelled` for Esc. A left press on a choice's row picks it (see [`ApprovalDialog::press`]).
#[derive(Debug, Clone)]
pub struct ApprovalDialog {
    pub(super) chrome: Chrome,
    labels: Vec<String>,
    /// Whether "allow for this session" is one of the labels.
    session: bool,
    selected: usize,
    /// When the question is refused without an answer, and the seconds until then that are shown.
    wait: Option<(Instant, u64)>,
    /// Whether the voice panel is on: the dialog then names the spoken answers under the choices.
    voice: bool,
    /// What the voice does with this question, once it asks it.
    status: Option<VoiceStatus>,
    hearing: Option<Hearing>,
    /// The last draw was the popup, whose keys are its buttons' (see `approval_popup`).
    popped: bool,
    outcome: Option<DialogOutcome>,
    /// Where the last render drew: its area, and the screen cells of each choice's label (row, first and end column,
    /// choice).
    area: Rect,
    hits: Vec<(u16, u16, u16, usize)>,
}

impl ApprovalDialog {
    /// The question for `request`: its tool as the title, its detail under it. "Allow once" is highlighted first, or Deny
    /// when `request.deny_focused`.
    pub fn new(request: &AskRequest) -> Self {
        let description = (!request.detail.is_empty()).then(|| request.detail.clone());
        let once = "Allow once".to_owned();
        let (labels, hints) = if request.offers_session {
            (vec![once, session_label(request), "Deny".to_owned()], HINTS_SESSION)
        } else {
            (vec![once, "Deny".to_owned()], HINTS_ONCE)
        };
        let mut chrome = Chrome::new(format!("Allow {}?", request.tool), description, hints);
        chrome.diff = matches!(request.tool.as_str(), "edit" | "write");
        let selected = if request.deny_focused { labels.len() - 1 } else { 0 };
        Self {
            chrome,
            labels,
            session: request.offers_session,
            selected,
            wait: None,
            voice: false,
            status: None,
            hearing: None,
            popped: false,
            outcome: None,
            area: Rect::default(),
            hits: Vec::new(),
        }
    }

    /// Counts down to `until`, when the question is refused without an answer. `now` is when it is queued.
    #[must_use]
    pub fn with_deadline(mut self, until: Instant, now: Instant) -> Self {
        self.wait = Some((until, seconds_left(until, now)));
        self
    }

    /// Shows the voice hint while the voice panel is on.
    #[must_use]
    pub fn with_voice(mut self, on: bool) -> Self {
        self.voice = on;
        self
    }

    /// Sets the voice hint (see [`ApprovalDialog::with_voice`]).
    pub(crate) fn set_voice(&mut self, on: bool) {
        self.voice = on;
    }

    /// The voice's state of this question, shown in place of the hint.
    pub(crate) fn set_voice_status(&mut self, status: Option<VoiceStatus>) {
        self.status = status;
        self.hearing = None;
    }

    /// The user is being heard or transcribed.
    pub(crate) fn set_hearing(&mut self, hearing: Option<Hearing>) {
        self.hearing = hearing;
    }

    /// The rows under the choices while voice is on: the hint, or the step, the phase and what was last heard.
    fn voice_rows(&self, width: u16) -> Vec<(String, Token)> {
        if !self.voice {
            return Vec::new();
        }
        let rows = match &self.status {
            None => vec![(VOICE_HINT.to_owned(), Token::Muted)],
            Some(status) => status_rows(status, self.hearing),
        };
        rows.into_iter()
            .flat_map(|(text, token)| {
                crate::text::wrap(&Line::raw(text), usize::from(width.saturating_sub(2)).max(1))
                    .iter()
                    .map(|row| (row.to_string(), token))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// A press of the mouse on the dialog. A left press on a choice's label picks that choice, as its key does; any other
    /// left press inside the dialog is taken and answers nothing. `held`: the press came too soon after the question
    /// before it (or the question's own arrival), so it answers nothing either.
    pub(crate) fn press(&mut self, event: MouseEvent, held: bool) -> Handled {
        let inside = self.area.contains(Position::new(event.column, event.row));
        if event.kind != MouseEventKind::Down(MouseButton::Left) || !inside {
            return Handled::Ignored;
        }
        let hit = self
            .hits
            .iter()
            .find(|(y, from, to, _)| *y == event.row && (*from..*to).contains(&event.column))
            .map(|&(.., choice)| choice);
        if let (Some(choice), false, None) = (hit, held, &self.outcome) {
            self.outcome = Some(DialogOutcome::Selected(choice));
        }
        Handled::Consumed
    }

    /// Moves the countdown to `now`; true when it shows another second.
    pub(crate) fn count_down(&mut self, now: Instant) -> bool {
        let Some((until, shown)) = &mut self.wait else {
            return false;
        };
        let left = seconds_left(*until, now);
        std::mem::replace(shown, left) != left
    }

    /// When the countdown shows another second; `None` without one, and once it is at 0.
    pub(crate) fn next_count(&self) -> Option<Instant> {
        let (until, shown) = self.wait?;
        until.checked_sub(Duration::from_secs(shown.checked_sub(1)?))
    }

    /// The countdown's row, `None` for a question that waits without an end.
    fn countdown(&self, theme: &Theme) -> Option<Line<'static>> {
        let (_, left) = self.wait?;
        let token = if left > LAST_SECONDS {
            Token::Muted
        } else {
            Token::Warning
        };
        let text = format!("Refused in {left} s without an answer.");
        Some(Line::styled(text, theme.fg(token)))
    }

    /// `Some` once a choice was made or the question dismissed.
    pub fn outcome(&self) -> Option<DialogOutcome> {
        self.outcome.clone()
    }
}

/// The seconds from `now` to `until`, a started one counted whole: 0 only when the time is over.
fn seconds_left(until: Instant, now: Instant) -> u64 {
    let left = until.saturating_duration_since(now);
    left.as_secs() + u64::from(left.subsec_nanos() > 0)
}

/// The line under the choices while the voice panel is on: the words that answer by voice.
const VOICE_HINT: &str = r#"Or say "accept" or "reject"."#;

/// The state of a question asked by voice, then what was last heard for it.
fn status_rows(status: &VoiceStatus, hearing: Option<Hearing>) -> Vec<(String, Token)> {
    let step = match (status.two_step, status.second) {
        (false, _) => "Voice",
        (true, false) => "Voice 1 of 2",
        (true, true) => "Voice 2 of 2",
    };
    let (now, token) = match (status.phase, hearing) {
        (VoicePhase::Reading, _) => ("reading the question. Speech is not heard now.", Token::Warning),
        (VoicePhase::ReadingBack, _) => ("reading back. Speech is not heard now.", Token::Warning),
        (VoicePhase::AskingAgain, _) => ("asking again. Speech is not heard now.", Token::Warning),
        (VoicePhase::GaveUp, _) => ("the question could not be said. Answer on screen.", Token::Warning),
        (VoicePhase::Listening, Some(Hearing::Talking)) => ("hearing you.", Token::Accent),
        (VoicePhase::Listening, Some(Hearing::Transcribing)) => ("transcribing.", Token::Accent),
        (VoicePhase::Listening, None) if status.second => {
            (r#"LISTENING. Say "accept" again, or "reject"."#, Token::Accent)
        }
        (VoicePhase::Listening, None) => (r#"LISTENING. Say "accept" or "reject"."#, Token::Accent),
    };
    let mut rows = vec![(format!("{step}: {now}"), token)];
    if let Some(heard) = &status.heard {
        rows.push((heard_line(heard), Token::Muted));
    }
    rows
}

/// What was last heard, and what became of it.
fn heard_line((words, why): &(String, HeardAs)) -> String {
    let why = match why {
        HeardAs::FirstAccept => "first accept taken.",
        HeardAs::NotListening => "not taken, said before it was listening.",
        HeardAs::Echo => "not taken, it sounded like its own words. Say it again.",
        HeardAs::NotAnAnswer => r#"not taken, it is not "accept" or "reject"."#,
        HeardAs::Unclear => "not taken, not heard clearly.",
    };
    format!("Heard \"{words}\": {why}")
}

/// A choice's label in the rows it takes at `width`: a label too long for one row wraps; the rows after the first are
/// indented under the label.
fn label_pieces(label: &str, width: u16) -> Vec<String> {
    let room = usize::from(width.saturating_sub(4)).max(1);
    let rows: Vec<String> = crate::text::wrap(&Line::raw(label.to_owned()), room)
        .iter()
        .map(ToString::to_string)
        .collect();
    if rows.is_empty() { vec![label.to_owned()] } else { rows }
}

/// The rows of a choice's label at `width` (see [`label_pieces`]): the first one as [`option_row`] draws it.
fn label_lines(label: &str, selected: bool, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    label_pieces(label, width)
        .iter()
        .enumerate()
        .map(|(n, piece)| match (n, selected) {
            (0, _) => option_row(piece, selected, theme),
            (_, true) => Line::styled(format!("  {piece}"), theme.fg(Token::Accent)),
            (_, false) => Line::from(vec![
                Span::raw("  "),
                Span::styled(piece.clone(), theme.fg(Token::Text)),
            ]),
        })
        .collect()
}

/// What "for this session" will cover: for the shell, every command of one program or the one command asked about.
fn session_label(request: &AskRequest) -> String {
    let pattern = &request.pattern;
    if request.tool != "bash" {
        "Allow for this session".to_owned()
    } else if pattern.contains(char::is_whitespace) {
        "Allow this exact command for this session".to_owned()
    } else {
        format!("Allow every `{pattern}` command for this session")
    }
}

impl Component for ApprovalDialog {
    fn height(&mut self, width: u16) -> u16 {
        // The countdown and the blank row under it, the choices (a label wraps over rows), the voice hint.
        let countdown = if self.wait.is_some() { 2 } else { 0 };
        let choices: usize = self.labels.iter().map(|label| label_pieces(label, width).len()).sum();
        let rows = countdown + choices + self.voice_rows(width).len();
        self.chrome.height(u16::try_from(rows).unwrap_or(u16::MAX), width)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        self.popped = false;
        let mut body: Vec<Line<'static>> = Vec::new();
        // Each body line: the choice it names (`None`: the countdown, the hint) and the cells its text takes.
        let mut names: Vec<(Option<usize>, u16)> = Vec::new();
        if let Some(countdown) = self.countdown(theme) {
            body.extend([countdown, Line::default()]);
            names.extend([(None, 0), (None, 0)]);
        }
        for (i, label) in self.labels.iter().enumerate() {
            for line in label_lines(label, i == self.selected, area.width, theme) {
                names.push((Some(i), u16::try_from(line.width()).unwrap_or(u16::MAX)));
                body.push(line);
            }
        }
        for (text, token) in self.voice_rows(area.width) {
            body.push(Line::styled(text, theme.fg(token)));
            names.push((None, 0));
        }
        let top = self.chrome.render(area, buf, theme, Line::default(), body);
        self.area = area;
        // A row past the bottom of the area is not on screen: `press` takes no press outside the area.
        self.hits = names
            .into_iter()
            .enumerate()
            .filter_map(|(row, (choice, cells))| {
                let at = top.checked_add(u16::try_from(row).ok()?)?;
                let from = area.x + 1;
                Some((area.y.saturating_add(at), from, from.saturating_add(cells), choice?))
            })
            .collect();
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        // Ctrl+A and Ctrl+Y are the prompt's editing keys: typed with a chord, a letter is no answer.
        if is_chord(key) {
            return Handled::Ignored;
        }
        if self.chrome.page(key.code) {
            return Handled::Consumed;
        }
        let count = self.labels.len();
        let choice = match key.code {
            KeyCode::Char('y' | 'Y') => 0,
            KeyCode::Char('a' | 'A') if self.popped => 0,
            KeyCode::Char('s' | 'S') if self.popped && self.session => 1,
            KeyCode::Char('a' | 'A') if self.session => 1,
            KeyCode::Char('n' | 'N') => count - 1,
            KeyCode::Enter => self.selected,
            KeyCode::Esc => {
                self.outcome = Some(DialogOutcome::Cancelled);
                return Handled::Consumed;
            }
            KeyCode::Left if self.popped => {
                self.selected = (self.selected + count - 1) % count;
                return Handled::Consumed;
            }
            KeyCode::Right if self.popped => {
                self.selected = (self.selected + 1) % count;
                return Handled::Consumed;
            }
            KeyCode::Up | KeyCode::BackTab => {
                self.selected = (self.selected + count - 1) % count;
                return Handled::Consumed;
            }
            KeyCode::Down | KeyCode::Tab => {
                self.selected = (self.selected + 1) % count;
                return Handled::Consumed;
            }
            _ => return Handled::Ignored,
        };
        self.outcome = Some(DialogOutcome::Selected(choice));
        Handled::Consumed
    }

    fn cursor(&self, _area: Rect) -> Option<Position> {
        None
    }

    fn handle_mouse(&mut self, event: MouseEvent) -> Handled {
        self.press(event, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEventKind, KeyEventState, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn request() -> AskRequest {
        AskRequest {
            tool: "bash".into(),
            pattern: "rm".into(),
            summary: "bash `rm x`".into(),
            detail: "rm x".into(),
            offers_session: true,
            deny_focused: false,
            rule: None,
        }
    }

    #[test]
    fn the_dialog_says_the_step_the_phase_and_what_was_heard() {
        let theme = Theme::default();
        let mut dialog = ApprovalDialog::new(&request()).with_voice(true);
        let text = |dialog: &mut ApprovalDialog| {
            let area = Rect::new(0, 0, 100, dialog.height(100));
            let mut buf = Buffer::empty(area);
            dialog.render(area, &mut buf, &theme);
            buf.content
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
        };
        let mut status = VoiceStatus {
            two_step: true,
            second: false,
            phase: VoicePhase::Reading,
            heard: None,
            about: String::new(),
        };
        dialog.set_voice_status(Some(status.clone()));
        assert!(text(&mut dialog).contains("Voice 1 of 2: reading the question. Speech is not heard now."));
        status.phase = VoicePhase::Listening;
        dialog.set_voice_status(Some(status.clone()));
        assert!(text(&mut dialog).contains(r#"Voice 1 of 2: LISTENING. Say "accept" or "reject"."#));
        dialog.set_hearing(Some(Hearing::Transcribing));
        assert!(text(&mut dialog).contains("Voice 1 of 2: transcribing."));
        status.second = true;
        status.phase = VoicePhase::ReadingBack;
        status.heard = Some(("Accept.".into(), HeardAs::FirstAccept));
        dialog.set_voice_status(Some(status.clone()));
        let shown = text(&mut dialog);
        assert!(
            shown.contains("Voice 2 of 2: reading back. Speech is not heard now."),
            "{shown}"
        );
        assert!(shown.contains(r#"Heard "Accept.": first accept taken."#), "{shown}");
        status.phase = VoicePhase::Listening;
        status.heard = Some(("Accept.".into(), HeardAs::NotListening));
        dialog.set_voice_status(Some(status));
        let shown = text(&mut dialog);
        assert!(
            shown.contains(r#"Voice 2 of 2: LISTENING. Say "accept" again, or "reject"."#),
            "{shown}"
        );
        assert!(
            shown.contains(r#"Heard "Accept.": not taken, said before it was listening."#),
            "{shown}"
        );
    }

    /// A press picks a choice only on its label's own cells.
    #[test]
    fn a_press_answers_only_on_the_drawn_label() {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        let area = Rect::new(5, 0, 60, 20);
        let mut buf = Buffer::empty(area);
        let mut dialog = ApprovalDialog::new(&request());
        dialog.render(area, &mut buf, &Theme::default());
        let (row, from, to, _) = dialog.hits[0];
        let text: String = (from..to).map(|x| buf[(x, row)].symbol()).collect();
        assert!(
            text.contains("Allow once") && from == area.x + 1,
            "{from}..{to} {text:?}"
        );
        let press = |dialog: &mut ApprovalDialog, column| {
            let event = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            };
            dialog.press(event, false);
            dialog.outcome()
        };
        assert_eq!(press(&mut dialog, from - 1), None, "on the border");
        assert_eq!(press(&mut dialog, to), None, "past the label");
        assert_eq!(press(&mut dialog, to - 1), Some(DialogOutcome::Selected(0)));
    }

    #[test]
    fn letters_and_enter_pick_a_choice() {
        let cases = [
            (vec![KeyCode::Char('y')], DialogOutcome::Selected(0)),
            (vec![KeyCode::Char('A')], DialogOutcome::Selected(1)),
            (vec![KeyCode::Char('n')], DialogOutcome::Selected(2)),
            (vec![KeyCode::Enter], DialogOutcome::Selected(0)),
            (vec![KeyCode::Down, KeyCode::Enter], DialogOutcome::Selected(1)),
            (vec![KeyCode::Up, KeyCode::Enter], DialogOutcome::Selected(2)),
            (vec![KeyCode::Esc], DialogOutcome::Cancelled),
        ];
        for (keys, want) in cases {
            let mut d = ApprovalDialog::new(&request());
            assert_eq!(d.outcome(), None);
            for k in keys {
                d.handle_key(key(k));
            }
            assert_eq!(d.outcome(), Some(want));
        }
    }

    #[test]
    fn ask_mode_offers_only_once_and_deny() {
        let mut req = request();
        req.offers_session = false;
        let cases = [
            (vec![KeyCode::Char('y')], DialogOutcome::Selected(0)),
            (vec![KeyCode::Char('n')], DialogOutcome::Selected(1)),
            (vec![KeyCode::Down, KeyCode::Enter], DialogOutcome::Selected(1)),
            (vec![KeyCode::Up, KeyCode::Enter], DialogOutcome::Selected(1)),
        ];
        for (keys, want) in cases {
            let mut d = ApprovalDialog::new(&req);
            for k in keys {
                d.handle_key(key(k));
            }
            assert_eq!(d.outcome(), Some(want));
        }
        let mut d = ApprovalDialog::new(&req);
        assert_eq!(d.labels, ["Allow once", "Deny"]);
        assert_eq!(d.handle_key(key(KeyCode::Char('a'))), Handled::Ignored);
    }

    /// A question that starts on Deny: Enter picks Deny (the last choice), with or without the session choice.
    #[test]
    fn a_deny_focused_question_starts_on_deny() {
        let mut once_only = request();
        once_only.offers_session = false;
        once_only.deny_focused = true;
        let mut d = ApprovalDialog::new(&once_only);
        d.handle_key(key(KeyCode::Enter));
        assert_eq!(d.outcome(), Some(DialogOutcome::Selected(1)));
        let mut with_session = request();
        with_session.deny_focused = true;
        let mut d = ApprovalDialog::new(&with_session);
        d.handle_key(key(KeyCode::Enter));
        assert_eq!(d.outcome(), Some(DialogOutcome::Selected(2)));
    }

    /// A shell grant is for a program or for one command: the choice says which before it is taken.
    #[test]
    fn the_session_choice_says_what_it_covers() {
        let label = |tool: &str, pattern: &str| {
            let mut req = request();
            (req.tool, req.pattern) = (tool.into(), pattern.into());
            ApprovalDialog::new(&req).labels[1].clone()
        };
        assert_eq!(label("bash", "cargo"), "Allow every `cargo` command for this session");
        assert_eq!(label("bash", "sudo ls"), "Allow this exact command for this session");
        assert_eq!(label("edit", "src"), "Allow for this session");
        assert_eq!(label("subagent", "a model"), "Allow for this session");
    }

    /// The countdown has a row of its own above the choices, and its last ten seconds look like a warning.
    #[test]
    fn the_countdown_stands_above_the_choices_and_ends_as_a_warning() {
        let theme = Theme::default();
        let now = Instant::now();
        let plain = ApprovalDialog::new(&request()).height(80);
        for (left, token) in [
            (60, Token::Muted),
            (11, Token::Muted),
            (10, Token::Warning),
            (1, Token::Warning),
        ] {
            let mut d = ApprovalDialog::new(&request()).with_deadline(now + Duration::from_secs(left), now);
            assert_eq!(d.height(80), plain + 2);
            let area = Rect::new(0, 0, 80, d.height(80));
            let mut buf = Buffer::empty(area);
            d.render(area, &mut buf, &theme);
            let row = |text: &str| {
                let of = |y: u16| (0..80).map(|x| buf[(x, y)].symbol()).collect::<String>();
                (0..area.height).find(|&y| of(y).contains(text)).expect("on the screen")
            };
            let at = row(&format!("Refused in {left} s without an answer."));
            assert_eq!(at + 2, row("→ Allow once"), "{left}");
            assert_eq!(Some(buf[(1, at)].fg), theme.fg(token).fg, "{left}");
        }
    }

    #[test]
    fn other_keys_are_not_taken() {
        let mut d = ApprovalDialog::new(&request());
        assert_eq!(d.handle_key(key(KeyCode::Char('x'))), Handled::Ignored);
        assert_eq!(d.outcome(), None);
    }

    #[test]
    fn the_title_names_the_tool_and_the_detail_is_the_description() {
        let d = ApprovalDialog::new(&request());
        assert_eq!(d.chrome.title, "Allow bash?");
        assert_eq!(d.chrome.description.as_deref(), Some("rm x"));
    }

    /// The description rows of a dialog 20 rows high, read page by page. Every page must show the choices.
    fn read_by_paging(d: &mut ApprovalDialog, width: u16) -> String {
        let area = Rect::new(0, 0, width, 20);
        let mut read: Vec<String> = Vec::new();
        loop {
            let mut buf = Buffer::empty(area);
            d.render(area, &mut buf, &Theme::default());
            let rows: Vec<String> = buf
                .content()
                .chunks(usize::from(width))
                .map(|row| row.iter().map(ratatui::buffer::Cell::symbol).collect())
                .collect();
            let shown = |text: &str| rows.iter().position(|row| row.contains(text));
            assert!(shown("Allow once").and(shown("Deny")).is_some(), "{width}: {rows:#?}");
            // "lines 1-9 of 40 · PgUp/PgDn", under the rows it counts.
            let at = shown("PgUp/PgDn").expect("a page position");
            let numbers: Vec<usize> = rows[at]
                .split(|c: char| !c.is_ascii_digit())
                .filter_map(|n| n.parse().ok())
                .collect();
            let (first, last, total) = (numbers[0], numbers[1], numbers[2]);
            assert!(first <= read.len() + 1, "{width}: a page skips rows: {rows:#?}");
            read.extend_from_slice(&rows[at + read.len() - last..at]);
            if last == total {
                return read.concat();
            }
            d.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        }
    }

    /// The reasons of a dangerous command were cut at the edge of a narrow terminal.
    #[test]
    fn a_reason_is_read_to_its_end_at_a_narrow_width() {
        let mut req = request();
        req.detail = "git stash drop; rm -rf ~\nRule rm.recursive-force-root-or-home: rm -rf of the root or home directory is always blocked.".into();
        let mut d = ApprovalDialog::new(&req);
        let shown = |d: &mut ApprovalDialog, width: u16| {
            let area = Rect::new(0, 0, width, d.height(width));
            let mut buf = Buffer::empty(area);
            d.render(area, &mut buf, &Theme::default());
            let cells = buf.content().iter().map(ratatui::buffer::Cell::symbol);
            cells
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        let narrow = shown(&mut d, 44);
        assert!(
            narrow.contains("home directory is always blocked. Allow once")
                || narrow.contains("always blocked. → Allow once"),
            "{narrow}"
        );
        assert!(d.height(44) > d.height(130));
        // A long command is wrapped too: the pages show all of it, and every page keeps the choices on screen.
        let mut lines: Vec<String> = (1..=30).map(|n| format!("{} end{n}", "word ".repeat(9))).collect();
        lines.push("x".repeat(100));
        req.detail = lines.join("\n");
        for width in [44, 130] {
            let read = read_by_paging(&mut ApprovalDialog::new(&req), width);
            let letters = |text: &str| text.split_whitespace().collect::<String>();
            assert_eq!(letters(&read), letters(&req.detail), "{width}");
        }
    }

    fn click(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// The dialog drawn in a `width` x `height` area, as the app draws it at the prompt.
    fn draw(d: &mut ApprovalDialog, width: u16, height: u16) -> Buffer {
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        d.render(area, &mut buf, &Theme::default());
        buf
    }

    fn row_text(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
    }

    /// The first screen row that shows `text`.
    fn row_with(buf: &Buffer, text: &str) -> u16 {
        (0..buf.area.height)
            .find(|&y| row_text(buf, y).contains(text))
            .unwrap_or_else(|| panic!("{text} is drawn"))
    }

    /// A click on each choice's row picks it, as its key does, with and without the session choice.
    #[test]
    fn a_click_on_a_choice_row_gives_the_answer_of_its_key() {
        for session in [true, false] {
            let mut req = request();
            req.offers_session = session;
            let labels = ApprovalDialog::new(&req).labels;
            for (i, label) in labels.iter().enumerate() {
                let mut clicked = ApprovalDialog::new(&req);
                let height = clicked.height(80);
                let buf = draw(&mut clicked, 80, height);
                let y = row_with(&buf, label);
                assert_eq!(clicked.press(click(2, y), false), Handled::Consumed, "{label}");
                let letter = match i {
                    0 => 'y',
                    _ if i + 1 == labels.len() => 'n',
                    _ => 'a',
                };
                let mut keyed = ApprovalDialog::new(&req);
                keyed.handle_key(key(KeyCode::Char(letter)));
                assert_eq!(clicked.outcome(), keyed.outcome(), "{label}");
                assert_eq!(clicked.outcome(), Some(DialogOutcome::Selected(i)), "{label}");
            }
        }
    }

    /// A press beside a label, on the countdown or on the detail answers nothing, and is taken by the dialog.
    #[test]
    fn a_press_elsewhere_in_the_dialog_answers_nothing() {
        let now = Instant::now();
        let mut d = ApprovalDialog::new(&request()).with_deadline(now + Duration::from_secs(30), now);
        let height = d.height(80);
        let buf = draw(&mut d, 80, height);
        let (once, countdown, detail) = (
            row_with(&buf, "Allow once"),
            row_with(&buf, "Refused in"),
            row_with(&buf, "rm x"),
        );
        for (column, row) in [(60, once), (2, countdown), (2, detail)] {
            assert_eq!(d.press(click(column, row), false), Handled::Consumed, "{column},{row}");
            assert_eq!(d.outcome(), None, "{column},{row}");
        }
        // Outside the dialog is not the dialog's press.
        assert_eq!(d.press(click(2, height + 3), false), Handled::Ignored);
        // A press that came too soon after the question answers nothing either.
        assert_eq!(d.press(click(2, once), true), Handled::Consumed);
        assert_eq!(d.outcome(), None);
        assert_eq!(d.press(click(2, once), false), Handled::Consumed);
        assert_eq!(d.outcome(), Some(DialogOutcome::Selected(0)));
    }

    /// A label too long for a 40-column screen wraps, and each of its rows picks the choice.
    #[test]
    fn a_wrapped_label_picks_its_choice_on_each_row() {
        let mut req = request();
        req.pattern = "rm".into();
        let mut d = ApprovalDialog::new(&req);
        let height = d.height(40);
        let buf = draw(&mut d, 40, height);
        let first = row_with(&buf, "Allow every");
        let second = row_with(&buf, "session");
        assert!(second > first, "the label takes two rows");
        assert_eq!(d.press(click(2, second), false), Handled::Consumed);
        assert_eq!(d.outcome(), Some(DialogOutcome::Selected(1)));
        let mut d = ApprovalDialog::new(&req);
        draw(&mut d, 40, height);
        d.press(click(2, first), false);
        assert_eq!(d.outcome(), Some(DialogOutcome::Selected(1)));
    }

    /// A long detail scrolled to a later page: the choices are where that page drew them.
    #[test]
    fn a_choice_is_clicked_where_the_scrolled_page_drew_it() {
        let mut req = request();
        req.detail = (1..=30).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
        let mut d = ApprovalDialog::new(&req);
        draw(&mut d, 44, 20);
        d.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        let buf = draw(&mut d, 44, 20);
        assert!(row_with(&buf, "PgUp/PgDn") > 0, "the page is cut");
        let deny = row_with(&buf, "Deny");
        assert_eq!(d.press(click(2, deny), false), Handled::Consumed);
        assert_eq!(d.outcome(), Some(DialogOutcome::Selected(2)));
    }

    /// The voice hint is one muted row under the choices, and only while the voice panel is on.
    #[test]
    fn the_voice_hint_shows_only_with_voice_on() {
        let theme = Theme::default();
        let mut off = ApprovalDialog::new(&request());
        let plain = off.height(80);
        let buf = draw(&mut off, 80, plain);
        assert!(
            (0..plain).all(|y| !row_text(&buf, y).contains("Or say")),
            "no hint without voice"
        );
        let mut on = ApprovalDialog::new(&request()).with_voice(true);
        assert_eq!(on.height(80), plain + 1);
        let buf = draw(&mut on, 80, plain + 1);
        let at = row_with(&buf, r#"Or say "accept" or "reject"."#);
        assert_eq!(at, row_with(&buf, "Deny") + 1, "under the choices");
        assert_eq!(buf[(1, at)].fg, theme.color(Token::Muted));
        on.set_voice(false);
        assert_eq!(on.height(80), plain);
    }
}
