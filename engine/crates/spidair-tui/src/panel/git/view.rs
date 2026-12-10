//! The Git tab's rows and its drawing: what the primary button says (the state machine), the rows of the three groups
//! and of the branch tree, the button, the subline under it, the commit line, the dim hint rows and the red row of a
//! failed write — the body of [`GitView::render`], which the side panel calls. The state, the keys and the read and
//! write plumbing are in `mod.rs`; the two are one `impl` of the same view, split so each file stays small.
//!
//! Rows are `letter path +N −M` with the letters M A D R U: the index letter of a staged row, the worktree letter of a
//! changed one, and `U` alone under UNTRACKED. Paths are cut from the left with `…`, so the file name stays, and the
//! line counts sit at the right edge, dim. Colours are the theme's tokens only.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::{GitView, Group, HINTS, MIN_PATH, Row, Verb, branches, status};
use crate::panel::side::ViewIcon;
use crate::prompt_frame::icons::IconMode;
use crate::text::slice_or_empty;
use crate::theme::{Theme, Token};

impl GitView {
    /// What the primary button says, from the state of the tree: something staged is a commit, a commit that just
    /// landed (or a clean tree with commits waiting) is a push, changes with nothing staged are a `Stage all`, and a
    /// clean tree keeps the dim spacer.
    pub(super) fn verb(&self) -> Verb {
        if self.running.is_some() {
            return Verb::Working;
        }
        let Some(status) = &self.status else {
            return Verb::Blocked;
        };
        let changed = status.changed_files();
        if !status.staged.is_empty() {
            Verb::Commit
        } else if status.ahead > 0 && (self.commit.is_some() || changed == 0) {
            Verb::Push(status.ahead)
        } else if changed > 0 {
            Verb::StageAll
        } else {
            Verb::Blocked
        }
    }

    /// The button's word and whether it is the dim spacer.
    pub(super) fn button_text(&self) -> (String, bool) {
        match self.verb() {
            Verb::StageAll => ("Stage all".to_owned(), false),
            Verb::Commit => ("Commit".to_owned(), false),
            Verb::Push(n) => (format!("Push ↑{n}"), false),
            Verb::Blocked => ("Stage all".to_owned(), true),
            Verb::Working => ("working…".to_owned(), false),
        }
    }

    /// The dim line under the button: what the verb is about to do.
    pub(super) fn subline(&self) -> String {
        let Some(status) = &self.status else {
            return String::new();
        };
        match self.verb() {
            Verb::Commit => format!("{} staged · {} files", status.staged.len(), status.changed_files()),
            Verb::Push(_) => {
                let remote = self
                    .branches
                    .as_ref()
                    .and_then(branches::Branches::first_remote)
                    .map_or("origin", |remote| remote.name.as_str());
                let target = status
                    .upstream
                    .clone()
                    .unwrap_or_else(|| format!("{remote}/{}", status.branch));
                format!("{} → {target}", status.branch)
            }
            Verb::StageAll => format!("{} files · nothing staged", status.changed_files()),
            Verb::Blocked => String::new(),
            Verb::Working => "working…".to_owned(),
        }
    }

    /// The entries of a group, as read.
    pub(super) fn entries(&self, group: Group) -> &[status::Entry] {
        let Some(status) = &self.status else {
            return &[];
        };
        match group {
            Group::Staged => &status.staged,
            Group::Changed => &status.changed,
            Group::Untracked => &status.untracked,
        }
    }

    /// One entry of a group.
    pub(super) fn entry(&self, group: Group, index: usize) -> Option<&status::Entry> {
        self.entries(group).get(index)
    }

    /// Whether `text` passes the filter (everything does while it is empty).
    pub(super) fn matches(&self, text: &str) -> bool {
        let filter = self.filter.trim().to_lowercase();
        filter.is_empty() || text.to_lowercase().contains(&filter)
    }

