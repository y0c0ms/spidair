//! `/login` panel: the two-pane list of sign-in providers (Node's `openLogin` in `panels.ts`, over `login-list.ts`).
//! Enter on a provider row sends `/login <provider>` to the host and closes, so the host's login runs as it does for
//! a typed `/login <provider>`; llama-swap's row sends its setup flow the same way. Devin's row says why it cannot run
//! here, and the panel stays open.

use std::collections::VecDeque;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;

use super::login_list::{self, BaseProvider, LoginEntry, Method};
use super::pane::{self, PaneAction, PaneState, RenderOptions};
use super::{Panel, PanelOutcome};
use crate::app::AppCommand;
use crate::component::{Component, Handled};
use crate::theme::{Theme, Token};

/// Rows shown per pane before the list scrolls (Node's `MAX_ROWS`).
const MAX_ROWS: usize = 12;

/// The hint line at the bottom (the mock's). Ctrl+X logs the highlighted provider out through the host's `/logout`.
const HINT: &str = "↑↓ move · ←→ pane · enter choose · ctrl+x log out · esc close";

/// The column headings of the right pane: the label's, then the state column.
const HEAD: [&str; 2] = ["sign-in", "state"];

/// The `/login` panel: the base list of [`login_list`], the signed-in marker on each group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginPanel {
    state: PaneState<LoginEntry>,
    /// The labels of the signed-in entries, for the title's `stored:` line.
    signed_in: Vec<String>,
    /// What the panel wants done, in order (a Send is followed by its Close).
    outcomes: VecDeque<PanelOutcome>,
    /// A line shown under the box: why the last Enter did nothing. Cleared by the next key.
    notice: Option<String>,
}

impl LoginPanel {
    /// The panel with the cursor on the first provider. `signed_in` holds the labels of the signed-in entries.
    pub fn new(signed_in: &[String], external: &[String]) -> Self {
        let mut state = PaneState::new(login_list::groups(signed_in, external), "");
        state.header = HEAD.iter().map(|h| (*h).to_owned()).collect();
        Self {
            state,
            signed_in: signed_in.to_vec(),
            outcomes: VecDeque::new(),
            notice: None,
        }
    }

    /// The host's answer to a change of the logins (Ctrl+X): the marks follow it, the cursor stays.
    pub(crate) fn refresh(&mut self, signed_in: &[String], external: &[String]) {
        let mut state = Self::new(signed_in, external).state;
        state.filter.clone_from(&self.state.filter);
        (state.pane, state.group, state.row) = (self.state.pane, self.state.group, self.state.row);
        self.state = state;
        self.signed_in = signed_in.to_vec();
    }

    /// The pane state, for tests.
    pub fn state(&self) -> &PaneState<LoginEntry> {
        &self.state
    }

    /// The notice under the box, if any, for tests.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Runs a row's Enter: an external provider sends its login and closes; a base entry as [`Self::choose_base`].
    fn choose(&mut self, entry: &LoginEntry) {
        match entry {
            LoginEntry::Base(base) => self.choose_base(base),
            LoginEntry::External(name) => {
                self.outcomes
                    .push_back(PanelOutcome::Send(AppCommand::Login(name.clone())));
                self.outcomes.push_back(PanelOutcome::Close);
            }
        }
    }

    /// Runs a base entry's Enter: a provider sends its login and closes (llama-swap's setup flow too); the others say
    /// why they cannot run.
    fn choose_base(&mut self, entry: &BaseProvider) {
        match entry.method {
            Method::Unsupported => self.notice = Some(format!("{}: {}", entry.label, entry.note)),
            // llama-swap has no sign-in to store: its row runs the setup flow the host serves as `/login llama-swap`.
            Method::LlamaSwap => {
                self.outcomes.push_back(PanelOutcome::Send(AppCommand::Login(
                    login_list::LLAMA_SWAP_LOGIN.to_owned(),
                )));
                self.outcomes.push_back(PanelOutcome::Close);
            }
            Method::OAuth | Method::ApiKey | Method::Adc => match login_list::login_id(entry) {
                Some(provider) => {
                    self.outcomes
                        .push_back(PanelOutcome::Send(AppCommand::Login(provider.to_owned())));
                    self.outcomes.push_back(PanelOutcome::Close);
                }
                None => self.notice = Some(format!("{}: no sign-in is set for it", entry.label)),
            },
        }
    }

