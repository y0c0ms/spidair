//! The commit graph view of the Git tab. In graph mode the graph takes the whole body below the top block; the changes and
//! their commit box are not drawn meanwhile (the two modes are exclusive). It has the rule, the header with the filter, the
//! lanes with the commits, and what the keys and the mouse do in it. `g` opens it, `g` or `esc` goes back to the changes,
//! `j`/`k` move, `enter` opens the commit's diff in the main view, `m` opens its menu, `F` cycles the filter (all, current,
//! mine), `/` searches the loaded commits. The commits are read a page at a time on the read thread: scrolling to the last
//! loaded row asks for the next one.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use unicode_width::UnicodeWidthStr;

use super::branch_ops::Action;
use super::graph::{self, Filter, Node, Ref};
use super::graph_image;
use super::menu::{Item, Menu};
use super::view::Canvas;
use super::{GitView, status};
use crate::panel::cell::cell_px;
use crate::panel::image::{Caps, Format, ImageMode, ImageView, Plan};
use crate::panel::settings::GitGraph;
use crate::panel::side::ViewRequest;
use crate::panel::wheel::Wheel;
use crate::prompt_frame::icons::IconMode;
use crate::theme::{Theme, Token};

/// Columns one lane takes in the graph column.
const LANE_WIDTH: usize = 2;
/// The most lanes the graph column draws; a wider history is cut at this many.
const MAX_LANES: usize = 8;
/// The lane colours, in column order.
const LANE_TOKENS: [Token; 4] = [Token::MdLink, Token::Warning, Token::Success, Token::Accent];

impl GitView {
    /// The read the next graph read asks for: the first page, or the page after the loaded commits when the scroll asked.
    /// A refresh reads every loaded commit again, so no page is lost to a refresh.
    pub(super) fn graph_query(&mut self) -> graph::Query {
        if std::mem::take(&mut self.graph_want_more) {
            return graph::Query {
                filter: self.graph_filter.clone(),
                count: graph::PAGE,
                skip: self.graph_commits.len(),
                lit: self.graph_lit.clone(),
            };
        }
        graph::Query {
            filter: self.graph_filter.clone(),
            count: self.graph_commits.len().max(graph::PAGE),
            skip: 0,
            lit: self.graph_lit.clone(),
        }
    }

    /// The indices of the loaded commits the search text keeps (every one while the search is empty).
    pub(super) fn graph_shown(&self) -> Vec<usize> {
        let needle = self.graph_search.trim().to_lowercase();
        self.graph
            .iter()
            .enumerate()
            .filter(|(_, node)| {
                needle.is_empty()
                    || [
                        node.commit.subject.as_str(),
                        node.commit.author.as_str(),
                        node.commit.short.as_str(),
                        node.commit.hash.as_str(),
                    ]
                    .iter()
                    .any(|text| text.to_lowercase().contains(&needle))
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// `g`: the graph takes the body (the changes and their commit box leave it).
    pub(super) fn focus_graph(&mut self) -> bool {
        self.set_graph_focus(true);
        self.graph_cursor = self.graph_cursor.min(self.graph_shown().len().saturating_sub(1));
        true
    }

    /// Switches the body between the changes and the graph. A note from the last write belongs to the mode it was shown
    /// in, so a switch clears it. The graph takes the keys from the message box and the branch tree.
    pub(super) fn set_graph_focus(&mut self, on: bool) {
        if self.graph_focus != on {
            self.warning = None;
        }
        self.graph_focus = on;
        if on {
            self.message_focus = false;
            self.branches_focus = false;
        }
    }

    /// The graph's own keys, while it has the focus or its search row does: `Some` when it took the key.
    pub(super) fn graph_key(&mut self, key: KeyEvent) -> Option<bool> {
        if self.graph_typing {
            return Some(self.search_key(key));
        }
        if !self.graph_focus {
            return None;
        }
        // A chord is not the letter.
        if matches!(key.code, KeyCode::Char(_))
            && key.modifiers.intersects(KeyModifiers::CONTROL.union(KeyModifiers::ALT))
        {
            return None;
        }
        // The graph's keys are its own where they have nothing to do too: a `j` at its end is not typed into the prompt.
        match key.code {
            KeyCode::Esc | KeyCode::Char('g') => self.set_graph_focus(false),
            KeyCode::Down | KeyCode::Char('j') => {
                self.graph_move(true);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.graph_move(false);
            }
            KeyCode::Home => {
                self.jump_graph(true);
            }
            KeyCode::End => {
                self.jump_graph(false);
            }
            KeyCode::Enter => {
                self.open_graph_commit(self.graph_cursor);
            }
            KeyCode::Char('m') => {
                self.open_graph_menu(self.graph_cursor, self.graph_menu_at());
            }
            KeyCode::Char('F') => {
                self.cycle_filter();
            }
            KeyCode::Char('/') => self.graph_typing = true,
            _ => return None,
        }
        Some(true)
    }

    /// A key while the search row has the keys: typing searches, `enter` keeps the text, `esc` drops it.
    fn search_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => {
                self.graph_search.clear();
                self.graph_typing = false;
                self.graph_cursor = 0;
            }
            KeyCode::Enter => self.graph_typing = false,
            KeyCode::Backspace => {
                self.graph_search.pop();
                self.graph_cursor = 0;
            }
            KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL.union(KeyModifiers::ALT)) => {
                self.graph_search.push(c);
                self.graph_cursor = 0;
            }
            _ => {}
        }
        true
    }

