//! What the Files tab draws above and below its list: the roots row, the breadcrumb, the search field, the filters row and
//! the act row. Each draw leaves a click map ([`Hits`]) of the buttons it drew, which the mouse reads back; the
//! state lives in [`FilesView`] and the keys in `panel/side/files`.

use std::path::{Path, PathBuf};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::icons::{Chrome, chrome};
use super::render::{Slots, field, fit_right};
use crate::panel::side::RenderCtx;
use crate::panel::side::files::folders::There;
use crate::panel::side::files::roots::{self, Kind};
use crate::panel::side::files::{FilesView, Focus, Mode};
use crate::prompt_frame::icons::IconMode;
use crate::theme::{Theme, Token};

/// The root a button of the roots row opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    /// The button at this position in the roots' order (see [`roots::items`]).
    Item(usize),
    /// The `…` button: the buttons that did not fit.
    Overflow,
    /// The `+ pin` button: the folder shown joins the pins. It reads `− unpin` and takes the folder out of them when it is
    /// one already (see [`FilesView::unpins`]).
    Pin,
}

/// What an act-row button does to the selected row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Act {
    /// `enter`: open the row.
    Open,
    /// `@`: attach the file to the prompt.
    Attach,
}

/// The click map of the last frame: which columns of the bar rows are which button. Each span is `[from, to)`.
#[derive(Debug, Default, Clone)]
pub(crate) struct Hits {
    /// The roots row's buttons.
    pub(crate) roots: Vec<(u16, u16, Target)>,
    /// The breadcrumb's folders, and the folder each one opens.
    pub(crate) crumbs: Vec<(u16, u16, PathBuf)>,
    /// The `Names` and `Contents` buttons.
    pub(crate) names: (u16, u16),
    pub(crate) contents: (u16, u16),
    /// The `changed only` toggle and the sort label.
    pub(crate) changed: (u16, u16),
    pub(crate) sort: (u16, u16),
    /// The act row's buttons.
    pub(crate) acts: Vec<(u16, u16, Act)>,
}

impl Hits {
    /// The roots-row button at column `x`.
    pub(crate) fn root_at(&self, x: u16) -> Option<Target> {
        self.roots
            .iter()
            .find(|(from, to, _)| within((*from, *to), x))
            .map(|(_, _, target)| *target)
    }

    /// The folder of the breadcrumb at column `x`.
    pub(crate) fn crumb_at(&self, x: u16) -> Option<PathBuf> {
        self.crumbs
            .iter()
            .find(|(from, to, _)| within((*from, *to), x))
            .map(|(_, _, path)| path.clone())
    }

    /// The act-row button at column `x`.
    pub(crate) fn act_at(&self, x: u16) -> Option<Act> {
        self.acts
            .iter()
            .find(|(from, to, _)| within((*from, *to), x))
            .map(|(_, _, act)| *act)
    }
}

/// Whether column `x` is inside the span `[from, to)`.
pub(crate) fn within(span: (u16, u16), x: u16) -> bool {
    x >= span.0 && x < span.1
}

/// The cells `text` takes on screen.
pub(crate) fn cells(text: &str) -> u16 {
    u16::try_from(UnicodeWidthStr::width(text)).unwrap_or(u16::MAX)
}

/// The button a root's kind is drawn with.
pub(crate) fn chrome_of(kind: Kind) -> Chrome {
    match kind {
        Kind::Session => Chrome::Session,
        Kind::Repo => Chrome::Repo,
        Kind::Worktree => Chrome::Worktree,
        Kind::Home => Chrome::Home,
        Kind::Filesystem => Chrome::Filesystem,
        Kind::Pin => Chrome::Pin,
        Kind::Extension => Chrome::Plug,
        Kind::View => Chrome::View,
    }
}

