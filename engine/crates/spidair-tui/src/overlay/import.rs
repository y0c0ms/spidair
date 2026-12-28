//! `/import-providers` panel: detect the other harnesses, pick what to bring, apply it (see issue 35).
//!
//! The panel holds no file access and no secret. The host detects, plans and applies (`spidair providers import`
//! shares that code); the panel asks with an [`ImportRequest`] (an [`AppCommand::ImportProviders`]) and gets the
//! answer as an [`ImportUpdate`] (a `UiRequest::ImportProviders`). Every text in an update is already free of values:
//! ids, counts and statuses only. A sign-in row hands off to `/login <provider>`.
//!
//! Steps: the harness list, then the pick list, then (only for rows whose key differs from what is stored) the
//! keep-or-replace choice, then the result. Esc goes back a step; on the first list it closes.

use std::collections::VecDeque;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::{Panel, PanelOutcome, scrolled};
use crate::app::AppCommand;
use crate::component::{Component, Handled};
use crate::theme::{Theme, Token};

/// What the panel asks the host for. The answer comes back as an [`ImportUpdate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportRequest {
    /// Look for every harness (off the UI thread).
    Detect,
    /// The pick list of one harness (its name, as `spidair providers import --harness`).
    Plan(String),
    /// Apply the ticked rows.
    Apply {
        /// The harness name.
        harness: String,
        /// The ids of the ticked rows ([`PickRow::id`]).
        ids: Vec<String>,
        /// The ids of the conflicting rows to replace; a conflicting row that is not here is kept.
        replace: Vec<String>,
    },
}

/// One harness row of the first list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessEntry {
    /// The harness name (for [`ImportRequest::Plan`]).
    pub id: String,
    /// Display name.
    pub label: String,
    /// "6 keys, 2 endpoints", "not installed", or a reader's error text.
    pub summary: String,
    /// Can be picked. False for "not installed" and for a reader error.
    pub available: bool,
}

/// One row of the pick list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickRow {
    /// What [`ImportRequest::Apply`] names the row by (a provider id; for Google `subscription`, `project:<id>`,
    /// `core`).
    pub id: String,
    /// What the row is, as the screen says it ("my-project  us-central1 · ADC present").
    pub label: String,
    /// What it becomes ("key copied", "sign in again", "already imported").
    pub what: String,
    /// Ticked at first.
    pub ticked: bool,
    /// Space can tick it: there is something new or conflicting to apply.
    pub tickable: bool,
    /// A different value is stored: applying asks keep or replace.
    pub conflict: bool,
    /// Enter hands off to `/login <provider>`.
    pub sign_in: Option<String>,
}

/// The pick list of one harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickData {
    /// The harness name.
    pub harness: String,
    /// Display name.
    pub label: String,
    /// The rows.
    pub rows: Vec<PickRow>,
    /// Lines under the list (gcloud notes).
    pub notes: Vec<String>,
}

/// The result of an apply: one line per row, and the providers still to sign in to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyDone {
    /// "added", "replaced" ... lines, ids and words only.
    pub lines: Vec<String>,
    /// Providers to hand off to `/login`.
    pub sign_in: Vec<String>,
}

/// What the host sends the open panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportUpdate {
    /// The harness rows.
    Detected(Vec<HarnessEntry>),
    /// The pick list.
    Picked(PickData),
    /// A step failed; the text names the file and the problem, never a value.
    Failed(String),
    /// The apply finished.
    Applied(ApplyDone),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Screen {
    Detecting,
    Harnesses {
        entries: Vec<HarnessEntry>,
        cursor: usize,
    },
    Planning {
        label: String,
    },
    Pick {
        data: PickData,
        cursor: usize,
    },
    /// Asks keep or replace for each conflicting ticked row, in order.
    Conflicts {
        data: PickData,
        queue: Vec<usize>,
        at: usize,
        replace: Vec<String>,
    },
    Applying,
    Done(ApplyDone),
    Failed(String),
}

/// The `/import-providers` panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportPanel {
    screen: Screen,
    outcomes: VecDeque<PanelOutcome>,
    /// Why the last Enter did nothing; cleared by the next key.
    notice: Option<String>,
    /// Rows paged away from the cursor's (see [`scrolled`]).
    scroll: isize,
}

