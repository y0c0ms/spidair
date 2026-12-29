//! `/model` panel (Node's `panels.ts`, `openModels`): the providers on the left, their models on the right, with a
//! filter typed over both. Enter switches to the highlighted model and closes; Alt+S stars it and the panel stays open,
//! regrouped with the Favourites group; Ctrl+D (or Alt+D) flips the highlighted model's subagent capability, and the
//! panel stays open too; Ctrl+R re-reads the sources; Esc closes. The groups come from [`rows`] (Node's `catalog.ts`).

mod rows;

use crossterm::event::KeyEvent;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::pane::{self, Group, PaneAction, PaneState};
use super::{Panel, PanelOutcome};
use crate::app::AppCommand;
use crate::commands::{CommandData, ModelInfo};
use crate::component::{Component, Handled};
use crate::theme::{Theme, Token};

/// Rows shown per pane before the list scrolls (Node's `MAX_ROWS`).
const MAX_ROWS: usize = 12;

/// The panel's key hint in chat mode.
const HINT: &str = "enter select · alt+s star · ctrl+d sub · ctrl+r refresh · ctrl+a provider · esc close";

/// The panel's key hint in subagent mode: the same keys, Enter setting the subagents' default model.
const HINT_SUBAGENT: &str = "enter default · alt+s star · ctrl+d sub · ctrl+r refresh · ctrl+a provider · esc close";

/// What the panel shows while a refresh is in flight.
const REFRESHING: &str = "refreshing…";

/// What the panel is picking for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    /// The chat's model: every model of the catalogue.
    #[default]
    Chat,
    /// A subagent's model: only the models its metadata marks subagent-capable (and, when the host names an agent,
    /// only the ones that agent's `subagentModels` allows). The left-out ones are counted under the list.
    Subagent,
}

/// The column headings of the right pane: the label's, then the columns of `rows::row`.
const HEAD: [&str; 4] = ["model", "context", "thinking", "$/Mtok in·out"];

/// The `/model` panel: the models of the host's data, grouped, with the favourites the panel has toggled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPanel {
    /// Every model of the catalogue; the mode decides which of them the panel offers.
    models: Vec<ModelInfo>,
    current: Option<ModelInfo>,
    thinking: Option<String>,
    favorites: Vec<String>,
    /// What the panel is picking for.
    mode: Mode,
    /// The models a subagent picker is narrowed to (an agent's `subagentModels`, `provider/id` or bare id). `None` is
    /// no list at all, which narrows nothing beyond the capability; `Some` of an empty list allows no model, as an
    /// agent's empty `subagentModels:` does — the narrowing is [`spidair_types::subagent_may_run`], the same rule the
    /// `subagent` tool reads.
    allowed: Option<Vec<String>>,
    /// How many models the subagent filter left out.
    hidden: usize,
    /// A refresh was asked for (Ctrl+R) and its answer has not arrived yet: the panel says `refreshing…`.
    refreshing: bool,
    /// The sources that failed in the last refresh, as `source: reason` (`openai: 401`), shown under the list.
    errors: Vec<String>,
    /// Which sources the catalogue came from (`models.dev: fetched now (...)`), shown above the errors.
    sources: Vec<String>,
    state: PaneState<ModelInfo>,
    outcome: Option<PanelOutcome>,
}

impl ModelPanel {
    /// The panel over the host's models, with `filter` typed already (`/model sonnet` opens it filtered).
    pub fn new(data: &CommandData, filter: &str) -> Self {
        Self::with_mode(data, filter, Mode::Chat)
    }

    /// The panel picking a subagent's model (`/model --subagent`, or Ctrl+D in the chat list): compatible models only.
    pub fn subagent(data: &CommandData, filter: &str) -> Self {
        Self::with_mode(data, filter, Mode::Subagent)
    }