    /// Ctrl+X: the highlighted provider is logged out through the host's `/logout`, the panel stays open. Entries that
    /// keep no login (llama-swap, Devin) say so.
    fn log_out(&mut self) {
        let Some(entry) = pane::highlighted(&self.state).row.map(|r| r.value.clone()) else {
            return;
        };
        let entry = match entry {
            LoginEntry::Base(base) => base,
            LoginEntry::External(name) => {
                self.notice = Some(format!("{name} keeps its own sign-in: log out in the provider"));
                return;
            }
        };
        match login_list::login_id(entry) {
            Some(provider) => self
                .outcomes
                .push_back(PanelOutcome::Send(AppCommand::Logout(provider.to_owned()))),
            None => self.notice = Some(format!("{}: nothing is stored for it to log out of", entry.label)),
        }
    }

    fn options(theme: &Theme) -> RenderOptions {
        RenderOptions {
            max_rows: MAX_ROWS,
            highlight: theme.fg(Token::Accent),
            owner: theme.fg(Token::MdLink),
            border: theme.fg(Token::BorderAccent),
            muted: theme.fg(Token::Muted),
            no_counts: true,
        }
    }

    /// The body lines at `width`: the two-pane box and its footer, then the notice when there is one.
    fn lines(&self, width: u16, options: &RenderOptions) -> Vec<Line<'static>> {
        let mut lines = pane::body_lines(&self.state, width, options);
        if let Some(notice) = &self.notice {
            lines.push(Line::raw(format!("  {notice}")));
        }
        lines
    }
}

impl Component for LoginPanel {
    fn height(&mut self, width: u16) -> u16 {
        // Colours do not change the height.
        let plain = RenderOptions {
            max_rows: MAX_ROWS,
            ..RenderOptions::default()
        };
        u16::try_from(self.lines(width, &plain).len()).unwrap_or(u16::MAX)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let mut options = Self::options(theme);
        let notice = usize::from(self.notice.is_some());
        options.max_rows = pane::fit_rows(&self.state, area.width, area.height, notice);
        let lines = self.lines(area.width, &options);
        for (i, line) in lines.iter().take(usize::from(area.height)).enumerate() {
            let y = area.y + u16::try_from(i).unwrap_or(u16::MAX);
            buf.set_line(area.x, y, line, area.width);
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        self.notice = None;
        if key.code == KeyCode::Char('x') && key.modifiers == KeyModifiers::CONTROL {
            self.log_out();
            return Handled::Consumed;
        }
        let step = pane::handle_key(self.state.clone(), key);
        self.state = step.state;
        match step.action {
            Some(PaneAction::Cancel) => self.outcomes.push_back(PanelOutcome::Close),
            Some(PaneAction::Select { row, .. }) => self.choose(&row.value),
            // Favourites, the subagent default and reload mean nothing for the login list.
            Some(
                PaneAction::Favorite { .. } | PaneAction::SubagentToggle { .. } | PaneAction::Reload | PaneAction::Add,
            )
            | None => {}
        }
        Handled::Consumed
    }

    fn handle_paste(&mut self, text: &str) -> Handled {
        self.notice = None;
        self.state = pane::paste(self.state.clone(), text);
        Handled::Consumed
    }
}

impl Panel for LoginPanel {
    fn title(&self) -> String {
        "Log in".into()
    }

    fn hint(&self) -> String {
        HINT.into()
    }

    fn title_right(&self) -> String {
        if self.signed_in.is_empty() {
            "stored: none".into()
        } else {
            format!("stored: {}", self.signed_in.join(", "))
        }
    }