impl FilesView {
    /// The four bar rows above the list (the roots, the breadcrumb or the path field, the search field, the filters),
    /// and the click map they leave. The map is rebuilt every frame.
    pub(crate) fn draw_bars(&mut self, slots: &Slots, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.bars = Hits::default();
        self.draw_roots(slots.roots, buf, cx);
        if self.focus == Focus::Path {
            self.draw_path_field(slots.crumbs, buf, cx);
        } else {
            self.draw_crumbs(slots.crumbs, buf, cx);
        }
        self.draw_search(slots.search, buf, cx);
        self.draw_filters(slots.filters, buf, cx);
    }

    /// A root's label, with what is not known of its folder: still being read, or without an answer.
    pub(crate) fn root_text(&self, root: &roots::Root) -> String {
        match root.there {
            There::Yes | There::No => root.label.clone(),
            There::Asked if self.icons == IconMode::Ascii => format!("{}...", root.label),
            There::Asked => format!("{}…", root.label),
            There::Silent => format!("{} (no answer)", root.label),
        }
    }

    /// Whether the button of `item` is of a folder that has not answered: it is drawn dim.
    fn is_unsure(&self, item: &roots::Item) -> bool {
        matches!(item, roots::Item::Root(at) if self.roots.get(*at).is_some_and(|root| root.there != There::Yes))
    }

    /// The label of the roots-row button `index`: its number, its glyph and its text.
    fn chip_text(&self, index: usize, item: &roots::Item) -> String {
        let (glyph, label) = match item {
            roots::Item::Root(at) => match self.roots.get(*at) {
                Some(root) => (chrome_of(root.kind), self.root_text(root)),
                None => (Chrome::Session, String::new()),
            },
            roots::Item::Worktrees(group) => (Chrome::Worktree, format!("worktrees ({})", group.len())),
        };
        format!("{} {} {}", index + 1, chrome(glyph, self.icons), label)
    }

    /// Whether the button `index` is the root the view is in (a group lights when one of its worktrees is).
    fn lit_item(&self, index: usize) -> bool {
        let Some(lit) = self.lit.as_deref() else {
            return false;
        };
        let is_lit = |at: &usize| self.roots.get(*at).is_some_and(|root| root.path.as_path() == lit);
        match self.items.get(index) {
            Some(roots::Item::Root(at)) => is_lit(at),
            Some(roots::Item::Worktrees(group)) => group.iter().any(is_lit),
            None => false,
        }
    }

    /// The roots row: the buttons that fit, numbered; the `…` button for the rest, beside `+ pin` (or `− unpin`)
    /// at the right edge.
    fn draw_roots(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.visible_items = 0;
        if area.height == 0 || area.width == 0 {
            return;
        }
        let pin = match (self.unpins().is_some(), self.icons) {
            (false, _) => " + pin ",
            (true, IconMode::Nerd) => " − unpin ",
            // The console fonts have no minus sign.
            (true, IconMode::Unicode | IconMode::Ascii) => " - unpin ",
        };
        let pin_w = cells(pin);
        let pin_x = area.right().saturating_sub(pin_w).max(area.x);
        let avail = area.width.saturating_sub(pin_w + 1);
        let texts: Vec<String> = self
            .items
            .iter()
            .enumerate()
            .map(|(at, item)| self.chip_text(at, item))
            .collect();
        // The `…` button is measured for the widest count it can show, so no button runs into it.
        let overflow_w = cells(&overflow_label(self.icons, texts.len()));
        let widths: Vec<u16> = texts.iter().map(|text| cells(text) + 2).collect();
        let shown = fit(&widths, avail, overflow_w);
        let mut x = area.x;
        for (at, text) in texts.iter().take(shown).enumerate() {
            if at > 0 {
                x += 1;
            }
            let w = widths[at];
            let style = if self.lit_item(at) {
                Style::new()
                    .fg(cx.theme.color(Token::Accent))
                    .bg(cx.theme.color(Token::SelectedBg))
                    .add_modifier(Modifier::BOLD)
            } else if self.is_unsure(&self.items[at]) {
                button(cx.theme, Token::Dim)
            } else {
                button(cx.theme, Token::Text)
            };
            buf.set_stringn(x, area.y, format!(" {text} "), usize::from(w), style);
            self.bars.roots.push((x, x + w, Target::Item(at)));
            x += w;
        }
        self.visible_items = shown;
        if shown < texts.len() {
            let label = overflow_label(self.icons, texts.len() - shown);
            let w = cells(&label).min(area.width);
            let x = pin_x.saturating_sub(w + 1).max(area.x);
            buf.set_stringn(x, area.y, &label, usize::from(w), button(cx.theme, Token::Text));
            self.bars.roots.push((x, x + w, Target::Overflow));
        }
        if area.width >= pin_w {
            buf.set_stringn(pin_x, area.y, pin, usize::from(pin_w), button(cx.theme, Token::Text));
            self.bars.roots.push((pin_x, pin_x + pin_w, Target::Pin));
        }
    }