    /// The entry indices of a group that pass the filter.
    pub(super) fn shown(&self, group: Group) -> Vec<usize> {
        self.entries(group)
            .iter()
            .enumerate()
            .filter(|(_, entry)| self.matches(&entry.path))
            .map(|(index, _)| index)
            .collect()
    }

    /// Every row of the middle list, top to bottom.
    pub(super) fn rows(&self) -> Vec<Row> {
        if self.repo_mode() {
            return self.repo_rows();
        }
        if self.picker.is_some() {
            return self.picker_rows();
        }
        let mut rows = Vec::new();
        let filtering = !self.filter.trim().is_empty();
        for group in [Group::Staged, Group::Changed, Group::Untracked] {
            let shown = self.shown(group);
            if shown.is_empty() && (filtering || group != Group::Staged) {
                continue;
            }
            rows.push(Row::Header(group));
            rows.extend(shown.into_iter().map(|index| Row::File { group, index }));
        }
        rows.push(Row::Blank);
        rows.push(Row::Stashes);
        rows.extend(self.stash_rows());
        rows.push(Row::Blank);
        rows.push(Row::Branches);
        rows.extend(self.tree_rows());
        rows
    }

    /// The stash rows, newest first, that the filter matches.
    pub(super) fn stash_rows(&self) -> Vec<Row> {
        self.stashes
            .iter()
            .enumerate()
            .filter(|(_, stash)| self.matches(&stash.subject))
            .map(|(index, _)| Row::Stash(index))
            .collect()
    }

    /// The branch tree's rows: every local branch, then each remote group and, expanded, its branches.
    pub(super) fn tree_rows(&self) -> Vec<Row> {
        let Some(branches) = &self.branches else {
            return Vec::new();
        };
        let mut rows: Vec<Row> = branches
            .local
            .iter()
            .enumerate()
            .filter(|(_, branch)| self.matches(&branch.name))
            .map(|(index, _)| Row::Branch(index))
            .collect();
        // The remotes follow the current branch, as the tab's mock draws them; without one they close the tree.
        let at = branches
            .current()
            .and_then(|index| rows.iter().position(|row| *row == Row::Branch(index)))
            .map_or(rows.len(), |index| index + 1);
        let remotes = self.remote_rows(branches);
        rows.splice(at..at, remotes);
        rows
    }

    /// The remote groups and, expanded, their branches.
    pub(super) fn remote_rows(&self, branches: &branches::Branches) -> Vec<Row> {
        let mut rows = Vec::new();
        for (remote, group) in branches.remotes.iter().enumerate() {
            rows.push(Row::Origin { remote });
            if !self.remote_open {
                continue;
            }
            rows.extend(
                group
                    .branches
                    .iter()
                    .enumerate()
                    .filter(|(_, name)| self.matches(name))
                    .map(|(index, _)| Row::Remote { remote, index }),
            );
        }
        rows
    }

    /// Whether the cursor may stand on `row` in the current focus.
    pub(super) fn target(&self, row: &Row) -> bool {
        if self.repo_mode() {
            return matches!(row, Row::Repo(_));
        }
        if self.picker.is_some() {
            return matches!(row, Row::NewBranch | Row::Pick(_));
        }
        row.selectable() && row.tree() == self.branches_focus
    }
}

impl GitView {
    /// Draws the whole body: the top block, the list and the foot.
    pub(super) fn draw_body(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let mut canvas = Canvas { buf, theme };
        if self.repo_mode() {
            self.hide_graph_image();
            self.draw_repo_pane(area, &mut canvas);
            return;
        }
        let top = self.draw_top(area, &mut canvas);
        let foot = self.foot_rows(area.height);
        // The rows between the top block and the foot are shared by the list and the graph pane, the graph's rule first.
        let rows = area.height.saturating_sub(top + foot);
        let graph_rows = self.graph_height(rows);
        let middle = rows - graph_rows;
        // Each part is clipped to the body: a body shorter than the parts above it keeps only the rows that fit.
        let list = Rect::new(area.x, area.y + top, area.width, middle).intersection(area);
        self.list = list;
        self.draw_rows(list, &mut canvas);
        if let Some(menu) = &self.menu {
            menu.draw(list, &mut *canvas.buf, canvas.theme);
        }
        let graph = Rect::new(area.x, area.y + top + middle, area.width, graph_rows).intersection(area);
        self.draw_graph(graph, &mut canvas);
        let bottom = Rect::new(area.x, area.y + top + middle + graph_rows, area.width, foot).intersection(area);
        self.draw_foot(bottom, &mut canvas);
    }
}