    fn with_mode(data: &CommandData, filter: &str, mode: Mode) -> Self {
        let mut state = PaneState::new(Vec::new(), filter);
        state.header = HEAD.iter().map(|h| (*h).to_owned()).collect();
        let mut panel = Self {
            models: data.models.clone(),
            current: data.current_model.clone(),
            thinking: data.thinking.clone(),
            favorites: data.favorites.clone(),
            mode,
            allowed: None,
            hidden: 0,
            refreshing: false,
            errors: data.provider_errors.clone(),
            sources: data.model_sources.clone(),
            state,
            outcome: None,
        };
        panel.regroup();
        panel
    }

    /// Takes the answer to a refresh: the new catalogue and one error per source that failed. The cursor stays on the
    /// model it was on (`provider/id`) while that model is still listed, so a refresh never moves it under the operator.
    pub fn apply_refresh(&mut self, models: Vec<ModelInfo>, errors: Vec<String>) {
        self.apply_refresh_from(models, errors, Vec::new());
    }

    /// [`ModelPanel::apply_refresh`] with the sources that answered: `sources` is one line per source
    /// (`models.dev: fetched now (opencode-go 45, opencode 146)`), so the panel can tell "nothing is new" from "the
    /// fetch failed".
    pub fn apply_refresh_from(&mut self, models: Vec<ModelInfo>, errors: Vec<String>, sources: Vec<String>) {
        let keep = pane::highlighted(&self.state).row.map(|r| rows::key(&r.value));
        self.models = models;
        self.errors = errors;
        self.sources = sources;
        self.refreshing = false;
        self.reselect(keep);
    }

    /// True while a refresh is in flight (the panel shows `refreshing…`).
    pub fn refreshing(&self) -> bool {
        self.refreshing
    }

    /// The sources that failed in the last refresh.
    pub fn errors(&self) -> &[String] {
        &self.errors
    }

    /// Which sources the catalogue came from, one line each.
    pub fn sources(&self) -> &[String] {
        &self.sources
    }

    /// Narrows a subagent picker to `allowed` (`provider/id` or bare ids), as an agent's `subagentModels` gives them.
    /// `None` is no list (nothing narrowed beyond the capability); `Some(vec![])` allows no model, as the front matter
    /// does.
    #[must_use]
    pub fn with_allowed(mut self, allowed: Option<Vec<String>>) -> Self {
        self.allowed = allowed;
        self.regroup();
        self
    }

    /// What the panel is picking for.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// How many models the subagent filter left out.
    pub fn hidden(&self) -> usize {
        self.hidden
    }

    /// The models the current mode lists, in the panel's order and with the filter applied: the set the operator can
    /// pick from. A contract test compares it with the set the `subagent` tool accepts.
    pub fn listed(&self) -> Vec<&ModelInfo> {
        pane::visible_groups(&self.state)
            .iter()
            .flat_map(|group| group.rows.iter().map(|row| &row.value))
            .collect()
    }

    /// The models the current mode offers, and how many it leaves out.
    fn offered(&self) -> (Vec<ModelInfo>, usize) {
        match self.mode {
            Mode::Chat => (self.models.clone(), 0),
            Mode::Subagent => rows::offered(&self.models, self.allowed.as_deref()),
        }
    }

    /// Rebuilds the groups of the current mode, keeping the cursor on `keep` (a `provider/id` key) when it is still
    /// listed, else on the first row.
    fn reselect(&mut self, keep: Option<String>) {
        self.regroup();
        let Some(key) = keep else { return };
        for (group, g) in pane::visible_groups(&self.state).iter().enumerate() {
            if let Some(row) = g.rows.iter().position(|r| rows::key(&r.value) == key) {
                self.state.group = group;
                self.state.row = row;
                return;
            }
        }
    }

    /// The groups of the mode's models, and the count of the ones it left out.
    fn regroup(&mut self) {
        let (models, hidden) = self.offered();
        self.hidden = hidden;
        self.state.groups = rows::groups(&models, self.current.as_ref(), &self.favorites);
    }

    fn groups(&self) -> Vec<Group<ModelInfo>> {
        rows::groups(&self.offered().0, self.current.as_ref(), &self.favorites)
    }