    /// The breadcrumb: the folders from the home folder (`~`) or the filesystem root down to the folder shown, each a
    /// button. When the path is longer than the row the leading folders go, behind a `…`.
    fn draw_crumbs(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.bars.crumbs.clear();
        if area.height == 0 || area.width == 0 {
            return;
        }
        let crumbs = self.crumbs();
        // One cell, no blanks around it: the folders keep the cells the blanks would take.
        let sep = chrome(Chrome::Separator, self.icons);
        let sep_w = cells(sep);
        let ellipsis_w = cells(chrome(Chrome::Overflow, self.icons)) + sep_w;
        let room = area.width;
        let mut start = 0;
        while start + 1 < crumbs.len()
            && crumb_width(&crumbs[start..], sep_w) + ellipsis_w * u16::from(start > 0) > room
        {
            start += 1;
        }
        let mut x = area.x;
        if start > 0 {
            let ellipsis = chrome(Chrome::Overflow, self.icons);
            buf.set_stringn(
                x,
                area.y,
                ellipsis,
                usize::from(cells(ellipsis)),
                cx.theme.fg(Token::Dim),
            );
            x += cells(ellipsis);
            buf.set_stringn(x, area.y, sep, usize::from(sep_w), cx.theme.fg(Token::Dim));
            x += sep_w;
        }
        let last = crumbs.len().saturating_sub(1);
        for (at, (label, path)) in crumbs.iter().enumerate().skip(start) {
            if at > start {
                buf.set_stringn(x, area.y, sep, usize::from(sep_w), cx.theme.fg(Token::Dim));
                x += sep_w;
            }
            // A folder wider than the row left for it is cut with `…`, so the cut is never silent.
            let label = fit_right(label, usize::from(area.right().saturating_sub(x)));
            let w = cells(&label);
            let style = if at == last {
                Style::new()
                    .fg(cx.theme.color(Token::Text))
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(cx.theme.color(Token::Text))
            };
            buf.set_stringn(x, area.y, &label, usize::from(w), style);
            self.bars.crumbs.push((x, x + w, path.clone()));
            x += w;
        }
    }

    /// The folders of the breadcrumb, from the home folder (when the folder is in it) or the filesystem root, each with
    /// the folder it opens.
    fn crumbs(&self) -> Vec<(String, PathBuf)> {
        let dir = self.dir.as_path();
        if dir.as_os_str().is_empty() {
            return Vec::new();
        }
        // The view root starts the path when the folder is in it; otherwise the home folder does.
        let view = self.view_root.clone().filter(|view| dir.starts_with(view));
        let home = self.home.clone().filter(|home| dir.starts_with(home));
        let start = view.or_else(|| home.clone());
        let mut folders: Vec<&Path> = dir.ancestors().collect();
        folders.reverse();
        let mut folders = match start
            .as_deref()
            .and_then(|start| folders.iter().position(|f| *f == start))
        {
            Some(at) => folders.split_off(at),
            None => folders,
        };
        folders.retain(|folder| !folder.as_os_str().is_empty());
        folders
            .into_iter()
            .map(|folder| {
                let label = if home.as_deref() == Some(folder) {
                    "~".to_owned()
                } else if folder.parent().is_none() {
                    roots::filesystem_label(folder)
                } else {
                    folder
                        .file_name()
                        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
                };
                (label, folder.to_path_buf())
            })
            .collect()
    }