/// What a row draws with: the buffer and its theme.
pub(super) struct Canvas<'a> {
    /// The buffer of the frame.
    pub(super) buf: &'a mut Buffer,
    /// The colours.
    pub(super) theme: &'a Theme,
}

// Drawing: the top block (filter, commit line, button, subline), the rows, and the foot (error, hints).
impl GitView {
    /// Draws the rows above the list and returns how many rows they took. A row is drawn only while it is inside `area`:
    /// a body shorter than the block (the takeover or the rail on a tiny terminal) keeps the rows that fit, and a row
    /// that does not fit is not drawn at all (nor its click target).
    fn draw_top(&mut self, area: Rect, canvas: &mut Canvas<'_>) -> u16 {
        let end = area.bottom();
        let row = |y: u16| Rect::new(area.x, y, area.width, 1);
        self.chip = row(area.y);
        self.draw_chip(self.chip, canvas);
        let mut y = area.y.saturating_add(1);
        if y < end {
            self.draw_repo_path(row(y), canvas);
        }
        y = y.saturating_add(1);
        if self.typing || !self.filter.is_empty() {
            if y < end {
                self.draw_filter(row(y), canvas);
            }
            y = y.saturating_add(1);
        }
        if let Some(commit) = self.commit.clone() {
            if y < end {
                draw_commit(row(y), &commit, canvas);
            }
            y = y.saturating_add(1);
        }
        self.button = if y < end { row(y) } else { Rect::default() };
        self.draw_button(self.button, canvas);
        y = y.saturating_add(1);
        if y < end {
            self.draw_subline(row(y), canvas);
        }
        y.saturating_add(1).saturating_sub(area.y).min(area.height)
    }

    /// The dim line under the chip: the repository's full path, cut from the left so its folder name stays.
    fn draw_repo_path(&self, rect: Rect, canvas: &mut Canvas<'_>) {
        let Some(status) = &self.status else {
            return;
        };
        let path = fit_right(&status.repo.display().to_string(), usize::from(rect.width));
        canvas.buf.set_stringn(
            rect.x,
            rect.y,
            &path,
            usize::from(rect.width),
            canvas.theme.fg(Token::Dim),
        );
    }