    /// Moves the graph cursor one shown commit; near the last loaded row it asks for the next page.
    pub(super) fn graph_move(&mut self, down: bool) -> bool {
        let count = self.graph_shown().len();
        if count == 0 {
            return false;
        }
        if down {
            if self.graph_cursor + 1 >= count {
                return self.want_more(count);
            }
            self.graph_cursor += 1;
        } else {
            self.graph_cursor = self.graph_cursor.saturating_sub(1);
        }
        self.graph_follow();
        true
    }

    /// `home` or `end` in the graph.
    fn jump_graph(&mut self, top: bool) -> bool {
        let count = self.graph_shown().len();
        if count == 0 {
            return false;
        }
        self.graph_cursor = if top { 0 } else { count - 1 };
        self.graph_follow();
        true
    }

    /// Asks for the next page when the cursor reached the last loaded commit (and more exist); true when it did.
    fn want_more(&mut self, count: usize) -> bool {
        if !self.graph_more || self.graph_loading || count == 0 {
            return false;
        }
        self.graph_loading = true;
        self.graph_want_more = true;
        self.refresh();
        true
    }

    /// Keeps the cursor's row on screen: the scroll moves with it.
    fn graph_follow(&mut self) {
        let visible = usize::from(self.graph_area.height.saturating_sub(2)).max(1);
        if self.graph_cursor < self.graph_scroll {
            self.graph_scroll = self.graph_cursor;
        } else if self.graph_cursor >= self.graph_scroll + visible {
            self.graph_scroll = self.graph_cursor + 1 - visible;
        }
    }

    /// `enter` or a click on a commit: its diff opens in the main view.
    pub(super) fn open_graph_commit(&mut self, index: usize) -> bool {
        let shown = self.graph_shown();
        let Some(node) = shown.get(index).and_then(|&at| self.graph.get(at)) else {
            return false;
        };
        let Some(repo) = self.status.as_ref().map(|status| status.repo.clone()) else {
            return false;
        };
        self.request = Some(ViewRequest::OpenCommit {
            repo,
            hash: node.commit.hash.clone(),
            subject: node.commit.subject.clone(),
        });
        self.graph_cursor = index;
        true
    }

    /// `F`: the filter moves on (all, current, mine, all).
    pub(super) fn cycle_filter(&mut self) -> bool {
        self.graph_filter = match self.graph_filter {
            Filter::All => Filter::Current,
            Filter::Current => Filter::Mine,
            Filter::Mine => Filter::All,
        };
        self.reset_graph();
        true
    }

    /// A click on a branch row lights that branch's history in the graph; a click on the lit branch again puts the graph
    /// back to plain.
    pub(super) fn toggle_graph_branch(&mut self, name: String) -> bool {
        self.graph_lit = if self.graph_lit.as_ref() == Some(&name) {
            None
        } else {
            Some(name)
        };
        self.reset_graph();
        true
    }

    /// Drops the loaded commits and reads the first page again under the current filter.
    fn reset_graph(&mut self) {
        self.graph_commits.clear();
        self.graph.clear();
        self.graph_more = false;
        self.graph_loading = false;
        self.graph_cursor = 0;
        self.graph_scroll = 0;
        self.refresh();
    }