    /// The breadcrumb while `ctrl+l` types a path: the path field across the row.
    fn draw_path_field(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.bars.crumbs.clear();
        if area.height == 0 {
            return;
        }
        let x = area.x;
        let room = usize::from(area.width);
        field(
            buf,
            (x, area.y),
            room,
            &self.edit,
            (Token::Dim, Modifier::REVERSED),
            cx.theme,
        );
        if let Some(error) = &self.error {
            let width = usize::from(cells(error)).min(room / 2);
            if width > 0 {
                let at = area.right().saturating_sub(u16::try_from(width).unwrap_or(0));
                let shown = fit_right(error, width);
                buf.set_stringn(at, area.y, &shown, width, cx.theme.fg(Token::Error));
            }
        }
    }

    /// The search field, always there: the mark, the query in its frame (accent while it has the keys), and the
    /// `Names` and `Contents` buttons at the right edge when the field keeps room for the query.
    fn draw_search(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.bars.names = (0, 0);
        self.bars.contents = (0, 0);
        if area.height == 0 || area.width == 0 {
            return;
        }
        let mark = chrome(Chrome::Search, self.icons);
        let mark_w = cells(mark) + 1;
        buf.set_stringn(area.x, area.y, mark, usize::from(cells(mark)), cx.theme.fg(Token::Dim));
        let names = " Names ";
        let contents = " Contents ";
        let buttons_w = cells(names) + 1 + cells(contents);
        let with_buttons = area.width >= mark_w + buttons_w + 6;
        let right = area.right();
        let field_x = area.x + mark_w;
        let field_end = if with_buttons {
            right.saturating_sub(buttons_w + 1)
        } else {
            right
        };
        let room = usize::from(field_end.saturating_sub(field_x));
        self.draw_query(field_x, area.y, room, buf, cx);
        if with_buttons {
            let names_x = right.saturating_sub(buttons_w);
            let names_w = cells(names);
            let contents_x = names_x + names_w + 1;
            Self::draw_mode_button(buf, (names_x, area.y), names, self.mode == Mode::Name, cx.theme);
            Self::draw_mode_button(
                buf,
                (contents_x, area.y),
                contents,
                self.mode == Mode::Contents,
                cx.theme,
            );
            self.bars.names = (names_x, names_x + names_w);
            self.bars.contents = (contents_x, contents_x + cells(contents));
        }
    }

    /// The query inside the search field: framed in accent while the field has the keys, else a dim query or the
    /// placeholder.
    fn draw_query(&self, x: u16, y: u16, room: usize, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        if room == 0 {
            return;
        }
        if self.focus == Focus::Search {
            field(
                buf,
                (x, y),
                room,
                &self.query,
                (Token::Accent, Modifier::BOLD),
                cx.theme,
            );
        } else if self.query.text.is_empty() {
            // The longest placeholder the field holds whole; a field narrower than `search` cuts that one with `…`.
            let name = self.scope_name();
            let placeholder = [
                format!("search in {name}  ( / or ctrl+p )"),
                format!("search in {name}"),
                "search here".to_owned(),
            ]
            .into_iter()
            .find(|text| usize::from(cells(text)) <= room)
            .unwrap_or_else(|| "search".to_owned());
            buf.set_stringn(x, y, fit_right(&placeholder, room), room, cx.theme.fg(Token::Dim));
        } else {
            buf.set_stringn(x, y, fit_right(&self.query.text, room), room, cx.theme.fg(Token::Text));
        }
    }

