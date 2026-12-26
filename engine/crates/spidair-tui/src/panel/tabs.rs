//! The main area's views and the tab strip above them: the Agent transcript, the edit pane's files, a proposed plan and
//! a subagent run's transcript, one tab each.
//!
//! [`Tabs`] keeps which view is on ([`Current`]), the run tabs that were opened and the plan tab; the file tabs are the
//! edit pane's own open files ([`EditViews`]), in the order they were opened. [`Tabs::items`]
//! is that list as the strip and the collapsed rail draw it: the Agent first and never closable, then the files (each
//! with a `●` while its buffer is dirty), then the plan, then the runs. The plan's content is kept by the app.
//!
//! **The strip** is one row at the top of the main area, on a darker band (the theme's `tabStripBg`): `󱇪 Agent 󰈙 Cargo.toml ● 󰚩 run build ●`
//! (the spider, the page, the robot; the dot is a file's unsaved text or a run's state). The current view is a tab filled
//! with the main view's own background, so it joins the view below: its icon in the accent, its name bold, and its `×`
//! (a file or run tab; the Agent never closes). Every other tab is dimmed text on the band, one column apart. It appears
//! once a second main view has ever been opened in the session and then stays ([`Tabs::strip_shown`]), so it never jumps
//! in and out with the views. On a narrow screen the labels are cut first, then every tab drops to its icon, then the
//! trailing tabs are left out — never a panic, and the Agent's tab is the last to go.
//!
//! **The clicks** are [`Hit`]s, registered by the last [`Tabs::render`]: [`Hit::Select`] switches the view and
//! [`Hit::Close`] closes the tab. The app runs both, since closing a dirty file asks first.
//!
//! The icons follow the glyph set of the side panel's strip ([`IconMode`]): Nerd Font, unicode symbols or ASCII.

use std::collections::HashMap;

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use spidair_subagents::RunStatus;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::panel::edit::EditViews;
use crate::prompt_frame::icons::{IconMode, glyphs};
use crate::theme::{Theme, Token};

/// The Agent tab's label (it is always there, and it never closes).
pub const AGENT: &str = "Agent";
/// The plan tab's label.
pub const PLAN: &str = "Plan";
/// The column before a tab's icon: it is the one column between two tabs, and the current tab's fill starts with it.
const LEAD: u16 = 1;
/// The mark after a tab's name: a file's unsaved text, or a run's state (see [`dot_of`]), in the icon mode's bullet.
fn dot(mode: IconMode) -> String {
    format!(" {}", glyphs(mode).mark)
}
/// The close cross of the current file or run tab, pads included.
/// Drawn in the theme's text colour, bold: the dim colour made it hard to see (operator, 2026-12-18).
const CLOSE: &str = " ×";
/// The columns between a tab's icon and its label.
const GAP: u16 = 1;
/// Fewest columns a label is cut to: below it the tab drops to its icon alone (an `A…` says nothing).
const MIN_LABEL: u16 = 3;

/// Which main view is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Current {
    /// The Agent's transcript.
    Agent,
    /// The edit pane, on this file.
    File(std::path::PathBuf),
    /// The detail of the subagent run with this id (see [`RunTab`]).
    Run(String),
    /// The proposed plan (see [`PlanTab`]).
    Plan,
}

/// One main view as the strip draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    /// What the tab stands for: clicking it shows this view.
    pub view: Current,
    /// What the tab says (the Agent's name, the file's display path, `run <task label>`).
    pub label: String,
    /// A file whose buffer differs from the file on disk (it draws a `●`).
    pub dirty: bool,
    /// Whether the tab draws a `×` while it is the current one (the Agent's does not).
    pub closable: bool,
    /// A run's state, for the dot after its name (`None` for the Agent and the files).
    pub state: Option<RunStatus>,
}

impl Slot {
    /// Whether this tab is the one `current` names.
    #[must_use]
    pub fn is(&self, current: &Current) -> bool {
        &self.view == current
    }
}

/// A run's tab: the id the run panel's snapshot names it by, and the label it shows (the run's task label).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunTab {
    /// The run id ([`spidair_subagents::RunNode::id`]).
    pub id: String,
    /// The run's task label (`panel::label::task_label`), which the tab shows after `run`.
    pub label: String,
}

/// The text of a run's tab: `run <task label>`. Two tabs with the same task label also show the end of their run ids, so
/// each is told apart.
fn run_tab_label(run: &RunTab, shared: bool) -> String {
    if !shared {
        return format!("run {}", run.label);
    }
    let chars = run.id.chars().count();
    let suffix: String = run.id.chars().skip(chars.saturating_sub(4)).collect();
    format!("run {} · {suffix}", run.label)
}

/// The plan tab: open from a proposed plan until its `×` closes it. While the decision is pending it has no `×`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanTab {
    /// The decision is still waited for (the tab is not closable yet).
    pub pending: bool,
}

/// Where a click on the strip landed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// Show the tab at this index (0 is the Agent).
    Select(usize),
    /// Close the tab at this index (0 never closes).
    Close(usize),
}