    /// The header's branch chip: `⑂ shelf · main ▾  ↑2 ↓0`, the repository's folder and the branch; the branch
    /// picker's click target.
    fn draw_chip(&self, rect: Rect, canvas: &mut Canvas<'_>) {
        let Some(status) = &self.status else {
            return;
        };
        let theme = canvas.theme;
        let buf = &mut *canvas.buf;
        let mark = crate::panel::side::icons::glyph(ViewIcon::Git, self.icons);
        let folder = status.repo.file_name().map_or_else(
            || status.repo.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let name = format!("{mark} {folder} · {} {}", status.branch, caret(self.icons));
        let room = usize::from(rect.width);
        buf.set_stringn(rect.x, rect.y, &name, room, theme.fg(Token::Accent));
        let track = track_label(status.ahead, status.behind);
        let used = name.width() + 2;
        if !track.is_empty() && room > used {
            buf.set_stringn(
                rect.x.saturating_add(u16::try_from(used).unwrap_or(0)),
                rect.y,
                &track,
                room - used,
                theme.fg(Token::Dim),
            );
        }
    }

    /// The filter row: what was typed, with a cursor cell at the end.
    fn draw_filter(&self, rect: Rect, canvas: &mut Canvas<'_>) {
        let theme = canvas.theme;
        let buf = &mut *canvas.buf;
        let room = usize::from(rect.width);
        buf.set_stringn(rect.x, rect.y, "filter: ", room, theme.fg(Token::Muted));
        let used = 8.min(room);
        let typed = fit_right(&self.filter, room.saturating_sub(used + 1));
        buf.set_stringn(
            rect.x.saturating_add(u16::try_from(used).unwrap_or(0)),
            rect.y,
            &typed,
            room.saturating_sub(used),
            theme.fg(Token::Text),
        );
        let x = rect
            .x
            .saturating_add(u16::try_from(used + typed.width()).unwrap_or(u16::MAX))
            .min(rect.right().saturating_sub(1));
        buf.set_stringn(x, rect.y, "▌", 1, theme.fg(Token::Accent));
    }

    /// The primary button: full width, blue, the verb centred; a spacer when there is nothing to do.
    fn draw_button(&self, rect: Rect, canvas: &mut Canvas<'_>) {
        let theme = canvas.theme;
        let buf = &mut *canvas.buf;
        if rect.width == 0 {
            return;
        }
        let (text, dim) = self.button_text();
        let back = if dim {
            theme.bg(Token::SelectedBg)
        } else {
            theme.bg(Token::Accent)
        };
        buf.set_style(rect, back);
        if dim {
            buf.set_style(rect, back.patch(theme.fg(Token::Dim)));
        }
        let width = text.width().min(usize::from(rect.width));
        let x = rect
            .x
            .saturating_add(rect.width.saturating_sub(u16::try_from(width).unwrap_or(0)) / 2);
        let front = if dim {
            theme.fg(Token::Dim)
        } else {
            theme.fg(Token::Text).add_modifier(Modifier::BOLD)
        };
        buf.set_stringn(x, rect.y, &text, width, back.patch(front));
    }

    /// The dim line under the button: what its verb is about to do.
    fn draw_subline(&self, rect: Rect, canvas: &mut Canvas<'_>) {
        if rect.width == 0 {
            return;
        }
        let text = self.subline();
        canvas.buf.set_stringn(
            rect.x,
            rect.y,
            &text,
            usize::from(rect.width),
            canvas.theme.fg(Token::Dim),
        );
    }

    /// How many rows the foot takes: the red row when there is one, then the hints.
    fn foot_rows(&self, height: u16) -> u16 {
        let error = u16::from(self.error.is_some() && height >= 4);
        if (self.confirm.is_some() || self.prompt.is_some()) && height >= 4 {
            return 2 + error;
        }
        let hints = match height {
            0..=4 => 0,
            5..=7 => 1,
            8..=11 => 2,
            _ => 3,
        };
        hints + error
    }

    /// Draws the foot: the red row of a failed write, then the hint rows that never move.
    fn draw_foot(&self, area: Rect, canvas: &mut Canvas<'_>) {
        let theme = canvas.theme;
        let buf = &mut *canvas.buf;
        let mut y = area.y;
        if let Some(error) = &self.error {
            let line = one_line(error);
            crate::panel::side::foot_row(area, y, buf, theme, &line, Token::Error);
            y = y.saturating_add(1);
        }
        // The name prompt takes the foot's two rows: what it names, and the keys that finish or drop it.
        if let Some(prompt) = &self.prompt {
            let label = match &prompt.naming {
                super::branch_ops::Naming::New => "new branch name".to_owned(),
                super::branch_ops::Naming::At(hash) => {
                    format!("new branch at {}", slice_or_empty(hash, ..hash.len().min(7)))
                }
                super::branch_ops::Naming::Rename(from) => format!("rename {from} to"),
            };
            let line = format!("╭ {label}: {}▌", prompt.text);
            crate::panel::side::foot_row(area, y, buf, theme, &line, Token::Text);
            crate::panel::side::foot_row(
                area,
                y.saturating_add(1),
                buf,
                theme,
                "╰ enter creates · esc cancels",
                Token::Dim,
            );
            return;
        }
        // The confirm box replaces the hint rows while it is up: the question, and the keys that answer it.
        if let Some(confirm) = &self.confirm {
            crate::panel::side::foot_row(area, y, buf, theme, &format!("╭ {}?", confirm.question), Token::Warning);
            let keys = confirm_keys(&confirm.options);
            crate::panel::side::foot_row(area, y.saturating_add(1), buf, theme, &keys, Token::Dim);
            return;
        }
        // The panel's one foot convention: dim, cut with `…` rather than mid-word (see `panel::side::foot_row`).
        for (offset, hint) in HINTS.iter().enumerate() {
            let row = y.saturating_add(u16::try_from(offset).unwrap_or(u16::MAX));
            if row >= area.bottom() {
                break;
            }
            crate::panel::side::foot_row(area, row, buf, theme, hint, Token::Dim);
        }
    }

    /// Draws the middle list, scrolled so that the cursor is visible, and records its rows for the mouse.
    pub(super) fn draw_rows(&mut self, area: Rect, canvas: &mut Canvas<'_>) {
        self.hits.clear();
        if area.height == 0 {
            return;
        }
        let rows = self.rows();
        let visible = usize::from(area.height);
        if self.follow {
            reveal(&mut self.scroll, self.cursor, visible);
            self.follow = false;
        }
        let last = rows.len().saturating_sub(visible);
        self.scroll = self.scroll.min(last);
        for (index, row) in rows.iter().enumerate().skip(self.scroll).take(visible) {
            let y = area.y.saturating_add(u16::try_from(index - self.scroll).unwrap_or(0));
            let rect = Rect::new(area.x, y, area.width, 1);
            self.draw_row(*row, rect, index == self.cursor, canvas);
            self.hits.push((y, *row));
        }
    }

    /// Draws one row of the middle list.
    fn draw_row(&self, row: Row, rect: Rect, selected: bool, canvas: &mut Canvas<'_>) {
        let base = if selected {
            canvas.buf.set_style(rect, canvas.theme.bg(Token::SelectedBg));
            canvas.theme.bg(Token::SelectedBg)
        } else {
            Style::default()
        };
        match row {
            Row::Header(group) => self.draw_header(group, rect, base, canvas),
            Row::File { group, index } => self.draw_file(group, index, rect, base, canvas),
            Row::Branches => self.draw_branches(rect, base, canvas),
            Row::Branch(index) | Row::Pick(index) => self.draw_branch(index, rect, base, canvas),
            Row::Stashes => self.draw_stashes(rect, base, canvas),
            Row::Stash(index) => self.draw_stash(index, rect, base, canvas),
            Row::NewBranch => self.draw_new_branch(rect, base, canvas),
            Row::Origin { remote } => self.draw_origin(remote, rect, base, canvas),
            Row::Remote { remote, index } => self.draw_remote(remote, index, rect, base, canvas),
            Row::Repo(index) => self.draw_repo(index, rect, base, canvas),
            Row::Blank => {}
        }
    }

    /// A group header, with `nothing staged` after an empty STAGED one.
    fn draw_header(&self, group: Group, rect: Rect, base: Style, canvas: &mut Canvas<'_>) {
        let theme = canvas.theme;
        let buf = &mut *canvas.buf;
        let count = self.entries(group).len();
        let text = format!("{} ({count})", group.name());
        buf.set_stringn(
            rect.x,
            rect.y,
            &text,
            usize::from(rect.width),
            base.patch(theme.fg(Token::Muted)),
        );
        if group != Group::Staged || count > 0 {
            return;
        }
        let room = usize::from(rect.width).saturating_sub(text.width() + 1);
        if room == 0 {
            return;
        }
        let x = rect
            .x
            .saturating_add(u16::try_from(text.width() + 1).unwrap_or(u16::MAX));
        buf.set_stringn(x, rect.y, "nothing staged", room, base.patch(theme.fg(Token::Dim)));
    }

    /// The `BRANCHES (n)` header: the local branches plus one row per remote.
    fn draw_branches(&self, rect: Rect, base: Style, canvas: &mut Canvas<'_>) {
        let count = self
            .branches
            .as_ref()
            .map_or(0, |branches| branches.local.len() + branches.remotes.len());
        let text = format!("BRANCHES ({count})");
        canvas.buf.set_stringn(
            rect.x,
            rect.y,
            &text,
            usize::from(rect.width),
            base.patch(canvas.theme.fg(Token::Muted)),
        );
    }

    /// The `STASHES (n)` header, with `+ stash` at its right edge: `space` stashes everything.
    fn draw_stashes(&self, rect: Rect, base: Style, canvas: &mut Canvas<'_>) {
        let theme = canvas.theme;
        let buf = &mut *canvas.buf;
        let text = format!("STASHES ({})", self.stashes.len());
        buf.set_stringn(
            rect.x,
            rect.y,
            &text,
            usize::from(rect.width),
            base.patch(theme.fg(Token::Text)),
        );
        let hint = "+ stash";
        let width = hint.width();
        if usize::from(rect.width) > text.width() + width + 1 {
            let x = rect.right().saturating_sub(u16::try_from(width + 1).unwrap_or(0));
            buf.set_stringn(x, rect.y, hint, width, base.patch(theme.fg(Token::Dim)));
        }
    }

    /// A stash row: `stash@{0}` and its message, with its age at the right edge.
    fn draw_stash(&self, index: usize, rect: Rect, base: Style, canvas: &mut Canvas<'_>) {
        let theme = canvas.theme;
        let buf = &mut *canvas.buf;
        let Some(stash) = self.stashes.get(index) else {
            return;
        };
        let age = status::age_label(stash.when, status::now_secs());
        let age_width = age.width();
        let room = usize::from(rect.width).saturating_sub(age_width + 2);
        let text = format!("{}  {}", stash.reference, stash.subject);
        buf.set_stringn(
            rect.x.saturating_add(2),
            rect.y,
            &text,
            room,
            base.patch(theme.fg(Token::Text)),
        );
        let x = rect.right().saturating_sub(u16::try_from(age_width + 1).unwrap_or(0));
        buf.set_stringn(x, rect.y, &age, age_width, base.patch(theme.fg(Token::Dim)));
    }

    /// The picker's first row: a new branch from the current one, or named by what the picker's filter holds.
    fn draw_new_branch(&self, rect: Rect, base: Style, canvas: &mut Canvas<'_>) {
        let theme = canvas.theme;
        let filter = self.picker.as_ref().map_or("", |picker| picker.filter.trim());
        let text = if filter.is_empty() {
            let current = self.status.as_ref().map_or("HEAD", |status| status.branch.as_str());
            format!("+ new branch from {current}")
        } else {
            format!("+ new branch: {filter}")
        };
        canvas.buf.set_stringn(
            rect.x.saturating_add(2),
            rect.y,
            &text,
            usize::from(rect.width).saturating_sub(2),
            base.patch(theme.fg(Token::Accent)),
        );
    }

    /// A local branch row: `* main` with the ahead/behind at the right edge.
    fn draw_branch(&self, index: usize, rect: Rect, base: Style, canvas: &mut Canvas<'_>) {
        let theme = canvas.theme;
        let buf = &mut *canvas.buf;
        let Some(branch) = self.branches.as_ref().and_then(|all| all.local.get(index)).cloned() else {
            return;
        };
        let mark = if branch.current { "*" } else { " " };
        buf.set_stringn(
            rect.x.saturating_add(2),
            rect.y,
            mark,
            1,
            base.patch(theme.fg(Token::Accent)),
        );
        let name = branch.name.clone();
        let name_style = if branch.current {
            base.patch(theme.fg(Token::Text).add_modifier(Modifier::BOLD))
        } else {
            base.patch(theme.fg(Token::Text))
        };
        let room = usize::from(rect.width).saturating_sub(4);
        buf.set_stringn(rect.x.saturating_add(4), rect.y, &name, room, name_style);
        let track = track_label(branch.ahead, branch.behind);
        if !track.is_empty() {
            let width = track.width();
            let x = rect
                .right()
                .saturating_sub(u16::try_from(width + 1).unwrap_or(u16::MAX));
            buf.set_stringn(x, rect.y, &track, width, base.patch(theme.fg(Token::Dim)));
        }
    }

    /// The remote group row: `▸ origin (3)`, collapsed until the operator expands it.
    fn draw_origin(&self, remote: usize, rect: Rect, base: Style, canvas: &mut Canvas<'_>) {
        let theme = canvas.theme;
        let buf = &mut *canvas.buf;
        let Some(group) = self.branches.as_ref().and_then(|all| all.remotes.get(remote)) else {
            return;
        };
        let caret = match (self.icons == IconMode::Ascii, self.remote_open) {
            (true, true) => "v",
            (true, false) => ">",
            (false, true) => "▾",
            (false, false) => "▸",
        };
        let text = format!("  {caret} {} ({})", group.name, group.branches.len());
        buf.set_stringn(
            rect.x,
            rect.y,
            &text,
            usize::from(rect.width),
            base.patch(theme.fg(Token::Dim)),
        );
    }

    /// A remote branch row, indented under its remote.
    fn draw_remote(&self, remote: usize, index: usize, rect: Rect, base: Style, canvas: &mut Canvas<'_>) {
        let theme = canvas.theme;
        let buf = &mut *canvas.buf;
        let Some(name) = self
            .branches
            .as_ref()
            .and_then(|all| all.remotes.get(remote))
            .and_then(|group| group.branches.get(index))
        else {
            return;
        };
        let text = format!("    {name}");
        buf.set_stringn(
            rect.x,
            rect.y,
            &text,
            usize::from(rect.width),
            base.patch(theme.fg(Token::Dim)),
        );
    }

    /// A file row: `  M path` with the line counts at the right edge.
    fn draw_file(&self, group: Group, index: usize, rect: Rect, base: Style, canvas: &mut Canvas<'_>) {
        let Some(entry) = self.entry(group, index).cloned() else {
            return;
        };
        let theme = canvas.theme;
        let buf = &mut *canvas.buf;
        let width = usize::from(rect.width);
        if width < 5 {
            return;
        }
        let path_style = base.patch(match group {
            Group::Staged => Style::default(),
            Group::Changed => theme.fg(Token::Warning),
            Group::Untracked => theme.fg(Token::Dim),
        });
        let letter_token = match group {
            Group::Untracked => Token::Dim,
            Group::Staged | Group::Changed => letter_token(entry.letter),
        };
        buf.set_stringn(
            rect.x.saturating_add(2),
            rect.y,
            entry.letter.to_string(),
            1,
            base.patch(theme.fg(letter_token)),
        );
        let counts = counts_label(&entry);
        let counts_width = counts.as_deref().map_or(0, UnicodeWidthStr::width);
        let room = width.saturating_sub(4);
        let show = counts_width > 0 && room >= counts_width + 1 + MIN_PATH;
        let path_width = if show { room - counts_width - 1 } else { room };
        let path = fit_left(&entry.path, path_width);
        buf.set_stringn(rect.x.saturating_add(4), rect.y, &path, path_width, path_style);
        if let Some(counts) = counts.filter(|_| show) {
            let x = rect
                .right()
                .saturating_sub(u16::try_from(counts_width).unwrap_or(u16::MAX));
            buf.set_stringn(x, rect.y, &counts, counts_width, base.patch(theme.fg(Token::Dim)));
        }
    }
}

/// The colour of a file row's status letter.
fn letter_token(letter: char) -> Token {
    match letter {
        'A' => Token::Success,
        'D' => Token::Error,
        'R' => Token::Accent,
        'U' => Token::Muted,
        _ => Token::Warning,
    }
}

/// `+N -M`, or `None` for a binary or untracked file.
fn counts_label(entry: &status::Entry) -> Option<String> {
    match (entry.added, entry.removed) {
        (Some(added), Some(removed)) => Some(format!("+{added} -{removed}")),
        _ => None,
    }
}

/// `↑a ↓b`, or nothing when the branch is level with its upstream.
/// The caret after a name that opens a list: `▾`, or `v` in the ASCII set.
pub(super) fn caret(mode: IconMode) -> &'static str {
    if mode == IconMode::Ascii { "v" } else { "▾" }
}