impl Default for ImportPanel {
    fn default() -> Self {
        Self::new()
    }
}

fn send(request: ImportRequest) -> PanelOutcome {
    PanelOutcome::Send(AppCommand::ImportProviders(request))
}

impl ImportPanel {
    /// The panel, already asking the host to detect.
    pub fn new() -> Self {
        Self {
            screen: Screen::Detecting,
            outcomes: VecDeque::from([send(ImportRequest::Detect)]),
            notice: None,
            scroll: 0,
        }
    }

    /// Takes the host's answer.
    pub fn update(&mut self, update: ImportUpdate) {
        self.screen = match (update, std::mem::replace(&mut self.screen, Screen::Detecting)) {
            (ImportUpdate::Detected(entries), _) => {
                let cursor = entries.iter().position(|e| e.available).unwrap_or(0);
                Screen::Harnesses { entries, cursor }
            }
            (ImportUpdate::Picked(data), Screen::Planning { .. }) => {
                let cursor = 0;
                Screen::Pick { data, cursor }
            }
            (ImportUpdate::Applied(done), Screen::Applying) => Screen::Done(done),
            (ImportUpdate::Failed(text), _) => Screen::Failed(text),
            // An answer for a step the user already left.
            (_, old) => old,
        };
    }

    /// The pick rows, when on that screen, for tests.
    pub fn pick(&self) -> Option<&PickData> {
        match &self.screen {
            Screen::Pick { data, .. } | Screen::Conflicts { data, .. } => Some(data),
            _ => None,
        }
    }