/// The main area's views: which one is on, the run tabs, and the strip's click rectangles. See the [module docs](self).
pub struct Tabs {
    /// The run tabs, in the order they were opened.
    runs: Vec<RunTab>,
    /// The last state of each run the app was told of (see [`Tabs::set_run_state`]), tab or not.
    run_states: HashMap<String, RunStatus>,
    /// The plan tab, when a plan has been proposed and its tab is not closed.
    plan: Option<PlanTab>,
    /// The view on show.
    current: Current,
    /// A second main view has been opened in this session: the strip shows from then on.
    multi: bool,
    /// The click rectangles of the last [`Tabs::render`], in screen coordinates.
    hits: Vec<(Rect, Hit)>,
}

impl Tabs {
    /// The Agent alone, and no strip.
    pub fn new() -> Self {
        Self {
            runs: Vec::new(),
            run_states: HashMap::new(),
            plan: None,
            current: Current::Agent,
            multi: false,
            hits: Vec::new(),
        }
    }

    /// The view on show.
    #[must_use]
    pub fn current(&self) -> &Current {
        &self.current
    }

    /// Sets the view on show. A second one notes that the strip shows from now on.
    pub fn set_current(&mut self, view: Current) {
        self.multi |= view != Current::Agent;
        self.current = view;
    }

    /// Whether the view on show is the Agent's transcript.
    #[must_use]
    pub fn is_agent(&self) -> bool {
        self.current == Current::Agent
    }

    /// Whether the strip shows: once a second main view has ever been opened in this session (and then always, so it
    /// does not jump in and out with the views).
    #[must_use]
    pub fn strip_shown(&self) -> bool {
        self.multi
    }

    /// Whether a second main view has ever been opened in this session.
    #[must_use]
    pub fn multi(&self) -> bool {
        self.multi
    }

    /// The runs with a tab.
    #[must_use]
    pub fn runs(&self) -> &[RunTab] {
        &self.runs
    }

    /// Opens a run's transcript tab (a run keeps one tab whatever it is asked twice).
    pub fn open_run(&mut self, id: String, label: String) {
        if !self.runs.iter().any(|run| run.id == id) {
            self.runs.push(RunTab { id: id.clone(), label });
        }
        self.set_current(Current::Run(id));
    }

    /// Drops the run's tab.
    pub fn close_run(&mut self, id: &str) {
        self.runs.retain(|run| run.id != id);
    }

    /// Opens the plan tab, or sets its pending state again (a revised plan), without showing it.
    pub fn set_plan(&mut self, pending: bool) {
        self.plan = Some(PlanTab { pending });
    }

    /// Drops the plan tab.
    pub fn close_plan(&mut self) {
        self.plan = None;
    }

    /// Records a run's state, for the dot on its tab (a tab opened later shows it too).
    pub fn set_run_state(&mut self, id: &str, state: RunStatus) {
        self.run_states.insert(id.to_owned(), state);
    }

    /// The main views as the strip and the rail draw them: the Agent, the open files, the runs.
    #[must_use]
    pub fn items(&self, edit: &EditViews) -> Vec<Slot> {
        let mut slots = Vec::with_capacity(2 + edit.count() + self.runs.len());
        slots.push(Slot {
            view: Current::Agent,
            label: AGENT.to_owned(),
            dirty: false,
            closable: false,
            state: None,
        });
        for path in edit.paths() {
            slots.push(Slot {
                view: Current::File(path.to_path_buf()),
                label: edit.display_path(path),
                dirty: edit.is_dirty(path),
                closable: true,
                state: None,
            });
        }
        if let Some(plan) = self.plan {
            slots.push(Slot {
                view: Current::Plan,
                label: PLAN.to_owned(),
                dirty: false,
                closable: !plan.pending,
                state: None,
            });
        }
        for run in &self.runs {
            let shared = self.runs.iter().filter(|other| other.label == run.label).count() > 1;
            slots.push(Slot {
                view: Current::Run(run.id.clone()),
                label: run_tab_label(run, shared),
                dirty: false,
                closable: true,
                state: self.run_states.get(&run.id).copied(),
            });
        }
        slots
    }

    /// The index in [`Tabs::items`] of the view on show (0, the Agent, when the file's tab is gone).
    #[must_use]
    pub fn current_index(&self, slots: &[Slot]) -> usize {
        slots.iter().position(|slot| slot.is(&self.current)).unwrap_or(0)
    }

    /// The view after the one on show, wrapping at both ends: what the cycle key shows.
    #[must_use]
    pub fn next(&self, edit: &EditViews) -> Current {
        let slots = self.items(edit);
        let at = self.current_index(&slots);
        slots
            .get((at + 1) % slots.len().max(1))
            .map_or(Current::Agent, |slot| slot.view.clone())
    }

    /// The view a `×` on the tab at `index` leaves on show: the tab before it, else the one after it, else the Agent.
    #[must_use]
    pub fn neighbour(&self, slots: &[Slot], index: usize) -> Current {
        if let Some(slot) = index.checked_sub(1).and_then(|i| slots.get(i)) {
            return slot.view.clone();
        }
        slots.get(index + 1).map_or(Current::Agent, |slot| slot.view.clone())
    }