    /// The mouse over the graph: its wheel, a click on a commit row (not while a menu is open, whose click the tab
    /// takes) and a right click. `None` when the event is not the graph's.
    pub(super) fn graph_mouse(&mut self, ev: MouseEvent, wheel: Wheel) -> Option<bool> {
        let at = Position::new(ev.column, ev.row);
        match ev.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if self.graph_area.contains(at) => {
                let down = matches!(ev.kind, MouseEventKind::ScrollDown);
                Some((0..wheel.rows).fold(false, |moved, _| self.graph_move(down) || moved))
            }
            MouseEventKind::Down(MouseButton::Left) if self.graph_area.contains(at) && self.menu.is_none() => {
                let Some(index) = self.graph_index_at(ev.row) else {
                    return Some(true);
                };
                self.graph_focus = true;
                self.graph_cursor = index;
                Some(self.open_graph_commit(index))
            }
            MouseEventKind::Down(MouseButton::Right) if self.graph_area.contains(at) => {
                let index = self.graph_index_at(ev.row)?;
                self.graph_cursor = index;
                self.graph_focus = true;
                Some(self.open_graph_menu(index, at))
            }
            _ => None,
        }
    }

    /// The shown commit drawn on screen row `row`, when the last render drew one there.
    fn graph_index_at(&self, row: u16) -> Option<usize> {
        self.graph_hits.iter().find(|(y, _)| *y == row).map(|(_, index)| *index)
    }

    /// The menu's place for the graph's cursor row: under the row, at the list's left edge.
    fn graph_menu_at(&self) -> Position {
        let y = self
            .graph_hits
            .iter()
            .find(|(_, index)| *index == self.graph_cursor)
            .map_or(self.graph_area.y, |(y, _)| *y);
        Position::new(self.graph_area.x + 4, y.saturating_add(1))
    }

    /// The commit menu: the verbs a commit takes (checkout detached, branch here, cherry-pick, revert, copy its hash).
    pub(super) fn open_graph_menu(&mut self, index: usize, at: Position) -> bool {
        let shown = self.graph_shown();
        let Some(node) = shown.get(index).and_then(|&at| self.graph.get(at)) else {
            return false;
        };
        let hash = node.commit.hash.clone();
        let items = vec![
            item('c', "checkout detached", Action::Detach(hash.clone())),
            item('b', "branch here", Action::BranchAt(hash.clone())),
            item('p', "cherry-pick onto current", Action::CherryPick(hash.clone())),
            item('v', "revert", Action::Revert(hash.clone())),
            item('y', "copy hash", Action::CopyHash(hash)),
        ];
        self.menu = Some(Menu::new(items, at));
        true
    }

    /// The graph's block: the rule, the header with the filter, the commits. Records the rows for the mouse.
    pub(super) fn draw_graph(&mut self, area: Rect, canvas: &mut Canvas<'_>) {
        self.graph_area = area;
        self.graph_hits.clear();
        if area.height == 0 || area.width == 0 {
            return;
        }
        let theme = canvas.theme;
        let glyphs = Glyphs::of(self.icons);
        canvas.buf.set_stringn(
            area.x,
            area.y,
            glyphs.rule.repeat(usize::from(area.width)),
            usize::from(area.width),
            theme.fg(Token::Dim),
        );
        if area.height < 2 {
            self.hide_graph_image();
            return;
        }
        let header = self.graph_header();
        canvas.buf.set_stringn(
            area.x,
            area.y + 1,
            &header,
            usize::from(area.width),
            theme.fg(Token::Accent),
        );
        let shown = self.graph_shown();
        let visible = usize::from(area.height - 2);
        self.graph_follow();
        // The image column takes one cell per lane of the whole graph; the text lanes take two (see `draw_node`).
        // While something is open over the graph the lanes are text.
        let image = self.graph_image.is_some() && !self.graph_covered();
        let lanes = if image {
            graph_image::lane_count(&self.graph).min(MAX_LANES)
        } else {
            self.graph.iter().map(Node::width).max().unwrap_or(1).min(MAX_LANES)
        };
        let lane_mode = if image { Lanes::Image(lanes) } else { Lanes::Text(lanes) };
        for (row, index) in (self.graph_scroll..shown.len()).take(visible).enumerate() {
            let y = area.y + 2 + u16::try_from(row).unwrap_or(0);
            let rect = Rect::new(area.x, y, area.width, 1);
            let selected = index == self.graph_cursor;
            if selected {
                canvas.buf.set_style(rect, theme.bg(Token::SelectedBg));
            }
            if let Some(node) = self.graph.get(shown[index]) {
                draw_node(node, lane_mode, &glyphs, rect, selected, canvas);
                canvas.buf.set_style(rect, self.row_dim(node, theme));
            }
            self.graph_hits.push((y, index));
        }
        let drawn: Vec<usize> = shown.iter().skip(self.graph_scroll).take(visible).copied().collect();
        if image {
            self.draw_graph_image(area, &drawn, lanes, cell_px(), canvas.buf);
        } else {
            self.hide_graph_image();
        }
    }

    /// The picture of the graph column over the rows drawn at `area` (`drawn` indexes the loaded commits): encoded again
    /// only when the rows, the lanes or the cell's pixel size changed (the selection is drawn by the cells, not the
    /// picture), then placed through the image view (its escapes are written after the frame, see
    /// [`GitView::take_graph_image_write`]).
    pub(super) fn draw_graph_image(
        &mut self,
        area: Rect,
        drawn: &[usize],
        lanes: usize,
        cell: (u16, u16),
        buf: &mut Buffer,
    ) {
        let Some(view) = self.graph_image.as_mut() else {
            return;
        };
        // A search that matches nothing leaves no picture behind.
        if drawn.is_empty() {
            view.hide();
            return;
        }
        let rows: Vec<&Node> = drawn.iter().filter_map(|&at| self.graph.get(at)).collect();
        let key = graph_image::picture_key(&rows, lanes, cell);
        if self.graph_image_key != Some(key) {
            let picture = graph_image::render(&rows, lanes, u32::from(cell.0), 2 * u32::from(cell.0));
            if let Ok(bytes) = graph_image::encode_png(&picture) {
                view.set_source(bytes, Format::Png);
                self.graph_image_key = Some(key);
            }
        }
        let width = u16::try_from(lanes).unwrap_or(u16::MAX);
        let height = u16::try_from(rows.len()).unwrap_or(u16::MAX);
        view.render(Rect::new(area.x, area.y + 2, width, height), buf);
    }

    /// Makes the graph draw its commit column as an image: the picture when the graph is wanted (`SPIDAIR_GIT_GRAPH`
    /// when it is set, else `setting`, `panel.gitGraph`) and the terminal shows kitty or sixel pictures. Otherwise the
    /// text lanes stay. Runs on every tick: a picture view of the same plan is kept, since a new one has no picture.
    pub(crate) fn set_graph_images(&mut self, mode: ImageMode, caps: Caps, setting: GitGraph) {
        let view = ImageView::with_caps(mode, caps);
        let picture =
            self.graph_env.unwrap_or(setting) == GitGraph::Image && matches!(view.plan(), Plan::Kitty | Plan::Sixel);
        if !picture {
            self.graph_image = None;
            return;
        }
        if self.graph_image.as_ref().map(ImageView::plan) == Some(view.plan()) {
            return;
        }
        self.graph_image = Some(view);
        self.graph_image_key = None;
    }

    /// The escapes that place the graph's picture, to write after the frame (see [`ImageView::take_pending_write`]).
    pub(crate) fn take_graph_image_write(&mut self) -> Option<Vec<u8>> {
        self.graph_image.as_mut().and_then(ImageView::take_pending_write)
    }

    /// Whether the graph's sixel picture moved or was removed: the screen is then repainted whole (see
    /// [`ImageView::take_full_repaint`]).
    pub(crate) fn take_graph_full_repaint(&mut self) -> bool {
        self.graph_image.as_mut().is_some_and(ImageView::take_full_repaint)
    }

    /// The menu or the commit or push box is open. They are drawn in cells, and the graph's picture would show through
    /// their blank ones.
    pub(super) fn graph_covered(&self) -> bool {
        self.menu.is_some() || self.boxed.is_some()
    }

    /// The graph's picture leaves the terminal: the Git tab is not drawn, or draws no commit graph (see [`ImageView::hide`]).
    pub(crate) fn hide_graph_image(&mut self) {
        if let Some(view) = self.graph_image.as_mut() {
            view.hide();
        }
    }

    /// The text style of a row: dimmed while a branch is lit and the commit is off it. The default style changes no cell.
    fn row_dim(&self, node: &Node, theme: &Theme) -> Style {
        if self.graph_lit.is_some() && !node.commit.lit {
            theme.fg(Token::Dim)
        } else {
            Style::default()
        }
    }

    /// The header row: `GRAPH all · F filter / search`, the active filter named, the lit branch after it, the search text when
    /// there is one.
    fn graph_header(&self) -> String {
        let filter = match &self.graph_filter {
            Filter::All => "all",
            Filter::Current => "current",
            Filter::Mine => "mine",
        };
        let lit = self
            .graph_lit
            .as_ref()
            .map(|name| format!(" · on {name}"))
            .unwrap_or_default();
        let search = if self.graph_typing || !self.graph_search.is_empty() {
            format!("  / {}{}", self.graph_search, if self.graph_typing { "▌" } else { "" })
        } else {
            "  / search".to_owned()
        };
        format!("GRAPH {filter}{lit} · F filter{search}")
    }
}