    /// The notice under the list, for tests.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    fn ask_detect(&mut self) {
        self.screen = Screen::Detecting;
        self.outcomes.push_back(send(ImportRequest::Detect));
    }

    fn key_harnesses(&mut self, code: KeyCode) {
        let Screen::Harnesses { entries, cursor } = &mut self.screen else {
            return;
        };
        match code {
            KeyCode::Esc => self.outcomes.push_back(PanelOutcome::Close),
            KeyCode::Up => {
                if let Some(i) = (0..*cursor).rev().find(|i| entries[*i].available) {
                    *cursor = i;
                }
            }
            KeyCode::Down => {
                if let Some(i) = (*cursor + 1..entries.len()).find(|i| entries[*i].available) {
                    *cursor = i;
                }
            }
            KeyCode::Enter => {
                if let Some(e) = entries.get(*cursor).filter(|e| e.available) {
                    let (id, label) = (e.id.clone(), e.label.clone());
                    self.screen = Screen::Planning { label };
                    self.outcomes.push_back(send(ImportRequest::Plan(id)));
                }
            }
            _ => {}
        }
    }

    fn key_pick(&mut self, code: KeyCode) {
        let Screen::Pick { data, cursor } = &mut self.screen else {
            return;
        };
        let last = data.rows.len(); // the action row
        match code {
            KeyCode::Esc => self.ask_detect(),
            KeyCode::Up => *cursor = cursor.saturating_sub(1),
            KeyCode::Down => *cursor = (*cursor + 1).min(last),
            KeyCode::Char(' ') => {
                if let Some(row) = data.rows.get_mut(*cursor) {
                    self.notice = tick(row);
                }
            }
            KeyCode::Enter => match data.rows.get_mut(*cursor) {
                Some(row) => {
                    if let Some(provider) = &row.sign_in {
                        self.outcomes
                            .push_back(PanelOutcome::SendAndClose(AppCommand::Login(provider.clone())));
                    } else if row.tickable {
                        row.ticked = !row.ticked;
                    }
                }
                None => self.start_apply(),
            },
            _ => {}
        }
    }

    fn start_apply(&mut self) {
        let Screen::Pick { data, .. } = &self.screen else {
            return;
        };
        let ticked: Vec<usize> = (0..data.rows.len()).filter(|i| data.rows[*i].ticked).collect();
        if ticked.is_empty() {
            self.notice = Some("nothing is ticked".into());
            return;
        }
        let queue: Vec<usize> = ticked.into_iter().filter(|i| data.rows[*i].conflict).collect();
        let data = data.clone();
        if queue.is_empty() {
            self.finish(&data, Vec::new());
        } else {
            self.screen = Screen::Conflicts {
                data,
                queue,
                at: 0,
                replace: Vec::new(),
            };
        }
    }

    fn finish(&mut self, data: &PickData, replace: Vec<String>) {
        let ids = data.rows.iter().filter(|r| r.ticked).map(|r| r.id.clone()).collect();
        self.screen = Screen::Applying;
        self.outcomes.push_back(send(ImportRequest::Apply {
            harness: data.harness.clone(),
            ids,
            replace,
        }));
    }

    fn key_conflict(&mut self, code: KeyCode) {
        let Screen::Conflicts {
            data,
            queue,
            at,
            replace,
        } = &mut self.screen
        else {
            return;
        };
        let answer = match code {
            KeyCode::Esc => {
                let (data, cursor) = (data.clone(), 0);
                self.screen = Screen::Pick { data, cursor };
                return;
            }
            KeyCode::Char('k' | 'K') => false,
            KeyCode::Char('r' | 'R') => true,
            _ => return,
        };
        if answer {
            replace.push(data.rows[queue[*at]].id.clone());
        }
        *at += 1;
        if *at >= queue.len() {
            let (data, replace) = (data.clone(), std::mem::take(replace));
            self.finish(&data, replace);
        }
    }

    fn key_done(&mut self, code: KeyCode) {
        let Screen::Done(done) = &self.screen else {
            return;
        };
        match code {
            KeyCode::Enter => match done.sign_in.first() {
                Some(provider) => self
                    .outcomes
                    .push_back(PanelOutcome::SendAndClose(AppCommand::Login(provider.clone()))),
                None => self.ask_detect(),
            },
            KeyCode::Esc => self.ask_detect(),
            _ => {}
        }
    }

    fn lines(&self, theme: Option<&Theme>) -> Vec<(Line<'static>, bool)> {
        let style = |token: Token| theme.map_or_else(Style::new, |t| t.fg(token));
        let look = Look {
            text: style(Token::Text),
            muted: style(Token::Muted),
            accent: style(Token::Accent),
        };
        let mut out: Vec<(Line<'static>, bool)> = Vec::new();
        let plain = |s: String, st: Style| Line::from(Span::styled(s, st));
        match &self.screen {
            Screen::Detecting => out.push((plain("  Looking for other harnesses...".into(), look.muted), false)),
            Screen::Planning { label } => out.push((plain(format!("  Reading {label}..."), look.muted), false)),
            Screen::Applying => out.push((plain("  Importing...".into(), look.muted), false)),
            Screen::Failed(t) => out.push((plain(format!("  {t}"), style(Token::Error)), false)),
            Screen::Harnesses { entries, cursor } => harness_lines(entries, *cursor, &look, &mut out),
            Screen::Pick { data, cursor } => pick_lines(data, *cursor, &look, &mut out),
            Screen::Conflicts { data, queue, at, .. } => {
                let row = &data.rows[queue[*at]];
                out.push((
                    plain(
                        format!("  {} already has a different one stored.", row.label),
                        look.text,
                    ),
                    false,
                ));
                out.push((plain(String::new(), look.text), false));
                out.push((plain("  k  keep what is stored".into(), look.accent), true));
                out.push((
                    plain("  r  replace it with the imported one".into(), look.accent),
                    false,
                ));
                out.push((plain(format!("  ({} of {})", *at + 1, queue.len()), look.muted), false));
            }
            Screen::Done(done) => {
                for l in &done.lines {
                    out.push((plain(format!("  {l}"), look.text), false));
                }
                if done.lines.is_empty() {
                    out.push((plain("  Nothing to do.".into(), look.muted), false));
                }
            }
        }
        out
    }
}

/// The three text styles of the panel.
struct Look {
    text: Style,
    muted: Style,
    accent: Style,
}