    /// Alt+S on `model`: stars it or unstars it, regroups, and keeps the cursor on the same group and row.
    fn toggle_favorite(&mut self, model: &ModelInfo) {
        let key = rows::key(model);
        let favorite = !self.favorites.contains(&key);
        if favorite {
            self.favorites.push(key.clone());
        } else {
            self.favorites.retain(|f| *f != key);
        }
        let (group, row) = {
            let current = pane::highlighted(&self.state);
            (
                current.group.map(|g| g.group.label.clone()),
                current.row.map(|r| rows::key(&r.value)),
            )
        };
        let hidden = self.hidden;
        self.state.groups = self.groups();
        self.hidden = hidden;
        if let Some(label) = group {
            let position = pane::visible_groups(&self.state)
                .iter()
                .position(|g| g.group.label == label);
            if let Some(position) = position {
                self.state.group = position;
            }
        }
        if let Some(row_key) = row {
            let position = pane::highlighted(&self.state)
                .group
                .and_then(|g| g.rows.iter().position(|r| rows::key(&r.value) == row_key));
            if let Some(position) = position {
                self.state.row = position;
            }
        }
        self.hidden = if self.mode == Mode::Subagent { self.hidden } else { 0 };
        self.outcome = Some(PanelOutcome::Send(AppCommand::SetFavorite {
            provider: model.provider.clone(),
            model_id: model.id.clone(),
            favorite,
        }));
    }

    /// The lines the panel adds under its list: `refreshing…` while a refresh runs, which sources answered
    /// (`models.dev: cache from 2m ago (...)`), then one line per source that failed (`openai: 401`).
    fn status(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.refreshing {
            out.push(REFRESHING.to_owned());
        }
        out.extend(self.sources.iter().cloned());
        out.extend(self.errors.iter().cloned());
        out
    }

    /// Ctrl+D (or Alt+D) on `model`: puts its `[sub]` mark on or takes it off, keeps the panel open, and regroups so the
    /// subagent list follows at once. The host saves the flag in `models.json` (`modelOverrides.<id>.subagent`),
    /// notices once, and rebuilds the list it serves from that file, so reopening the panel shows the saved state;
    /// the marks in this list follow the flip at once.
    fn toggle_subagent(&mut self, model: &ModelInfo) {
        let key = rows::key(model);
        // On or off, nothing in between: marking writes `true`, unmarking takes the override away (the host removes
        // it), so an unmarked model reads as one nothing was said about.
        let subagent = model.subagent != Some(true);
        for m in &mut self.models {
            if rows::key(m) == key {
                m.subagent = subagent.then_some(true);
            }
        }
        self.reselect(Some(key));
        self.outcome = Some(PanelOutcome::Send(AppCommand::SetSubagentCapability {
            provider: model.provider.clone(),
            model_id: model.id.clone(),
            subagent,
        }));
    }

    /// The options of the body: the accent for the cursor, the link colour for the owner group, the accent border.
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

impl Component for ModelPanel {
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
        let mut options = Self::options(theme);
        // The panel's own status: `refreshing…` and the sources that failed. Its rows are kept free of the list, above
        // the highlighted model's footer (the body's last line).
        let status = self.status();
        options.max_rows = pane::fit_rows(&self.state, area.width, area.height, status.len());
        let mut lines = pane::body_lines(&self.state, area.width, &options);
        let footer = lines.len().saturating_sub(1);
        let styled = status.into_iter().map(|text| {
            let token = if text == REFRESHING {
                Token::Accent
            } else {
                Token::Muted
            };
            let line = ratatui::text::Line::styled(text, theme.fg(token));
            crate::text::truncate(&line, usize::from(area.width), "…")
        });
        lines.splice(footer..footer, styled);
        for (y, line) in (area.y..area.bottom()).zip(&lines) {
            buf.set_line(area.x, y, line, area.width);
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        let step = pane::handle_key(self.state.clone(), key);
        self.state = step.state;
        match step.action {
            Some(PaneAction::Select { row, .. }) => {
                let model = row.value;
                let (provider, model_id) = (model.provider, model.id);
                // A subagent's model is the subagents' default (it takes effect at the next session), never the chat's.
                self.outcome = Some(PanelOutcome::SendAndClose(match self.mode {
                    Mode::Chat => AppCommand::SetModel { provider, model_id },
                    Mode::Subagent => AppCommand::SetSubagentModel { provider, model_id },
                }));
            }
            Some(PaneAction::Favorite { row, .. }) => self.toggle_favorite(&row.value),
            Some(PaneAction::Cancel) => self.outcome = Some(PanelOutcome::Close),
            // Ctrl+R: re-read the sources off the UI thread; the answer comes back as `UiRequest::ModelsRefreshed`.
            Some(PaneAction::Reload) => {
                self.refreshing = true;
                self.outcome = Some(PanelOutcome::Send(AppCommand::RefreshModels));
            }
            // Ctrl+D (and Alt+D, for terminals that keep Ctrl+D): the highlighted model becomes (or stops being) one a
            // subagent may run on. The panel stays open and the subagent list follows the new capability at once.
            Some(PaneAction::SubagentToggle { row, .. }) => self.toggle_subagent(&row.value),
            // Ctrl+A: connect a provider. The panel closes and `/login` opens its panel, so a model that is missing
            // from the list is one key away.
            Some(PaneAction::Add) => self.outcome = Some(PanelOutcome::RunCommand("/login")),
            None => {}
        }
        Handled::Consumed
    }