/// The confirm box's keys: a single question takes `y` or `enter`; a question with choices names each key.
fn confirm_keys(options: &[super::Choice]) -> String {
    if let [only] = options {
        return format!("╰ {} / enter {} · n / esc cancels", only.key, only.label);
    }
    let mut parts: Vec<String> = options
        .iter()
        .map(|choice| format!("{} {}", choice.key, choice.label))
        .collect();
    parts.push("esc cancels".to_owned());
    format!("╰ {}", parts.join(" · "))
}

fn track_label(ahead: u32, behind: u32) -> String {
    if ahead == 0 && behind == 0 {
        String::new()
    } else {
        format!("↑{ahead} ↓{behind}")
    }
}

/// The `✓ committed a1b2c3d subject` line under the header.
fn draw_commit(rect: Rect, commit: &status::Commit, canvas: &mut Canvas<'_>) {
    let theme = canvas.theme;
    let buf = &mut *canvas.buf;
    let width = usize::from(rect.width);
    buf.set_stringn(rect.x, rect.y, "✓", 1, theme.fg(Token::Success));
    buf.set_stringn(rect.x.saturating_add(2), rect.y, "committed", 9, theme.fg(Token::Dim));
    let hash_x = rect.x.saturating_add(12);
    buf.set_stringn(
        hash_x,
        rect.y,
        &commit.hash,
        width.saturating_sub(12),
        theme.fg(Token::Accent),
    );
    let hash_width = commit.hash.width();
    let subject_x = hash_x.saturating_add(u16::try_from(hash_width + 1).unwrap_or(u16::MAX));
    let room = width.saturating_sub(12 + hash_width + 1);
    buf.set_stringn(subject_x, rect.y, &commit.subject, room, theme.fg(Token::Dim));
}