type Lines = Vec<(Line<'static>, bool)>;

/// Space on a row: ticks or unticks it; the notice says why a row cannot be ticked.
fn tick(row: &mut PickRow) -> Option<String> {
    if row.tickable {
        row.ticked = !row.ticked;
        return None;
    }
    let why = if row.sign_in.is_some() {
        "enter signs in"
    } else {
        "nothing to import for this row"
    };
    Some(why.into())
}

fn harness_lines(entries: &[HarnessEntry], cursor: usize, look: &Look, out: &mut Lines) {
    let width = entries.iter().map(|e| e.label.width()).max().unwrap_or(0);
    for (i, e) in entries.iter().enumerate() {
        let pad = " ".repeat(width - e.label.width());
        let on = i == cursor && e.available;
        let line = format!("{} {}{pad}  {}", if on { "›" } else { " " }, e.label, e.summary);
        let st = match (e.available, on) {
            (false, _) => look.muted,
            (true, true) => look.accent,
            (true, false) => look.text,
        };
        out.push((Line::from(Span::styled(line, st)), on));
    }
}

fn pick_lines(data: &PickData, cursor: usize, look: &Look, out: &mut Lines) {
    for (i, r) in data.rows.iter().enumerate() {
        let on = i == cursor;
        let mark = if r.ticked { "[x]" } else { "[ ]" };
        let line = format!("{} {mark} {}  {}", if on { "›" } else { " " }, r.label, r.what);
        let active = r.tickable || r.sign_in.is_some();
        let st = match (on, active) {
            (true, _) => look.accent,
            (false, true) => look.text,
            (false, false) => look.muted,
        };
        out.push((Line::from(Span::styled(line, st)), on));
    }
    let n = data.rows.iter().filter(|r| r.ticked).count();
    let on = cursor == data.rows.len();
    let action = format!("{} Import selected ({n})", if on { "›" } else { " " });
    out.push((
        Line::from(Span::styled(action, if on { look.accent } else { look.text })),
        on,
    ));
    for note in &data.notes {
        out.push((Line::from(Span::styled(format!("  {note}"), look.muted)), false));
    }
}

impl Component for ImportPanel {
    fn height(&mut self, _width: u16) -> u16 {
        u16::try_from(self.lines(None).len()).unwrap_or(u16::MAX)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let lines = self.lines(Some(theme));
        let notice = self
            .notice
            .as_ref()
            .map(|n| Line::styled(format!("  {n}"), theme.fg(Token::Muted)));
        scrolled::draw(area, buf, &lines, notice.as_ref(), &mut self.scroll);
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        self.notice = None;
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return Handled::Consumed;
        }
        // Page Up and Page Down read on in any screen; a result has no cursor, so the arrows read it too. A key that
        // moves the cursor brings its row back.
        let reading = matches!(self.screen, Screen::Done(_) | Screen::Failed(_));
        match key.code {
            KeyCode::PageUp => self.scroll -= scrolled::PAGE,
            KeyCode::PageDown => self.scroll += scrolled::PAGE,
            KeyCode::Up if reading => self.scroll -= 1,
            KeyCode::Down if reading => self.scroll += 1,
            _ => self.scroll = 0,
        }
        match &self.screen {
            Screen::Harnesses { .. } => self.key_harnesses(key.code),
            Screen::Pick { .. } => self.key_pick(key.code),
            Screen::Conflicts { .. } => self.key_conflict(key.code),
            Screen::Done(_) => self.key_done(key.code),
            Screen::Failed(_) => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
                    self.ask_detect();
                }
            }
            // A step is running: Esc leaves.
            Screen::Detecting | Screen::Planning { .. } | Screen::Applying => {
                if key.code == KeyCode::Esc {
                    self.outcomes.push_back(PanelOutcome::Close);
                }
            }
        }
        Handled::Consumed
    }
}

impl Panel for ImportPanel {
    fn title(&self) -> String {
        "Import providers".into()
    }

    fn title_right(&self) -> String {
        match &self.screen {
            Screen::Pick { data, .. } | Screen::Conflicts { data, .. } => data.label.clone(),
            Screen::Planning { label } => label.clone(),
            _ => String::new(),
        }
    }

    fn hint(&self) -> String {
        match &self.screen {
            Screen::Harnesses { .. } => "↑↓ move · enter choose · esc close",
            Screen::Pick { .. } => "↑↓ move · space tick · enter sign in / import selected · esc back",
            Screen::Conflicts { .. } => "k keep · r replace · esc back",
            Screen::Done(d) if !d.sign_in.is_empty() => "enter sign in · esc back",
            Screen::Done(_) | Screen::Failed(_) => "enter or esc back",
            Screen::Detecting | Screen::Planning { .. } | Screen::Applying => "esc close",
        }
        .into()
    }

    fn take_outcome(&mut self) -> Option<PanelOutcome> {
        self.outcomes.pop_front()
    }
}