/// How a row draws its graph column: the text lanes (`count` lanes, two cells each), or the image's cells (`cells` cells
/// the picture covers, one per lane, so the text starts after them).
#[derive(Clone, Copy)]
enum Lanes {
    Text(usize),
    Image(usize),
}

/// One commit row: its lanes, then the columns of [`columns`]: the hash, the ref badges, the subject, the author and the
/// age. Each cell is cut with `…` to its column, so no two cells touch.
fn draw_node(node: &Node, lanes: Lanes, glyphs: &Glyphs, rect: Rect, selected: bool, canvas: &mut Canvas<'_>) {
    let theme = canvas.theme;
    let base = if selected {
        theme.bg(Token::SelectedBg)
    } else {
        Style::default()
    };
    let mut x = rect.x;
    let lanes = match lanes {
        Lanes::Text(count) => count,
        Lanes::Image(cells) => {
            // The picture covers these cells, transparent: the row's style (the selection's background) shows through.
            let covered = Rect::new(x, rect.y, u16::try_from(cells).unwrap_or(u16::MAX), 1);
            canvas.buf.set_style(covered, base);
            x = x.saturating_add(covered.width);
            0
        }
    };
    for column in 0..lanes {
        let (glyph, token) = if column == node.column {
            (glyphs.dot, LANE_TOKENS[column % LANE_TOKENS.len()])
        } else if node.passing.get(column).copied().unwrap_or(false) {
            (glyphs.line, LANE_TOKENS[column % LANE_TOKENS.len()])
        } else {
            (" ", Token::Dim)
        };
        canvas.buf.set_stringn(x, rect.y, glyph, 1, base.patch(theme.fg(token)));
        x = x.saturating_add(u16::try_from(LANE_WIDTH).unwrap_or(2));
    }
    let end = rect.right();
    let total = usize::from(end.saturating_sub(x));
    let badges: Vec<(String, Token)> = node
        .commit
        .refs
        .iter()
        .map(|reference| match reference {
            Ref::Head => (" HEAD ".to_owned(), Token::Accent),
            Ref::Local(name) => (format!(" {name} "), Token::MdLink),
            Ref::Remote(name) => (format!(" {name} "), Token::Dim),
            Ref::Tag(name) => (format!(" {name} "), Token::Success),
        })
        .collect();
    let refs_wanted: usize = badges.iter().map(|(text, _)| text.width() + GAP).sum();
    let cols = columns(total, refs_wanted);
    let age = status::age_label(node.commit.when, status::now_secs());
    let hash = cut(&node.commit.short, cols.hash);
    let subject = cut(&node.commit.subject, cols.subject);
    let author = cut(&node.commit.author, cols.author);
    let age = cut(&age, cols.age);
    let mut at = usize::from(x);
    draw_cell(canvas.buf, at, rect.y, end, &hash, base.patch(theme.fg(Token::Muted)));
    at += cols.hash + GAP;
    draw_badges(canvas.buf, at, rect.y, end, cols.refs, &badges, base, theme);
    at += cols.refs + GAP;
    draw_cell(canvas.buf, at, rect.y, end, &subject, base.patch(theme.fg(Token::Text)));
    at += cols.subject + GAP;
    draw_cell(canvas.buf, at, rect.y, end, &author, base.patch(theme.fg(Token::Dim)));
    at += cols.author + GAP;
    // The age sits at the right of its column.
    let age_at = at + cols.age.saturating_sub(age.width());
    draw_cell(canvas.buf, age_at, rect.y, end, &age, base.patch(theme.fg(Token::Dim)));
}