    fn handle_paste(&mut self, text: &str) -> Handled {
        self.state = pane::paste(self.state.clone(), text);
        Handled::Consumed
    }
}

impl Panel for ModelPanel {
    fn title(&self) -> String {
        match self.mode {
            Mode::Chat => "Models".into(),
            Mode::Subagent => "Models · subagent".into(),
        }
    }

    fn hint(&self) -> String {
        match self.mode {
            Mode::Chat => HINT.into(),
            Mode::Subagent => HINT_SUBAGENT.into(),
        }
    }

    fn title_right(&self) -> String {
        let model = match &self.current {
            Some(m) => format!("current: {}/{}", m.provider, m.id),
            None => "current: none".into(),
        };
        match &self.thinking {
            Some(level) => format!("{model} · {level}"),
            None => model,
        }
    }

    fn filter_text(&self) -> Option<String> {
        Some(self.state.filter.clone())
    }

    fn filter_count(&self) -> Option<String> {
        let n: usize = pane::visible_groups(&self.state).iter().map(|g| g.rows.len()).sum();
        let matches = if n == 1 {
            "1 match".to_owned()
        } else {
            format!("{n} matches")
        };
        // The subagent filter says how many models it left out, and why, so a model that is gone is visibly gone.
        if self.hidden == 0 {
            return Some(matches);
        }
        let reason = if self.allowed.is_none() {
            "not subagent-capable"
        } else {
            "not subagent-capable or outside subagentModels"
        };
        Some(format!("{matches} · {} hidden ({reason})", self.hidden))
    }

    fn take_outcome(&mut self) -> Option<PanelOutcome> {
        self.outcome.take()
    }
}

#[cfg(test)]
mod tests {
    use super::super::pane::Pane;
    use super::*;
    use crossterm::event::KeyCode;

    #[test]
    fn the_filter_is_on_its_own_row_with_the_match_count() {
        let panel = ModelPanel::new(&CommandData::default(), "sonnet");
        assert_eq!(panel.title(), "Models");
        assert_eq!(panel.filter_text().as_deref(), Some("sonnet"));
        assert_eq!(panel.filter_count().as_deref(), Some("0 matches"));
        assert_eq!(panel.state.pane, Pane::Left);
        assert_eq!(panel.state.groups.len(), 0);
    }

    /// A model for the panel tests: `subagent: Some(true)` is the `[sub]` mark; `None` and `Some(false)` are unmarked.
    fn model(provider: &str, id: &str, subagent: Option<bool>) -> ModelInfo {
        ModelInfo {
            provider: provider.into(),
            id: id.into(),
            label: format!("{id} label"),
            subagent,
            ..ModelInfo::default()
        }
    }

