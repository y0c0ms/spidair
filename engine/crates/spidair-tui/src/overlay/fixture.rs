//! A two-pane fixture panel: the frame and the key routing are tested with it, and the phase-2 panels are built the
//! same way. It is not a command's panel.

use crossterm::event::KeyEvent;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::pane::{self, Group, PaneAction, PaneState, Row};
use super::{Panel, PanelOutcome};
use crate::component::{Component, Handled};
use crate::theme::{Theme, Token};

/// Rows shown per pane before the list scrolls.
const MAX_ROWS: usize = 12;

/// The fixture's rows: a `Local` group (one with columns, one favourite, one with a footer) and a `Remote` group with
/// a help line; an empty group shows the "no matches" text when filtered to it.
fn groups() -> Vec<Group<u32>> {
    let row = |label: &str, value: u32| Row {
        label: label.into(),
        detail: format!("{value}k"),
        columns: None,
        footer: None,
        favorite: false,
        mark: " ".into(),
        dim: false,
        search: label.to_lowercase(),
        value,
    };
    let mut alpha = row("alpha", 1);
    alpha.mark = "●".into();
    let mut beta = row("beta", 2);
    beta.favorite = true;
    beta.footer = Some("128k context · $1.00 per million input".into());
    let mut gamma = row("gamma", 3);
    gamma.columns = Some(vec!["200k".into(), "on".into()]);
    let local = Group {
        label: "Local".into(),
        mark: "•".into(),
        rows: vec![alpha, beta, gamma],
        help: vec!["Start a local server to see more.".into()],
    };
    let remote = Group {
        label: "Remote".into(),
        mark: "•".into(),
        rows: vec![row("delta", 4)],
        help: Vec::new(),
    };
    let empty = Group {
        label: "Empty".into(),
        mark: "•".into(),
        rows: Vec::new(),
        help: Vec::new(),
    };
    vec![local, remote, empty]
}

/// The fixture panel: a [`PaneState`] over fixed groups. Esc closes it; other keys move the pane's cursor and edit
/// its filter, and are consumed.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixturePanel {
    state: PaneState<u32>,
    outcome: Option<PanelOutcome>,
}

impl FixturePanel {
    /// The fixture with the cursor on the first row of the first group.
    pub fn new() -> Self {
        Self {
            state: PaneState::new(groups(), ""),
            outcome: None,
        }
    }

    /// The pane state, for tests.
    pub fn state(&self) -> &PaneState<u32> {
        &self.state
    }

    fn options(theme: &Theme) -> pane::RenderOptions {
        pane::RenderOptions {
            max_rows: MAX_ROWS,
            highlight: theme.fg(Token::Accent),
            owner: theme.fg(Token::MdLink),
            border: theme.fg(Token::BorderAccent),
            muted: theme.fg(Token::Muted),
            no_counts: false,
        }
    }
}

impl Default for FixturePanel {
    fn default() -> Self {
        Self::new()
    }
}

impl Component for FixturePanel {
    fn height(&mut self, width: u16) -> u16 {
        // Colours do not change the height.
        let plain = pane::RenderOptions {
            max_rows: MAX_ROWS,
            ..pane::RenderOptions::default()
        };
        let lines = pane::body_lines(&self.state, width, &plain);
        u16::try_from(lines.len()).unwrap_or(u16::MAX)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let lines = pane::body_lines(&self.state, area.width, &Self::options(theme));
        for (i, line) in lines.iter().take(usize::from(area.height)).enumerate() {
            let y = area.y + u16::try_from(i).unwrap_or(u16::MAX);
            buf.set_line(area.x, y, line, area.width);
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        let step = pane::handle_key(self.state.clone(), key);
        self.state = step.state;
        if let Some(PaneAction::Cancel) = step.action {
            self.outcome = Some(PanelOutcome::Close);
        }
        Handled::Consumed
    }
}

impl Panel for FixturePanel {
    fn title(&self) -> String {
        "Fixture".into()
    }

    fn filter_text(&self) -> Option<String> {
        Some(self.state.filter.clone())
    }

    fn hint(&self) -> String {
        "↑↓ move · ←→ pane · esc close".into()
    }

    fn take_outcome(&mut self) -> Option<PanelOutcome> {
        self.outcome.take()
    }
}