/// The widths of a commit row's columns after its lanes: the hash, the refs, the subject, the author and the age. Each
/// column is followed by one gap, so no two cells ever touch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Columns {
    /// The short hash.
    pub(super) hash: usize,
    /// The ref badges.
    pub(super) refs: usize,
    /// The subject.
    pub(super) subject: usize,
    /// The author.
    pub(super) author: usize,
    /// The age.
    pub(super) age: usize,
}

/// The columns of a row `total` cells wide after its lanes, with `refs_wanted` cells of ref badges. The hash and the age
/// keep their width; the author takes a quarter of what the flexible columns leave, at most [`AUTHOR_MAX`]; the refs take
/// up to two fifths of what is left and at most what they want; the subject takes the rest.
pub(super) fn columns(total: usize, refs_wanted: usize) -> Columns {
    let fixed = HASH_WIDTH + AGE_WIDTH + 4 * GAP;
    let rest = total.saturating_sub(fixed);
    let author = AUTHOR_MAX.min(rest / 4);
    let rest = rest - author;
    let refs = refs_wanted.min(rest * 2 / 5);
    Columns {
        hash: HASH_WIDTH,
        refs,
        subject: rest - refs,
        author,
        age: AGE_WIDTH,
    }
}

/// The width of the short hash column.
const HASH_WIDTH: usize = 7;
/// The width of the age column (`now`, `12m`, `3h`, `2d`, `5w`).
const AGE_WIDTH: usize = 4;
/// The most cells the author column takes.
const AUTHOR_MAX: usize = 16;
/// The cells between two columns.
const GAP: usize = 1;