    fn data() -> CommandData {
        CommandData {
            models: vec![
                model("anthropic", "claude-sonnet-4", Some(true)),
                model("openai", "gpt-4o", None),
                model("openai", "gpt-5", Some(true)),
            ],
            current_model: Some(model("anthropic", "claude-sonnet-4", Some(true))),
            ..CommandData::default()
        }
    }

    #[test]
    fn its_box_has_the_colours_of_the_theme() {
        let theme = Theme::default();
        let area = Rect::new(0, 0, 80, 20);
        let mut buf = Buffer::empty(area);
        ModelPanel::new(&data(), "").render(area, &mut buf, &theme);
        let corner = buf
            .content()
            .iter()
            .find(|cell| cell.symbol() == "╭")
            .map(|cell| cell.fg);
        assert_eq!(corner, Some(theme.color(Token::BorderAccent)));
    }

    /// The subagent list: only marked models, the rest counted under the list (`1 hidden`) and named in the title. A
    /// model nothing was said about is not listed: the mark is opt-in.
    #[test]
    fn the_subagent_mode_lists_only_capable_models() {
        let chat = ModelPanel::new(&data(), "");
        assert_eq!(chat.mode(), Mode::Chat);
        assert_eq!(chat.hidden(), 0, "the chat list is every model");
        assert_eq!(chat.filter_count().as_deref(), Some("3 matches"));

        let sub = ModelPanel::subagent(&data(), "");
        assert_eq!(sub.mode(), Mode::Subagent);
        assert_eq!(sub.title(), "Models · subagent");
        assert_eq!(sub.hint(), HINT_SUBAGENT);
        assert_eq!(
            sub.filter_count().as_deref(),
            Some("2 matches · 1 hidden (not subagent-capable)")
        );
        assert_eq!(sub.hidden(), 1, "gpt-4o is left out and counted");
        let listed: Vec<String> = sub
            .state
            .groups
            .iter()
            .flat_map(|g| g.rows.iter().map(|r| r.value.id.clone()))
            .collect();
        assert_eq!(listed, ["claude-sonnet-4", "gpt-5"]);
    }

    /// The ids the panel lists (the filter and the mode applied), and the labels (id plus its marks) as the operator
    /// sees them.
    fn listed(panel: &ModelPanel) -> (Vec<String>, Vec<String>) {
        let rows: Vec<&pane::Row<ModelInfo>> = pane::visible_groups(&panel.state)
            .iter()
            .flat_map(|g| g.rows.clone())
            .collect();
        (
            rows.iter().map(|r| r.value.id.clone()).collect(),
            rows.iter().map(|r| r.label.clone()).collect(),
        )
    }

    /// Ctrl+D flips the highlighted model's subagent capability, keeps the panel open (no select, no close), marks the
    /// rows, and sends the flag to the host — once. Alt+D does the same, for terminals that keep Ctrl+D.
    #[test]
    fn ctrl_d_and_alt_d_flip_the_capability_and_keep_the_panel_open() {
        for modifiers in [
            crossterm::event::KeyModifiers::CONTROL,
            crossterm::event::KeyModifiers::ALT,
        ] {
            let mut panel = ModelPanel::new(&data(), "gpt-4o");
            panel.state.pane = Pane::Right;
            assert_eq!(
                panel.handle_key(KeyEvent::new(KeyCode::Char('d'), modifiers)),
                Handled::Consumed
            );
            assert_eq!(panel.mode(), Mode::Chat, "the panel keeps the list it had");
            assert_eq!(
                panel.take_outcome(),
                Some(PanelOutcome::Send(AppCommand::SetSubagentCapability {
                    provider: "openai".into(),
                    model_id: "gpt-4o".into(),
                    subagent: true,
                })),
                "one command, and no close"
            );
            assert!(
                panel.take_outcome().is_none(),
                "the host is told once, not once per key repeat"
            );
            // The mark follows at once: gpt-4o is marked now.
            let (_, labels) = listed(&panel);
            assert_eq!(labels, ["gpt-4o [sub]"]);
            assert!(!panel.state.groups[0].rows[0].dim);
            assert_eq!(panel.filter_count().as_deref(), Some("1 match"), "the panel stays open");
        }
    }