    fn filter_text(&self) -> Option<String> {
        Some(self.state.filter.clone())
    }

    fn take_outcome(&mut self) -> Option<PanelOutcome> {
        self.outcomes.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers};

    fn press(panel: &mut LoginPanel, code: KeyCode) {
        panel.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// Drains what the panel wants done.
    fn outcomes(panel: &mut LoginPanel) -> Vec<PanelOutcome> {
        std::iter::from_fn(|| panel.take_outcome()).collect()
    }

    /// The label of the highlighted group, and of its row.
    fn cursor(panel: &LoginPanel) -> (String, Option<String>) {
        let h = pane::highlighted(panel.state());
        (
            h.group.map(|g| g.group.label.clone()).unwrap_or_default(),
            h.row.map(|r| r.label.clone()),
        )
    }

    /// The index of the group with `label` in the table order.
    fn group_index(label: &str) -> usize {
        login_list::BASE
            .iter()
            .position(|e| e.label == label)
            .expect("in the table")
    }

    /// Moves the provider cursor down to `label` (the groups are unfiltered, so the table index is the row).
    fn move_to(panel: &mut LoginPanel, label: &str) {
        for _ in 0..group_index(label) {
            press(panel, KeyCode::Down);
        }
        assert_eq!(cursor(panel).0, label);
    }

    #[test]
    fn its_height_is_that_of_what_it_draws() {
        let mut panel = LoginPanel::new(&[], &[]);
        let drawn = panel.lines(80, &LoginPanel::options(&Theme::default())).len();
        assert!(drawn > 10, "{drawn}");
        assert_eq!(usize::from(panel.height(80)), drawn);
    }

    #[test]
    fn it_starts_on_the_first_provider_in_the_left_pane() {
        let panel = LoginPanel::new(&[], &[]);
        assert_eq!(panel.state().pane, pane::Pane::Left);
        assert_eq!(cursor(&panel).0, "Anthropic");
        assert_eq!(panel.title(), "Log in");
        assert_eq!(panel.title_right(), "stored: none");
        assert_eq!(panel.hint(), HINT);
    }

    #[test]
    fn up_and_down_move_the_provider_and_right_enters_its_rows() {
        let mut panel = LoginPanel::new(&[], &[]);
        press(&mut panel, KeyCode::Down);
        assert_eq!(cursor(&panel).0, "Anthropic API");
        press(&mut panel, KeyCode::Up);
        press(&mut panel, KeyCode::Up);
        assert_eq!(cursor(&panel).0, "Anthropic", "clamped at the top");
        press(&mut panel, KeyCode::Right);
        assert_eq!(panel.state().pane, pane::Pane::Right);
        assert_eq!(cursor(&panel).1.as_deref(), Some("Sign in with your account"));
        press(&mut panel, KeyCode::Left);
        assert_eq!(panel.state().pane, pane::Pane::Left);
        assert!(outcomes(&mut panel).is_empty(), "navigation sends nothing");
    }

    #[test]
    fn enter_on_a_provider_row_sends_its_login_and_closes() {
        let mut panel = LoginPanel::new(&[], &[]);
        move_to(&mut panel, "OpenAI");
        press(&mut panel, KeyCode::Right);
        press(&mut panel, KeyCode::Enter);
        assert_eq!(
            outcomes(&mut panel),
            vec![
                PanelOutcome::Send(AppCommand::Login("openai".into())),
                PanelOutcome::Close,
            ]
        );
    }

    #[test]
    fn the_anthropic_api_row_logs_in_as_main_s_anthropic_api_provider() {
        let mut panel = LoginPanel::new(&[], &[]);
        move_to(&mut panel, "Anthropic API");
        press(&mut panel, KeyCode::Right);
        press(&mut panel, KeyCode::Enter);
        assert_eq!(
            outcomes(&mut panel).first(),
            Some(&PanelOutcome::Send(AppCommand::Login("anthropic-api".into())))
        );
    }

    #[test]
    fn enter_on_the_subscription_sends_anthropic() {
        let mut panel = LoginPanel::new(&[], &[]);
        press(&mut panel, KeyCode::Right);
        press(&mut panel, KeyCode::Enter);
        assert_eq!(
            outcomes(&mut panel).first(),
            Some(&PanelOutcome::Send(AppCommand::Login("anthropic".into())))
        );
    }

    #[test]
    fn enter_on_an_unsupported_row_shows_its_note_and_stays_open() {
        let mut panel = LoginPanel::new(&[], &[]);
        move_to(&mut panel, "Devin");
        press(&mut panel, KeyCode::Right);
        press(&mut panel, KeyCode::Enter);
        assert!(outcomes(&mut panel).is_empty(), "no command and no close");
        let notice = panel.notice().expect("a notice");
        assert!(notice.starts_with("Devin: Devin's public API"), "{notice}");
        press(&mut panel, KeyCode::Char('x'));
        assert!(panel.notice().is_none(), "a key clears the notice");
    }

    #[test]
    fn enter_on_llama_swap_runs_its_setup_through_the_host() {
        let mut panel = LoginPanel::new(&[], &[]);
        move_to(&mut panel, "llama-swap (local)");
        press(&mut panel, KeyCode::Right);
        press(&mut panel, KeyCode::Enter);
        assert_eq!(
            outcomes(&mut panel),
            vec![
                PanelOutcome::Send(AppCommand::Login("llama-swap".into())),
                PanelOutcome::Close,
            ],
            "the host's /login llama-swap runs the setup flow"
        );
        assert!(panel.notice().is_none());
    }

    #[test]
    fn esc_closes_with_no_command() {
        let mut panel = LoginPanel::new(&[], &[]);
        press(&mut panel, KeyCode::Right);
        press(&mut panel, KeyCode::Esc);
        assert_eq!(outcomes(&mut panel), vec![PanelOutcome::Close]);
    }

    #[test]
    fn typing_filters_the_providers() {
        let mut panel = LoginPanel::new(&[], &[]);
        press(&mut panel, KeyCode::Char('o'));
        press(&mut panel, KeyCode::Char('p'));
        press(&mut panel, KeyCode::Char('e'));
        press(&mut panel, KeyCode::Char('n'));
        assert_eq!(panel.title(), "Log in");
        assert_eq!(panel.filter_text().as_deref(), Some("open"));
        assert_eq!(cursor(&panel).0, "OpenAI", "the first match is highlighted");
    }
}

#[cfg(test)]
mod log_out_tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn ctrl_x(panel: &mut LoginPanel) {
        panel.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    }

    #[test]
    fn ctrl_x_logs_the_highlighted_provider_out_and_stays_open() {
        let mut panel = LoginPanel::new(&["OpenAI".to_owned()], &[]);
        for _ in 0..2 {
            panel.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        ctrl_x(&mut panel);
        assert_eq!(
            panel.take_outcome(),
            Some(PanelOutcome::Send(AppCommand::Logout("openai".into())))
        );
        assert_eq!(panel.take_outcome(), None, "the panel stays open");
    }

    #[test]
    fn ctrl_x_on_an_entry_with_no_login_says_so() {
        let mut panel = LoginPanel::new(&[], &[]);
        for _ in 0..4 {
            panel.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        ctrl_x(&mut panel);
        assert_eq!(panel.take_outcome(), None);
        assert!(panel.notice().is_some_and(|n| n.starts_with("llama-swap")));
    }

    #[test]
    fn the_title_row_lists_the_stored_providers() {
        assert_eq!(LoginPanel::new(&[], &[]).title_right(), "stored: none");
        let panel = LoginPanel::new(&["Anthropic".to_owned(), "OpenAI".to_owned()], &[]);
        assert_eq!(panel.title_right(), "stored: Anthropic, OpenAI");
    }
}