/// `text` cut with `…` to at most `width` cells.
fn cut(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    format!("{}…", crate::text::prefix_within(text, width - 1))
}

/// Draws `text` at column `at` of row `y`, clipped at `end`.
fn draw_cell(buf: &mut Buffer, at: usize, y: u16, end: u16, text: &str, style: Style) {
    let x = u16::try_from(at).unwrap_or(u16::MAX);
    if x >= end {
        return;
    }
    buf.set_stringn(x, y, text, usize::from(end - x), style);
}

/// The ref badges of a row, one after another within `width` cells: a badge that does not fit is replaced by `…`.
#[expect(
    clippy::too_many_arguments,
    reason = "a cell's position, its clip and its style are one draw call"
)]
fn draw_badges(
    buf: &mut Buffer,
    at: usize,
    y: u16,
    end: u16,
    width: usize,
    badges: &[(String, Token)],
    base: Style,
    theme: &Theme,
) {
    let mut used = 0;
    for (text, token) in badges {
        let badge = text.width();
        if used + badge > width {
            if used < width {
                draw_cell(buf, at + used, y, end, "…", base.patch(theme.fg(Token::Dim)));
            }
            break;
        }
        draw_cell(buf, at + used, y, end, text, base.patch(theme.fg(*token)));
        used += badge + GAP;
    }
}

/// The marks of the graph in one icon set: the commit's dot, the line that runs past it, and the rule.
struct Glyphs {
    /// The commit's dot.
    dot: &'static str,
    /// A lane that runs past the row.
    line: &'static str,
    /// The split rule above the pane.
    rule: &'static str,
}

impl Glyphs {
    /// The marks of an icon set: the ASCII set for terminals whose fonts lack the symbols, the box drawing otherwise.
    fn of(mode: IconMode) -> Self {
        if mode == IconMode::Ascii {
            Self {
                dot: "*",
                line: "|",
                rule: "=",
            }
        } else {
            Self {
                dot: "●",
                line: "│",
                rule: "═",
            }
        }
    }
}

/// One menu verb of the commit menu.
fn item(key: char, label: &'static str, value: Action) -> Item<Action> {
    Item { key, label, value }
}