/// Moves `scroll` so that `row` is among the `rows` visible ones.
fn reveal(scroll: &mut usize, row: usize, rows: usize) {
    let rows = rows.max(1);
    if row < *scroll {
        *scroll = row;
    } else if row >= *scroll + rows {
        *scroll = row + 1 - rows;
    }
}

/// `path` cut from the left to at most `max` columns with a leading `…`, so the file name stays.
fn fit_left(path: &str, max: usize) -> String {
    if path.width() <= max {
        return path.to_owned();
    }
    if max <= 1 {
        return if max == 0 { String::new() } else { "…".to_owned() };
    }
    format!("…{}", crate::text::suffix_within(path, max - 1))
}

/// `text` cut from the right to at most `max` columns with a trailing `…`, so the end of what was typed shows.
fn fit_right(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_owned();
    }
    if max <= 1 {
        return if max == 0 { String::new() } else { "…".to_owned() };
    }
    format!("{}…", crate::text::prefix_within(text, max - 1))
}

/// `text` on one line, control characters dropped (a failing git prints several lines).
fn one_line(text: &str) -> String {
    let first = text.lines().find(|line| !line.trim().is_empty()).unwrap_or("");
    first
        .chars()
        .filter(|c| !c.is_control())
        .take(400)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[cfg(test)]
mod hostile {
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};
    use unicode_width::UnicodeWidthStr;

    use super::*;

    proptest! {
        #![proptest_config(cases())]

        /// A Git row path cut from the left or the right fits its room, for any text.
        #[test]
        fn git_fits_the_room(text in hostile_text(), max in 0usize..60) {
            prop_assert!(UnicodeWidthStr::width(fit_left(&text, max).as_str()) <= max);
            prop_assert!(UnicodeWidthStr::width(fit_right(&text, max).as_str()) <= max);
        }

    }
}