    /// The tab a click at `pos` hit, from the last render.
    #[must_use]
    pub fn hit(&self, pos: Position) -> Option<Hit> {
        self.hits
            .iter()
            .find(|(rect, _)| rect.contains(pos))
            .map(|&(_, hit)| hit)
    }

    /// The strip's click rectangles (tests and the app's assertions).
    #[must_use]
    pub fn hits(&self) -> &[(Rect, Hit)] {
        &self.hits
    }

    /// Forgets the last render's rectangles (the strip is not drawn this frame).
    pub fn clear_hits(&mut self) {
        self.hits.clear();
    }

    /// Draws the strip into the one-row `area` and records its clicks. Nothing is drawn (and no click is recorded) on
    /// a row with no width. The whole row is the band; the tabs sit on it.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, mode: IconMode, edit: &EditViews) {
        self.hits.clear();
        if area.width == 0 || area.height == 0 {
            return;
        }
        buf.set_style(area, theme.bg(Token::TabStripBg));
        let slots = self.items(edit);
        let current = self.current_index(&slots);
        let layout = Layout::fit(&slots, area.width, mode, current);
        let mut x = area.x;
        for (i, slot) in layout.kept.iter().enumerate() {
            x = self.draw_slot(area, buf, theme, x, i, slot, &layout);
        }
    }

    /// Draws one tab at `x` (its icon, its label, its state's dot and, when it is the current one, its `×`) and records
    /// its clicks; returns the column after it. The current tab is filled with the main view's background, so it joins
    /// the view below; the others are dimmed text on the band.
    #[expect(
        clippy::too_many_arguments,
        reason = "one tab's frame: the row, its place, its text and the strip's layout"
    )]
    fn draw_slot(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        theme: &Theme,
        x: u16,
        index: usize,
        slot: &Slot,
        layout: &Layout,
    ) -> u16 {
        let selected = layout.selected(index);
        let place = layout.places.get(index).copied().unwrap_or(index);
        let chip = Rect::new(x, area.y, layout.width(index), 1);
        if selected {
            buf.set_style(chip, Style::new().bg(Color::Reset));
        }
        let (icon_style, label_style) = if selected {
            (
                theme.fg(Token::Accent),
                theme.fg(Token::Text).add_modifier(Modifier::BOLD),
            )
        } else {
            (theme.fg(Token::Muted), theme.fg(Token::Muted))
        };
        let mut x = x.saturating_add(LEAD);
        let icon = glyph(&slot.view, layout.mode);
        buf.set_stringn(x, area.y, icon, usize::from(area.width), icon_style);
        x = x.saturating_add(cols(icon)).saturating_add(GAP);
        let label = layout.label(index);
        buf.set_stringn(x, area.y, &label, usize::from(cols(&label)), label_style);
        x = x.saturating_add(cols(&label));
        if let Some(token) = dot_of(slot) {
            let dot = dot(layout.mode);
            buf.set_stringn(x, area.y, &dot, usize::from(area.width), theme.fg(token));
            x = x.saturating_add(cols(&dot));
        }
        if selected && slot.closable {
            let close = Rect::new(x, area.y, cols(CLOSE).min(area.right().saturating_sub(x)), 1);
            buf.set_stringn(
                close.x,
                close.y,
                CLOSE,
                usize::from(close.width),
                theme.fg(Token::Text).add_modifier(Modifier::BOLD),
            );
            if close.width > 0 {
                self.hits.push((close, Hit::Close(place)));
                x = x.saturating_add(close.width);
            }
        }
        self.hits.push((chip, Hit::Select(place)));
        x
    }
}

impl Default for Tabs {
    fn default() -> Self {
        Self::new()
    }
}

/// The strip as it fits `width` columns: which tabs are drawn, and how much of each label.
struct Layout {
    /// The tabs that fit, in order (never fewer than the one on show when the row has any width).
    kept: Vec<Slot>,
    /// The place of each kept tab in the whole strip: what a click on it names.
    places: Vec<usize>,
    /// The columns of each kept tab's label (0 when only the icon is drawn).
    labels: Vec<u16>,
    /// The glyph set the widths are counted in.
    mode: IconMode,
    /// The index in `kept` of the tab on show: its `×` takes columns, the others do not.
    current: usize,
}

impl Layout {
    /// Lays the slots out in `width` columns: every label whole, else the widest labels cut until they fit, else
    /// icons only, else the trailing tabs are left out. The tab on show stays, and the Agent's is the last of the others to go.
    fn fit(slots: &[Slot], width: u16, mode: IconMode, mut current: usize) -> Self {
        let mut kept: Vec<Slot> = slots.to_vec();
        let mut places: Vec<usize> = (0..slots.len()).collect();
        let mut labels: Vec<u16> = slots.iter().map(|slot| cols(&slot.label)).collect();
        while !kept.is_empty() && total(&kept, &labels, mode, current) > width {
            // The widest label gives one column (it is what a narrow strip loses first).
            let Some(widest) = (0..kept.len()).filter(|&i| labels[i] > 0).max_by_key(|&i| labels[i]) else {
                break;
            };
            labels[widest] -= 1;
        }
        // A label cut too short to say anything goes: the tab reads as its icon. A short name that is whole stays.
        for (label, slot) in labels.iter_mut().zip(slots) {
            if *label < MIN_LABEL && *label < cols(&slot.label) {
                *label = 0;
            }
        }
        // Icons only is still too wide: the trailing tabs are left out.
        while kept.len() > 1 && total(&kept, &labels, mode, current) > width {
            let last = kept.len() - 1;
            let gone = if last == current {
                current -= 1;
                last - 1
            } else {
                last
            };
            kept.remove(gone);
            labels.remove(gone);
            places.remove(gone);
        }
        Self {
            kept,
            places,
            labels,
            mode,
            current,
        }
    }