    /// The mark is the operator's state: a marked model draws `[sub]`, an unmarked one draws nothing (never `no sub`,
    /// never dimmed), and the toggle moves a model from one to the other.
    #[test]
    fn a_marked_row_shows_sub_and_an_unmarked_one_shows_nothing() {
        let mut panel = ModelPanel::new(&data(), "openai");
        let rows: Vec<(String, bool, bool)> = panel
            .state
            .groups
            .iter()
            .filter(|g| g.label == "openai")
            .flat_map(|g| g.rows.iter())
            .map(|r| (r.label.clone(), r.dim, r.value.subagent_capable()))
            .collect();
        assert_eq!(
            rows,
            [
                ("gpt-4o".to_owned(), false, false),
                ("gpt-5 [sub]".to_owned(), false, true)
            ]
        );
        // Mark gpt-4o: `[sub]` appears, and the same key takes it off again.
        panel.state.pane = Pane::Right;
        panel.handle_key(KeyEvent::new(
            KeyCode::Char('d'),
            crossterm::event::KeyModifiers::CONTROL,
        ));
        let (_, labels) = listed(&panel);
        assert_eq!(labels, ["gpt-4o [sub]", "gpt-5 [sub]"]);
        panel.handle_key(KeyEvent::new(
            KeyCode::Char('d'),
            crossterm::event::KeyModifiers::CONTROL,
        ));
        assert_eq!(
            panel.take_outcome(),
            Some(PanelOutcome::Send(AppCommand::SetSubagentCapability {
                provider: "openai".into(),
                model_id: "gpt-4o".into(),
                subagent: false,
            }))
        );
        let (_, labels) = listed(&panel);
        assert_eq!(
            labels,
            ["gpt-4o", "gpt-5 [sub]"],
            "unmarked shows nothing, not `no sub`"
        );
        assert_eq!(panel.status(), [] as [String; 0], "no refresh, no source line");
    }

    /// In the subagent list the toggle changes the list at once: the model that stops being capable leaves it, and the
    /// count of the hidden ones follows.
    #[test]
    fn flipping_a_model_in_the_subagent_list_removes_or_adds_it_at_once() {
        let mut panel = ModelPanel::subagent(&data(), "");
        assert_eq!(
            panel.filter_count().as_deref(),
            Some("2 matches · 1 hidden (not subagent-capable)")
        );
        // gpt-5 is the openai group's one listed model (the second group): flipping it takes it out of the list.
        panel.state.pane = Pane::Right;
        panel.state.group = 1;
        panel.state.row = 0;
        panel.handle_key(KeyEvent::new(
            KeyCode::Char('d'),
            crossterm::event::KeyModifiers::CONTROL,
        ));
        let (ids, _) = listed(&panel);
        assert_eq!(ids, ["claude-sonnet-4"], "the incapable model left the list");
        assert_eq!(panel.hidden(), 2);
        assert_eq!(
            panel.filter_count().as_deref(),
            Some("1 match · 2 hidden (not subagent-capable)")
        );
    }

    /// Enter still sets the subagent default from the subagent list (Ctrl+D no longer switches lists or closes).
    #[test]
    fn enter_in_the_subagent_list_sets_the_subagent_default() {
        let mut panel = ModelPanel::subagent(&data(), "gpt-5");
        panel.state.pane = Pane::Right;
        panel.handle_key(KeyEvent::new(KeyCode::Enter, crossterm::event::KeyModifiers::NONE));
        assert_eq!(
            panel.take_outcome(),
            Some(PanelOutcome::SendAndClose(AppCommand::SetSubagentModel {
                provider: "openai".into(),
                model_id: "gpt-5".into(),
            }))
        );
    }