    /// One of the two mode buttons: accent when it is the mode in use.
    fn draw_mode_button(buf: &mut Buffer, at: (u16, u16), label: &str, active: bool, theme: &Theme) {
        let style = if active {
            Style::new().fg(theme.color(Token::Accent)).add_modifier(Modifier::BOLD)
        } else {
            theme.fg(Token::Dim)
        };
        buf.set_stringn(at.0, at.1, label, usize::from(cells(label)), style);
    }

    /// The filters row: the `changed only` toggle at the left, the sort label at the right.
    fn draw_filters(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.bars.changed = (0, 0);
        self.bars.sort = (0, 0);
        if area.height == 0 || area.width == 0 {
            return;
        }
        let (check, style) = if self.changed_only {
            ("[x] changed only", Style::new().fg(cx.theme.color(Token::Accent)))
        } else {
            ("[ ] changed only", cx.theme.fg(Token::Dim))
        };
        let check_w = cells(check);
        buf.set_stringn(area.x, area.y, check, usize::from(check_w), style);
        self.bars.changed = (area.x, area.x + check_w);
        let sort = format!("sort: {}", self.listing.sort_mode().label());
        let sort_w = cells(&sort);
        let sort_x = area.right().saturating_sub(sort_w);
        if sort_x > area.x + check_w + 1 {
            buf.set_stringn(sort_x, area.y, &sort, usize::from(sort_w), cx.theme.fg(Token::Dim));
            self.bars.sort = (sort_x, sort_x + sort_w);
        }
    }

    /// The act row under the list: `enter` opens the selected row, `@` attaches it to the prompt.
    pub(crate) fn draw_acts(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.bars.acts.clear();
        if area.height == 0 {
            return;
        }
        let open = if matches!(self.icons, IconMode::Ascii) {
            "enter open"
        } else {
            "↵ open"
        };
        // `@ attach` is offered only while a file is selected: on a folder, `..`, a contents hit or a menu it does nothing.
        let mut acts = vec![(open, Act::Open)];
        if self.selected_file().is_some() {
            acts.push(("@ attach", Act::Attach));
        }
        let mut x = area.x;
        for (label, act) in acts {
            let w = cells(label) + 2;
            buf.set_stringn(
                x,
                area.y,
                format!(" {label} "),
                usize::from(w),
                cx.theme.fg(Token::Text),
            );
            self.bars.acts.push((x, x + w, act));
            x += w + 1;
        }
    }
}

/// The button of the roots row: its text in `token` on the button surface.
fn button(theme: &Theme, token: Token) -> Style {
    Style::new().fg(theme.color(token)).bg(theme.color(Token::TabStripBg))
}

/// The `…` button of the roots row: the ellipsis and the count of the roots it holds back.
fn overflow_label(icons: IconMode, hidden: usize) -> String {
    format!(" {} +{hidden} ", chrome(Chrome::Overflow, icons))
}

/// How many of the roots-row buttons with these widths fit in `avail` cells, leaving room for the `…` button (of
/// `overflow_w` cells) whenever one is left out.
pub(crate) fn fit(widths: &[u16], avail: u16, overflow_w: u16) -> usize {
    let n = widths.len();
    let mut used: u16 = 0;
    let mut shown = 0;
    for (at, w) in widths.iter().enumerate() {
        let gap = u16::from(at > 0);
        let reserve = if at + 1 < n { overflow_w + 1 } else { 0 };
        if used.saturating_add(gap + w).saturating_add(reserve) > avail {
            break;
        }
        used += gap + w;
        shown = at + 1;
    }
    shown
}

/// The cells the breadcrumb `folders` take, with `sep_w` cells between each two.
fn crumb_width(folders: &[(String, PathBuf)], sep_w: u16) -> u16 {
    let labels: u16 = folders.iter().map(|(label, _)| cells(label)).sum();
    labels + sep_w * u16::try_from(folders.len().saturating_sub(1)).unwrap_or(0)
}