    /// Whether the tab at `index` is the one on show.
    fn selected(&self, index: usize) -> bool {
        index == self.current
    }

    /// The columns of the tab at `index`.
    fn width(&self, index: usize) -> u16 {
        let Some(slot) = self.kept.get(index) else {
            return 0;
        };
        let label = self.labels.get(index).copied().unwrap_or(0);
        tab_width(slot, label, self.mode, self.selected(index))
    }

    /// The label as drawn: cut with an `…` when the layout gave it less than its whole text.
    fn label(&self, index: usize) -> String {
        let Some(slot) = self.kept.get(index) else {
            return String::new();
        };
        let room = usize::from(self.labels.get(index).copied().unwrap_or(0));
        cut(&slot.label, room)
    }
}

/// The mark after a tab's name, and its colour: a file's unsaved text (warning), or a run's state: running (warning),
/// done (success), failed (error). A run queued, waiting, interrupted or stopped has no mark.
fn dot_of(slot: &Slot) -> Option<Token> {
    if slot.dirty {
        return Some(Token::Warning);
    }
    match slot.state? {
        RunStatus::Running => Some(Token::Warning),
        RunStatus::Done => Some(Token::Success),
        RunStatus::Failed => Some(Token::Error),
        RunStatus::Queued | RunStatus::Waiting | RunStatus::Interrupted | RunStatus::Stopped => None,
    }
}

/// The columns of the tab `slot` when its label takes `label` columns: the lead column, the icon, the gap, the label,
/// the dot of a dirty file or a run's state, and the `×` when the tab is `selected` and closable.
fn tab_width(slot: &Slot, label: u16, mode: IconMode, selected: bool) -> u16 {
    let icon = cols(glyph(&slot.view, mode));
    let mut width = LEAD.saturating_add(icon).saturating_add(GAP).saturating_add(label);
    if dot_of(slot).is_some() {
        width = width.saturating_add(cols(&dot(mode)));
    }
    if selected && slot.closable {
        width = width.saturating_add(cols(CLOSE));
    }
    width
}

/// The columns of `kept` when tab `i` has `labels[i]` columns of label; the tabs sit side by side (each has its lead
/// column), so there are no separators.
fn total(kept: &[Slot], labels: &[u16], mode: IconMode, current: usize) -> u16 {
    kept.iter().enumerate().fold(0, |sum, (i, slot)| {
        sum.saturating_add(tab_width(slot, labels.get(i).copied().unwrap_or(0), mode, i == current))
    })
}

/// The glyph of a main view's tab in `mode`: the Agent shows a spider, a run the robot, a file a filled page, the plan an
/// outlined page with lines (nerd). Unicode and ascii draw the view's initial instead: the symbols are not in the console
/// fonts. The ascii spider is `*` and the run's `@`, as before.
#[must_use]
pub fn glyph(view: &Current, mode: IconMode) -> &'static str {
    match (view, mode) {
        (Current::File(_), IconMode::Nerd) => "\u{F0219}", // nf-md-file_document
        (Current::File(_), IconMode::Unicode | IconMode::Ascii) => "F",
        (Current::Agent, IconMode::Nerd) => "\u{F11EA}", // nf-md-spider
        (Current::Agent, IconMode::Unicode) => "A",
        (Current::Agent, IconMode::Ascii) => "*",
        (Current::Plan, IconMode::Nerd) => "\u{F09EE}", // nf-md-file_document_outline
        (Current::Plan, IconMode::Unicode | IconMode::Ascii) => "P",
        (_, IconMode::Nerd) => "\u{F06A9}", // nf-md-robot (the run tabs')
        (_, IconMode::Unicode) => "R",
        (_, IconMode::Ascii) => "@",
    }
}

/// `s` cut to at most `max` columns with a trailing `…` when it had to be cut.
fn cut(s: &str, max: usize) -> String {
    if UnicodeWidthStr::width(s) <= max {
        return s.to_owned();
    }
    match max {
        0 => String::new(),
        1 => "…".to_owned(),
        _ => {
            let mut used = 0;
            let mut out = String::new();
            for grapheme in s.graphemes(true) {
                let width = UnicodeWidthStr::width(grapheme);
                if used + width > max - 1 {
                    break;
                }
                used += width;
                out.push_str(grapheme);
            }
            out.push('…');
            out
        }
    }
}