    /// A subagent list narrowed to an agent's `subagentModels` keeps the cursor on the model it had when it survives.
    #[test]
    fn an_agents_list_narrows_the_subagent_mode() {
        let panel = ModelPanel::subagent(&data(), "").with_allowed(Some(vec!["openai/gpt-5".to_owned()]));
        assert_eq!(
            panel.filter_count().as_deref(),
            Some("1 match · 2 hidden (not subagent-capable or outside subagentModels)")
        );
        assert_eq!(panel.hidden(), 2);
        let listed: Vec<String> = panel
            .state
            .groups
            .iter()
            .flat_map(|g| g.rows.iter().map(|r| r.value.id.clone()))
            .collect();
        assert_eq!(listed, ["gpt-5"]);
    }

    /// Ctrl+R asks the host to re-read the sources, and the panel says so until the answer lands.
    #[test]
    fn ctrl_r_asks_for_a_refresh_and_shows_the_marker() {
        let mut panel = ModelPanel::new(&data(), "");
        let ctrl_r = KeyEvent::new(KeyCode::Char('r'), crossterm::event::KeyModifiers::CONTROL);
        panel.handle_key(ctrl_r);
        assert!(panel.refreshing());
        assert_eq!(panel.status(), [REFRESHING]);
        assert_eq!(
            panel.take_outcome(),
            Some(PanelOutcome::Send(AppCommand::RefreshModels)),
            "the host runs the discovery off the UI thread"
        );
    }

    /// The answer replaces the list, clears the marker, keeps the cursor on the same model when it is still there, and
    /// names each source that failed.
    #[test]
    fn a_refresh_keeps_the_cursor_on_the_same_model() {
        // No filter: the other models stay listed, so the cursor can land elsewhere. gpt-5 is openai's second row.
        let mut panel = ModelPanel::new(&data(), "");
        panel.state.pane = Pane::Right;
        panel.state.group = 1;
        panel.state.row = 1;
        let before = pane::highlighted(&panel.state).row.map(|r| rows::key(&r.value));
        assert_eq!(before.as_deref(), Some("openai/gpt-5"));
        panel.handle_key(KeyEvent::new(
            KeyCode::Char('r'),
            crossterm::event::KeyModifiers::CONTROL,
        ));
        // The answer holds models that sort before gpt-5, so its row moves; a second source failed.
        panel.apply_refresh(
            vec![
                model("aaa", "other", None),
                model("openai", "a-first", None),
                model("openai", "gpt-4o", None),
                model("openai", "gpt-5", Some(true)),
            ],
            vec!["openai: 401".into()],
        );
        assert!(!panel.refreshing());
        assert_eq!(panel.status(), ["openai: 401"]);
        assert_eq!(panel.errors(), ["openai: 401"]);
        let after = pane::highlighted(&panel.state).row.map(|r| rows::key(&r.value));
        assert_eq!(after.as_deref(), Some("openai/gpt-5"), "the cursor stayed");
        // When the model is gone the cursor lands on a listed row instead of nowhere.
        panel.state.filter.clear();
        panel.apply_refresh(vec![model("zzz", "other", None)], Vec::new());
        assert_eq!(
            pane::highlighted(&panel.state)
                .row
                .map(|r| rows::key(&r.value))
                .as_deref(),
            Some("zzz/other")
        );
    }

    #[test]
    fn right_is_only_the_pane_with_rows() {
        let data = CommandData {
            models: vec![ModelInfo {
                provider: "p".into(),
                id: "m".into(),
                ..ModelInfo::default()
            }],
            ..CommandData::default()
        };
        let mut panel = ModelPanel::new(&data, "");
        assert_eq!(panel.state.groups.len(), 1);
        assert_eq!(panel.hint(), HINT);
        assert!(HINT.contains("ctrl+d"), "ctrl+d opens the subagent list");
        assert!(HINT.contains("ctrl+r refresh"), "the footer says ctrl+r refreshes");
        let right = KeyEvent::new(KeyCode::Right, crossterm::event::KeyModifiers::NONE);
        assert_eq!(panel.state.pane, Pane::Left);
        panel.handle_key(right);
        assert_eq!(panel.state.pane, Pane::Right, "the group has a row");
        let mut empty = ModelPanel::new(&CommandData::default(), "");
        empty.handle_key(right);
        assert_eq!(empty.state.pane, Pane::Left, "no row to go to");
        assert!(panel.take_outcome().is_none());
    }
}