/// Display width of `s` in terminal columns, as a `u16`.
fn cols(s: &str) -> u16 {
    u16::try_from(UnicodeWidthStr::width(s)).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::panel::edit::EditViews;

    /// A folder with `names` written in it, and the edit view holding the first `open` of them (its repository is the
    /// folder, so the tabs read `a.txt` and not the machine's absolute path).
    fn views(names: &[&str], open: &[&str]) -> (tempfile::TempDir, EditViews) {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in names {
            let path = dir.path().join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("parent");
            }
            fs::write(path, "one\n").expect("write");
        }
        let mut edit = EditViews::new();
        edit.set_repo(dir.path().to_path_buf());
        for name in open {
            edit.open(dir.path().join(name), None);
        }
        (dir, edit)
    }

    /// The strip of `tabs` over `edit`, as text: one row, `width` columns.
    fn strip(tabs: &mut Tabs, edit: &EditViews, width: u16, mode: IconMode) -> String {
        let area = Rect::new(0, 0, width, 1);
        let mut buf = Buffer::empty(area);
        tabs.render(area, &mut buf, &Theme::default(), mode, edit);
        (0..width).map(|x| buf[(x, 0)].symbol()).collect()
    }

    /// Gives the file on show unsaved text, the way typing does: the read lands, `i` enters Edit, a character arrives.
    fn make_dirty(edit: &mut EditViews) {
        edit.begin_edit();
        let start = std::time::Instant::now();
        while !edit.on_paste("!") {
            edit.tick(std::time::Instant::now());
            assert!(
                start.elapsed() < std::time::Duration::from_secs(20),
                "the file was never read"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(edit.dirty(), "the buffer holds unsaved text");
    }

    #[test]
    fn runs_of_one_task_label_are_told_apart_by_the_end_of_their_ids() {
        let (_dir, edit) = views(&[], &[]);
        let mut tabs = Tabs::new();
        tabs.open_run("run-0a1b2c3d".into(), "review".into());
        tabs.open_run("run-9e8f7a6b".into(), "review".into());
        tabs.open_run("run-1".into(), "design".into());
        let labels: Vec<String> = tabs.items(&edit).into_iter().map(|slot| slot.label).collect();
        assert_eq!(
            labels,
            ["Agent", "run review · 2c3d", "run review · 7a6b", "run design"]
        );
    }

    #[test]
    fn the_items_are_the_agent_the_files_and_the_runs_in_that_order() {
        let (dir, mut edit) = views(&["a.txt", "b.txt"], &["a.txt", "b.txt"]);
        let mut tabs = Tabs::new();
        tabs.open_run("run-1".into(), "design".into());
        let slots = tabs.items(&edit);
        let labels: Vec<&str> = slots.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["Agent", "a.txt", "b.txt", "run design"]);
        assert!(!slots[0].closable, "the Agent's tab never closes");
        assert!(slots[1].closable && slots[3].closable);
        assert_eq!(tabs.current_index(&slots), 3, "the run was the last one opened");

        // A dirty buffer marks its file's tab and only that one.
        edit.show(&dir.path().join("a.txt"));
        make_dirty(&mut edit);
        let _ = dir;
        let slots = tabs.items(&edit);
        assert!(slots[1].dirty, "{:?}", slots[1]);
        assert!(!slots[2].dirty);
    }

    #[test]
    fn a_second_view_makes_the_strip_stay() {
        let mut tabs = Tabs::new();
        assert!(!tabs.strip_shown(), "the Agent alone has no strip");
        tabs.set_current(Current::Agent);
        assert!(!tabs.strip_shown());
        let (dir, edit) = views(&["a.txt"], &["a.txt"]);
        tabs.set_current(Current::File(dir.path().join("a.txt")));
        assert!(tabs.strip_shown());
        // Closing it again leaves the strip up: it does not jump in and out with the views.
        tabs.set_current(Current::Agent);
        assert!(tabs.strip_shown());
        let _ = edit;
    }

    #[test]
    fn the_cycle_key_walks_the_tabs_and_wraps() {
        let (dir, edit) = views(&["a.txt", "b.txt"], &["a.txt"]);
        let mut tabs = Tabs::new();
        assert_eq!(
            tabs.next(&EditViews::new()),
            Current::Agent,
            "the Agent alone: still the Agent"
        );
        tabs.open_run("run-1".into(), "design".into());
        tabs.set_current(Current::Agent);
        assert_eq!(tabs.next(&edit), Current::File(dir.path().join("a.txt")));
        tabs.set_current(Current::File(dir.path().join("a.txt")));
        assert_eq!(tabs.next(&edit), Current::Run("run-1".into()));
        tabs.set_current(Current::Run("run-1".into()));
        assert_eq!(tabs.next(&edit), Current::Agent, "it wraps");
    }

    #[test]
    fn closing_leaves_the_tab_before_it_on_show_and_never_the_agent() {
        let (dir, edit) = views(&["a.txt", "b.txt"], &["a.txt", "b.txt"]);
        let mut tabs = Tabs::new();
        tabs.set_current(Current::File(dir.path().join("b.txt")));
        let slots = tabs.items(&edit);
        assert_eq!(
            tabs.neighbour(&slots, 2),
            Current::File(dir.path().join("a.txt")),
            "the tab before"
        );
        assert_eq!(
            tabs.neighbour(&slots, 1),
            Current::Agent,
            "the Agent before the first file"
        );
        assert_eq!(tabs.neighbour(&slots, 0), Current::File(dir.path().join("a.txt")));
    }

    #[test]
    fn a_click_on_a_tab_selects_it_and_a_click_on_its_cross_closes_it() {
        let (dir, edit) = views(&["a.txt"], &["a.txt"]);
        let mut tabs = Tabs::new();
        tabs.set_current(Current::File(dir.path().join("a.txt")));
        let row = strip(&mut tabs, &edit, 40, IconMode::Unicode);
        assert!(row.starts_with(" A Agent F a.txt"), "{row:?}");
        assert!(row.contains("a.txt ×"), "{row:?}");
        let hits = tabs.hits().to_vec();
        assert!(hits.contains(&(Rect::new(0, 0, 8, 1), Hit::Select(0))), "{hits:?}");
        let close = hits
            .iter()
            .find(|(_, hit)| *hit == Hit::Close(1))
            .expect("the cross has a rectangle");
        assert_eq!(tabs.hit(Position::new(close.0.x + 1, 0)), Some(Hit::Close(1)));
        assert_eq!(tabs.hit(Position::new(0, 0)), Some(Hit::Select(0)));
        assert_eq!(tabs.hit(Position::new(39, 0)), None, "past the last tab");
    }

    #[test]
    fn the_cross_is_drawn_in_the_text_colour_bold_not_dim() {
        let (dir, edit) = views(&["a.txt"], &["a.txt"]);
        let mut tabs = Tabs::new();
        tabs.set_current(Current::File(dir.path().join("a.txt")));
        let area = Rect::new(0, 0, 40, 1);
        let mut buf = Buffer::empty(area);
        let theme = Theme::default();
        tabs.render(area, &mut buf, &theme, IconMode::Unicode, &edit);
        let x = (0..40)
            .find(|&x| buf[(x, 0)].symbol() == "×")
            .expect("the cross is drawn");
        let cell = &buf[(x, 0)];
        assert_eq!(
            cell.fg,
            theme.fg(Token::Text).fg.unwrap_or(Color::Reset),
            "the cross uses the text colour"
        );
        assert!(cell.modifier.contains(Modifier::BOLD), "the cross is bold");
    }

    #[test]
    fn the_agent_alone_draws_its_tab_and_no_cross() {
        let (_dir, edit) = views(&[], &[]);
        let mut tabs = Tabs::new();
        let row = strip(&mut tabs, &edit, 30, IconMode::Unicode);
        assert!(row.starts_with(" A Agent"), "{row:?}");
        assert!(!row.contains('×'), "{row:?}");
    }

    /// The Agent's tab is a spider in every mode; the run tabs keep the robot (the side panel's Agents icon is unchanged).
    #[test]
    fn the_agent_tab_is_a_spider_and_the_run_tabs_keep_the_robot() {
        let run = Current::Run("run-1".into());
        assert_eq!(glyph(&Current::Agent, IconMode::Nerd), "\u{F11EA}");
        assert_eq!(glyph(&Current::Agent, IconMode::Unicode), "A");
        assert_eq!(glyph(&Current::Agent, IconMode::Ascii), "*");
        assert_eq!(glyph(&run, IconMode::Nerd), "\u{F06A9}");
        assert_eq!(glyph(&run, IconMode::Unicode), "R");
        assert_eq!(glyph(&run, IconMode::Ascii), "@");
        for mode in [IconMode::Nerd, IconMode::Unicode] {
            assert_eq!(glyph(&Current::Agent, mode).width(), 1, "{mode:?} is one cell");
        }
    }

    /// The strip as drawn: the spider on the Agent's tab and the robot on a run's, in the Nerd set.
    #[test]
    fn the_strip_draws_the_spider_on_the_agent_tab_and_the_robot_on_a_run() {
        let (_dir, edit) = views(&[], &[]);
        let mut tabs = Tabs::new();
        tabs.open_run("run-1".into(), "design".into());
        let row = strip(&mut tabs, &edit, 60, IconMode::Nerd);
        assert!(row.starts_with(" \u{F11EA} Agent \u{F06A9} run design"), "{row:?}");
    }

    #[test]
    fn the_strip_snapshot_at_every_width_and_view_count() {
        let (dir, mut edit) = views(&["Cargo.toml", "src/main.rs", "b.txt"], &["Cargo.toml"]);
        let mut tabs = Tabs::new();
        let one = strip(&mut tabs, &edit, 60, IconMode::Nerd);

        tabs.set_current(Current::File(dir.path().join("Cargo.toml")));
        edit.open(dir.path().join("src/main.rs"), None);
        let two = strip(&mut tabs, &edit, 60, IconMode::Nerd);

        // A dirty file and a run's tab: three views, the file marked.
        make_dirty(&mut edit);
        tabs.open_run("run-1".into(), "design".into());
        let three = strip(&mut tabs, &edit, 120, IconMode::Nerd);
        let wide = format!("{one}\n--\n{two}\n--\n{three}");

        let medium = strip(&mut tabs, &edit, 60, IconMode::Unicode);
        let narrow = strip(&mut tabs, &edit, 30, IconMode::Unicode);
        let tiny = strip(&mut tabs, &edit, 12, IconMode::Ascii);
        insta::assert_snapshot!("strip", format!("{wide}\n--\n{medium}\n--\n{narrow}\n--\n{tiny}"));
    }

    #[test]
    fn a_narrow_strip_cuts_the_labels_then_drops_to_icons_and_never_panics() {
        let (dir, edit) = views(&["Cargo.toml"], &["Cargo.toml"]);
        let mut tabs = Tabs::new();
        tabs.set_current(Current::File(dir.path().join("Cargo.toml")));
        tabs.open_run("run-1".into(), "a-very-long-agent-name".into());

        let at = |tabs: &mut Tabs, edit: &EditViews, width: u16| strip(tabs, edit, width, IconMode::Unicode);
        // Wide enough: both labels whole.
        assert!(at(&mut tabs, &edit, 80).contains("a-very-long-agent-name"));
        // Narrower: the labels are cut with an `…`, and a cut label still starts where the tab does.
        let cut = at(&mut tabs, &edit, 40);
        assert!(cut.contains('…'), "{cut:?}");
        assert!(cut.contains("A Agent"), "{cut:?}");
        // Very narrow: icons only.
        let icons = at(&mut tabs, &edit, 10);
        assert!(!icons.contains("Agent"), "{icons:?}");
        assert!(icons.starts_with(" A"), "{icons:?}");
        // No width at all, and no height either: nothing is drawn and nothing panics.
        assert_eq!(at(&mut tabs, &edit, 0), "");
        let area = Rect::new(0, 0, 20, 0);
        let mut buf = Buffer::empty(area);
        tabs.render(area, &mut buf, &Theme::default(), IconMode::Unicode, &edit);
        assert_eq!(tabs.hits().len(), 0);
        for width in 1..40u16 {
            let _ = at(&mut tabs, &edit, width);
        }
    }

    #[test]
    fn the_glyphs_follow_the_icon_mode() {
        let file = Current::File(std::path::PathBuf::from("a.txt"));
        assert_eq!(glyph(&Current::Agent, IconMode::Nerd), "\u{F11EA}");
        assert_eq!(glyph(&Current::Run("r".into()), IconMode::Nerd), "\u{F06A9}");
        assert_eq!(glyph(&file, IconMode::Nerd), "\u{F0219}");
        assert_eq!(glyph(&Current::Plan, IconMode::Nerd), "\u{F09EE}");
        assert_eq!(glyph(&file, IconMode::Unicode), "F");
        assert_eq!(glyph(&Current::Agent, IconMode::Ascii), "*");
        assert!(glyph(&file, IconMode::Ascii).is_ascii());
    }

    #[test]
    fn the_current_tab_is_filled_with_the_view_and_the_others_sit_on_the_band() {
        let (dir, edit) = views(&["a.txt"], &["a.txt"]);
        let mut tabs = Tabs::new();
        tabs.set_current(Current::File(dir.path().join("a.txt")));
        let area = Rect::new(0, 0, 40, 1);
        let mut buf = Buffer::empty(area);
        tabs.render(area, &mut buf, &Theme::default(), IconMode::Unicode, &edit);
        let theme = Theme::default();
        // The Agent's tab is eight columns (lead, icon, gap, label) and sits on the band, not current.
        assert_eq!(
            buf[(0, 0)].bg,
            theme.color(Token::TabStripBg),
            "the Agent is not current"
        );
        assert_eq!(buf[(1, 0)].fg, theme.color(Token::Muted));
        // The file's tab starts at column 8: its icon is in the accent on the main view's background (no fill), its
        // name bold and bright.
        assert_eq!(buf[(9, 0)].symbol(), "F");
        assert_eq!(
            buf[(9, 0)].bg,
            Color::Reset,
            "the current tab takes the view's background"
        );
        assert_eq!(buf[(9, 0)].fg, theme.color(Token::Accent));
        assert_eq!(buf[(11, 0)].fg, theme.color(Token::Text));
        assert!(buf[(11, 0)].modifier.contains(Modifier::BOLD));
        // The band fills the rest of the row.
        assert_eq!(buf[(39, 0)].bg, theme.color(Token::TabStripBg));
    }

    #[test]
    fn a_run_tab_shows_its_state_as_a_dot_in_the_state_colour() {
        let (_dir, edit) = views(&[], &[]);
        let mut tabs = Tabs::new();
        tabs.open_run("run-a".into(), "running".into());
        tabs.open_run("run-b".into(), "done".into());
        tabs.open_run("run-c".into(), "failed".into());
        tabs.open_run("run-d".into(), "queued".into());
        tabs.set_run_state("run-a", RunStatus::Running);
        tabs.set_run_state("run-b", RunStatus::Done);
        tabs.set_run_state("run-c", RunStatus::Failed);
        tabs.set_run_state("run-d", RunStatus::Queued);
        let area = Rect::new(0, 0, 120, 1);
        let mut buf = Buffer::empty(area);
        tabs.render(area, &mut buf, &Theme::default(), IconMode::Unicode, &edit);
        let theme = Theme::default();
        let dots: Vec<Color> = (0..120)
            .filter(|&x| buf[(x, 0)].symbol() == "•")
            .map(|x| buf[(x, 0)].fg)
            .collect();
        assert_eq!(
            dots,
            [
                theme.color(Token::Warning),
                theme.color(Token::Success),
                theme.color(Token::Error)
            ],
            "running, done and failed; the queued run has no dot"
        );
        let row: String = (0..120).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(row.contains("run running •"), "{row:?}");
    }

    /// The Agent, a file and two runs at 40, 80 and 120 columns, in the Unicode and Nerd sets: with the run tab on show,
    /// then with the Agent on show (only the current tab has a `×`).
    #[test]
    fn the_strip_with_agent_file_and_two_runs_at_40_80_and_120_columns() {
        let (dir, edit) = views(&["Cargo.toml"], &["Cargo.toml"]);
        let mut tabs = Tabs::new();
        tabs.set_current(Current::File(dir.path().join("Cargo.toml")));
        tabs.open_run("run-a".into(), "review the diff".into());
        tabs.open_run("run-b".into(), "write the docs".into());
        tabs.set_run_state("run-a", RunStatus::Running);
        tabs.set_run_state("run-b", RunStatus::Done);
        let mut sections = Vec::new();
        for (name, view) in [
            ("run tab on show", Current::Run("run-b".into())),
            ("Agent on show", Current::Agent),
        ] {
            tabs.set_current(view);
            for (width, mode) in [
                (40u16, IconMode::Unicode),
                (40, IconMode::Nerd),
                (80, IconMode::Unicode),
                (80, IconMode::Nerd),
                (120, IconMode::Unicode),
                (120, IconMode::Nerd),
            ] {
                sections.push(format!(
                    "{name}, {width} columns, {mode:?}\n{}",
                    strip(&mut tabs, &edit, width, mode)
                ));
            }
        }
        insta::assert_snapshot!("strip_agent_file_two_runs", sections.join("\n--\n"));
    }

    /// The tabs a click selects in the strip of the last render, in order: their places in the whole strip.
    fn shown(tabs: &Tabs) -> Vec<usize> {
        let select = |(_, hit): &(Rect, Hit)| match hit {
            Hit::Select(i) => Some(*i),
            Hit::Close(_) => None,
        };
        tabs.hits().iter().filter_map(select).collect()
    }

    #[test]
    fn a_narrow_strip_keeps_the_tab_on_show_and_its_close() {
        let names = ["one.txt", "two.txt", "three.txt", "four.txt", "five.txt"];
        let (dir, edit) = views(&names, &names);
        let mut tabs = Tabs::new();
        let slots = tabs.items(&edit);
        for (name, at) in [("five.txt", 5), ("three.txt", 3)] {
            tabs.set_current(Current::File(dir.path().join(name)));
            assert_eq!(tabs.current_index(&slots), at);
            for width in 6..24 {
                strip(&mut tabs, &edit, width, IconMode::Unicode);
                let places = shown(&tabs);
                assert!(places.contains(&at), "{name} at {width} columns: {places:?}");
                assert!(places.is_sorted(), "{places:?}");
                assert!(
                    tabs.hits().iter().any(|(_, hit)| *hit == Hit::Close(at)),
                    "{name} closes at {width}"
                );
                // The Agent's tab is the last of the others to go, and no tab goes while one after it stays.
                let others: Vec<usize> = places.iter().copied().filter(|p| *p != at).collect();
                assert_eq!(
                    others,
                    (0..slots.len())
                        .filter(|p| *p != at)
                        .take(others.len())
                        .collect::<Vec<_>>()
                );
            }
        }
    }

    #[test]
    fn a_strip_too_small_for_one_tab_has_no_control_without_a_cell() {
        let (dir, edit) = views(&["one.txt"], &["one.txt"]);
        let mut tabs = Tabs::new();
        tabs.set_current(Current::File(dir.path().join("one.txt")));
        for width in 1..8 {
            strip(&mut tabs, &edit, width, IconMode::Unicode);
            assert!(
                tabs.hits().iter().all(|(at, _)| at.width > 0),
                "{width}: {:?}",
                tabs.hits()
            );
        }
    }

    #[test]
    fn a_short_name_is_shown_whole_and_a_cut_one_becomes_an_icon() {
        let (_dir, edit) = views(&["go", "a-long-file-name.txt"], &["go", "a-long-file-name.txt"]);
        let mut tabs = Tabs::new();
        assert!(strip(&mut tabs, &edit, 60, IconMode::Unicode).contains("F go"));
        let narrow = strip(&mut tabs, &edit, 14, IconMode::Unicode);
        assert!(
            !narrow.contains('…') || narrow.contains("a-"),
            "no label is only a cut mark: {narrow:?}"
        );
    }
}
