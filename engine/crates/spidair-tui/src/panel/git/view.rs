//! The Git tab's rows and its drawing: the rows of the changes (three groups, then the commits that wait) and of the branch
//! overlay, the branch line, the commit message box, the red row of a failed write and the dim notes of a successful one
//! (the next step's words and button are in `step.rs`): the body of `GitView::render`, which the side panel calls. The key hints are the side panel's foot.
//! The state, the keys and the read and write plumbing are in `mod.rs`; the two are one `impl` of the same view, split
//! so each file stays small.
//!
//! Rows are `letter path +N −M` with the letters M A D R U: the index letter of a staged row, the worktree letter of a
//! changed one, and `U` alone under UNTRACKED. Paths are cut from the left with `…`, so the file name stays, and the
//! line counts sit at the right edge, dim. Colours are the theme's tokens only.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::step::Step;
use super::{GitView, Group, MIN_LIST, MIN_PATH, Row, branches, status};
use crate::overlay::git_commit::INLINE_ROWS;
use crate::panel::side::ViewIcon;
use crate::prompt_frame::icons::{IconMode, glyphs};
use crate::text::slice_or_empty;
use crate::theme::{Theme, Token};

impl GitView {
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

    /// Every row of the middle list, top to bottom: the changes and the commits that wait, with the button of the next step
    /// last; or the branch overlay while `b` has it open.
    pub(super) fn rows(&self) -> Vec<Row> {
        if self.repo_mode() {
            return self.repo_rows();
        }
        if self.picker.is_some() {
            return self.picker_rows();
        }
        if self.branches_focus {
            return self.overlay_rows();
        }
        let mut rows = Vec::new();
        // STAGED keeps its row while a file is changed: with none there is nothing to stage.
        let staged = self.filter.trim().is_empty() && self.count() > 0;
        for group in [Group::Staged, Group::Changed, Group::Untracked] {
            let shown = self.shown(group);
            if shown.is_empty() && !(staged && group == Group::Staged) {
                continue;
            }
            rows.push(Row::Header(group));
            rows.extend(shown.into_iter().map(|index| Row::File { group, index }));
        }
        rows.extend(self.waiting_rows(!rows.is_empty()));
        if self
            .step()
            .is_some_and(|step| !step.commits() && step.button().is_some())
        {
            rows.push(Row::Step);
        }
        rows
    }

    /// The branch overlay's rows: the `BRANCHES` header and the branch tree, then the stashes.
    pub(super) fn overlay_rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::Branches];
        rows.extend(self.tree_rows());
        rows.push(Row::Blank);
        rows.push(Row::Stashes);
        rows.extend(self.stash_rows());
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
            if !self.remote_open.contains(&remote) {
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

    /// Whether the cursor may stand on `row` in the current focus: the branch overlay takes its tree and stash rows,
    /// the changes take their files and group headers.
    pub(super) fn target(&self, row: &Row) -> bool {
        if self.repo_mode() {
            return matches!(row, Row::Repo(_));
        }
        if self.picker.is_some() {
            return matches!(row, Row::NewBranch | Row::Pick(_));
        }
        if self.branches_focus {
            return row.selectable() && (row.tree() || matches!(row, Row::Stashes | Row::Stash(_)));
        }
        row.selectable() && !row.tree()
    }
}

impl GitView {
    /// Draws the whole body: the top block, then the rows of the mode (the changes with their commit box, or the graph
    /// alone), and the foot.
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
        let foot = self.foot_rows(area);
        let body =
            Rect::new(area.x, area.y + top, area.width, area.height.saturating_sub(top + foot)).intersection(area);
        if self.graph_focus {
            // The graph is the whole body: the list, the commit box and their mouse rows are not on screen.
            self.list = Rect::default();
            self.hits.clear();
            self.message_area = Rect::default();
            self.draw_graph(body, &mut canvas);
            self.draw_menu(body, &mut canvas);
        } else {
            self.hide_graph_image();
            self.draw_changes(body, &mut canvas);
        }
        let bottom = Rect::new(area.x, body.bottom(), area.width, foot).intersection(area);
        self.draw_foot(bottom, &mut canvas);
    }

    /// Draws the changes mode in `body`: the state in words, the list and, under it, the button of the next step. The button
    /// of a commit is in the commit message box, or stands alone where there is no room for the box beside the list.
    fn draw_changes(&mut self, body: Rect, canvas: &mut Canvas<'_>) {
        self.graph_area = Rect::default();
        self.graph_hits.clear();
        self.button = Rect::default();
        let state = self.draw_state(body, canvas);
        let rest = body.height - state;
        let boxed = if self.wants_box() { self.box_height(rest) } else { 0 };
        let message = Rect::new(body.x, body.bottom() - boxed, body.width, boxed);
        // Under the list while it is short, and always on screen when it is long.
        let rows = self.rows();
        let below = !self.lists_over() && self.step().and_then(Step::button).is_some() && boxed == 0;
        // A blank row under the words, unless a row of the list would go for it.
        let needs = rows.len() + if below { 2 } else { 0 };
        let blank = u16::from(state > 0 && usize::from(rest - boxed) > needs);
        let room = Rect::new(body.x, body.y + state + blank, body.width, rest - boxed - blank);
        let gap = Self::list_gap(room.height, rows.len());
        let list = if below {
            let listed = rows.len() - usize::from(rows.last() == Some(&Row::Step));
            let most = room.height.saturating_sub(1 + gap);
            Rect {
                height: u16::try_from(listed).unwrap_or(u16::MAX).min(most),
                ..room
            }
        } else {
            room
        };
        self.list = list;
        self.draw_rows(list, canvas);
        if below {
            let button = Rect::new(room.x, list.bottom() + gap, room.width, 1).intersection(room);
            self.draw_step(button, canvas);
        }
        // Over the button too: the menu opens under a row of the list.
        self.draw_menu(room, canvas);
        self.draw_message(message, canvas);
    }

    /// The blank row between the list and its button: only when the room has more than three rows and the list more than
    /// one, so the button never takes the only row of a short list.
    fn list_gap(room_height: u16, rows: usize) -> u16 {
        u16::from(room_height > 3 && rows > 1)
    }

    /// Whether another list (the branches, the picker) stands in the place of the changes.
    fn lists_over(&self) -> bool {
        self.picker.is_some() || self.branches_focus
    }

    /// Whether the commit box is wanted: there is something to commit, an amend was asked for, or the box has the keys.
    pub(super) fn wants_box(&self) -> bool {
        self.message_focus || self.message.options().0 || self.step().is_some_and(Step::commits)
    }

    /// Draws the open menu inside `area` and keeps the rectangle for its clicks.
    fn draw_menu(&mut self, area: Rect, canvas: &mut Canvas<'_>) {
        self.menu_area = area;
        if let Some(menu) = &self.menu {
            menu.draw(area, &mut *canvas.buf, canvas.theme);
        }
    }

    /// The commit box's height in `total` rows below the label, from `box_rows` (0: the default); 0 when there is no room
    /// for it beside the list. A box that has the keys is always drawn, over the list if it must: a message typed into a
    /// box that is not on screen would be committed unseen.
    pub(super) fn box_height(&self, total: u16) -> u16 {
        if total < BOX_HEIGHT + MIN_LIST {
            return if self.message_focus { total.min(BOX_HEIGHT) } else { 0 };
        }
        let wanted = if self.box_rows == 0 { BOX_HEIGHT } else { self.box_rows };
        wanted.clamp(BOX_HEIGHT, total - MIN_LIST)
    }
}

/// What a row draws with: the buffer and its theme.
pub(super) struct Canvas<'a> {
    /// The buffer of the frame.
    pub(super) buf: &'a mut Buffer,
    /// The colours.
    pub(super) theme: &'a Theme,
}

// Drawing: the top block (chip, filter), the commit box, the rows, and the foot (error, warnings, prompt).
impl GitView {
    /// Draws the top block: the chip (the branch and its ahead/behind), then the filter row while it is typed or set.
    /// Returns how many rows the block took; a row is drawn only while it is inside `area`.
    fn draw_top(&mut self, area: Rect, canvas: &mut Canvas<'_>) -> u16 {
        let end = area.bottom();
        let row = |y: u16| Rect::new(area.x, y, area.width, 1);
        self.chip = row(area.y);
        self.draw_chip(self.chip, canvas);
        let mut y = area.y.saturating_add(1);
        if self.typing || !self.filter.is_empty() {
            if y < end {
                self.draw_filter(row(y), canvas);
            }
            y = y.saturating_add(1);
        }
        y.saturating_sub(area.y).min(area.height)
    }

    /// The header's branch chip: `⑂ shelf · main ▾`, the repository's folder (cut first) and the branch; the branch picker's
    /// click target. Over the graph `↑2 ↓0` follows: the changes say it in words.
    fn draw_chip(&self, rect: Rect, canvas: &mut Canvas<'_>) {
        let Some(status) = &self.status else {
            self.draw_pending(rect, canvas);
            return;
        };
        let theme = canvas.theme;
        let buf = &mut *canvas.buf;
        let mark = crate::panel::side::icons::glyph(ViewIcon::Git, self.icons);
        let folder = status.repo.file_name().map_or_else(
            || status.repo.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let room = usize::from(rect.width);
        let track = if self.graph_focus {
            track_label(status.ahead, status.behind)
        } else {
            String::new()
        };
        // In a narrow column the folder gives way, then the end of a long branch: the branch and its ahead and behind
        // are what the row is for.
        let after = if track.is_empty() { 0 } else { track.width() + 2 };
        let fixed = mark.width() + 2 + caret(self.icons).width() + after;
        let branch = fit_right(&status.branch, room.saturating_sub(fixed));
        let branch = format!("{branch} {}", caret(self.icons));
        let beside = after
            + [mark, " ", " · ", &branch]
                .iter()
                .map(|part| part.width())
                .sum::<usize>();
        let folder = fit_right(&folder, room.saturating_sub(beside));
        let name = if folder.width() < 2 {
            format!("{mark} {branch}")
        } else {
            format!("{mark} {folder} · {branch}")
        };
        buf.set_stringn(rect.x, rect.y, &name, room, theme.fg(Token::Accent));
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

    /// The branch line before a status has landed: `reading…` while the read runs, or the failure of the read in red. A
    /// tab with no status never draws an empty line.
    fn draw_pending(&self, rect: Rect, canvas: &mut Canvas<'_>) {
        let (text, token) = match &self.error {
            Some(error) => (format!("git failed: {}", one_line(error)), Token::Error),
            None => ("reading…".to_owned(), Token::Dim),
        };
        canvas
            .buf
            .set_stringn(rect.x, rect.y, &text, usize::from(rect.width), canvas.theme.fg(token));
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

    /// Draws the commit message box at `rect` (nothing when it is empty) and records the rectangle for the mouse.
    fn draw_message(&mut self, rect: Rect, canvas: &mut Canvas<'_>) {
        self.message_area = rect;
        if rect.height == 0 || rect.width < 8 {
            return;
        }
        let status = self.message_status();
        self.message.set_status(status);
        let (label, key) = self.commit_button();
        self.message.set_button(label, key);
        self.message
            .draw_inline(rect, self.message_focus, &mut *canvas.buf, canvas.theme);
    }

    /// The notes of the last successful write, one per line git printed (a file each). A note wraps to [`NOTE_LINES`]
    /// rows; a note that does not fit the [`WARNING_ROWS`] is counted in a `… N more` row.
    fn warning_lines(&self, width: u16) -> Vec<String> {
        let Some(text) = &self.warning else {
            return Vec::new();
        };
        let notes: Vec<&str> = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
        let room = usize::from(width);
        let mut rows: Vec<String> = Vec::new();
        for (index, note) in notes.iter().enumerate() {
            let lines = wrap_words(note, room, NOTE_LINES);
            // A row stays free for the `… N more` line when another note follows.
            let more = usize::from(index + 1 < notes.len());
            if rows.len() + lines.len() + more > WARNING_ROWS {
                rows.push(format!("… {} more", notes.len() - index));
                break;
            }
            rows.extend(lines);
        }
        rows
    }

    /// The red rows of a failure: two at most, so git's words are not cut off in a narrow column.
    fn error_lines(&self, width: u16) -> Vec<String> {
        self.error.as_ref().map_or_else(Vec::new, |error| {
            wrap_words(&one_line(error), usize::from(width), NOTE_LINES)
        })
    }

    /// How many rows the foot takes: the red row of a failure, the warning rows, then the name prompt or the confirm box
    /// (two rows). A body shorter than four rows has no foot.
    pub(super) fn foot_rows(&self, area: Rect) -> u16 {
        if area.height < 4 {
            return 0;
        }
        let error =
            u16::try_from(self.error_lines(area.width).len() + self.foot_results(area.width).len()).unwrap_or(u16::MAX);
        let warning = u16::try_from(self.warning_lines(area.width).len()).unwrap_or(u16::MAX);
        // The name prompt or the confirm box takes two rows; otherwise the changes name the ways on, and another list keeps
        // one key line while the panel's foot does not have it.
        let question = if self.confirm.is_some() || self.prompt.is_some() {
            2
        } else {
            u16::from(!self.foot_keys || self.shows_changes())
        };
        error + warning + question
    }

    /// Whether the changes have the body and the keys: no other list, no graph, no open commit box.
    fn shows_changes(&self) -> bool {
        !self.repo_mode() && !self.graph_focus && !self.lists_over() && !self.message_focus && self.status.is_some()
    }

    /// What the last action did, in the foot of the graph: the changes say it above their list.
    fn foot_results(&self, width: u16) -> Vec<String> {
        if self.graph_focus {
            self.result_lines(width)
        } else {
            Vec::new()
        }
    }

    /// Draws the foot: the red row of a failed write, the dim notes of a successful one, then the name prompt or the
    /// confirm box.
    pub(super) fn draw_foot(&self, area: Rect, canvas: &mut Canvas<'_>) {
        let theme = canvas.theme;
        let buf = &mut *canvas.buf;
        let mut y = area.y;
        for line in self.error_lines(area.width) {
            crate::panel::side::foot_row(area, y, buf, theme, &line, Token::Error);
            y = y.saturating_add(1);
        }
        for line in self.foot_results(area.width) {
            crate::panel::side::foot_row(area, y, buf, theme, &line, Token::Success);
            y = y.saturating_add(1);
        }
        for line in self.warning_lines(area.width) {
            if y >= area.bottom() {
                break;
            }
            crate::panel::side::foot_row(area, y, buf, theme, &line, Token::Dim);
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
        // The confirm box takes the foot while it is up: the question, and the keys that answer it.
        if let Some(confirm) = &self.confirm {
            let question = format!("╭ {}?", confirm.question);
            crate::panel::side::foot_row(area, y, buf, theme, &question, Token::Text);
            let keys = confirm_keys(&confirm.options, usize::from(area.width));
            crate::panel::side::foot_row(area, y.saturating_add(1), buf, theme, &keys, Token::Dim);
            return;
        }
        if self.shows_changes() {
            let fits = |line: &&&str| line.width() <= usize::from(area.width);
            let line = WAYS_ON.iter().find(fits).unwrap_or(&WAYS_ON[1]);
            crate::panel::side::foot_row(area, y, buf, theme, line, Token::Dim);
            return;
        }
        // The panel's foot draws the keys while the column has the focus; otherwise the body keeps one key line.
        if !self.foot_keys {
            let line = self.key_line();
            crate::panel::side::foot_row(area, y, buf, theme, &line, Token::Dim);
        }
    }

    /// Draws the middle list, scrolled so that the cursor is visible, and records its rows for the mouse.
    pub(super) fn draw_rows(&mut self, area: Rect, canvas: &mut Canvas<'_>) {
        self.hits.clear();
        if area.height == 0 {
            return;
        }
        let mut rows = self.rows();
        // The button has a place of its own under the list.
        rows.pop_if(|row| *row == Row::Step);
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
            Row::Waiting(side) => self.draw_side(side, rect, base, canvas),
            Row::Commit { side, index } => self.draw_commit(side, index, rect, base, canvas),
            Row::More(side) => self.draw_more(side, rect, canvas),
            Row::Blank | Row::Step => {}
        }
    }

    /// A group header, with `nothing staged` after an empty STAGED one.
    fn draw_header(&self, group: Group, rect: Rect, base: Style, canvas: &mut Canvas<'_>) {
        let theme = canvas.theme;
        let buf = &mut *canvas.buf;
        let count = self.entries(group).len();
        // The header's keys take the rows the filter shows, so it counts them.
        let shown = self.shown(group).len();
        let text = if shown == count {
            format!("{} ({count})", group.name())
        } else {
            format!("{} ({shown} of {count})", group.name())
        };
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
        // Two cells before the text, one after it and one after the age.
        let room = usize::from(rect.width).saturating_sub(age_width + 4);
        let text = fit_right(&format!("{}  {}", stash.reference, stash.subject), room);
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
        let track = track_label(branch.ahead, branch.behind);
        let beside = if track.is_empty() { 0 } else { track.width() + 2 };
        let room = usize::from(rect.width).saturating_sub(4 + beside);
        let name = fit_right(&branch.name, room);
        let name_style = if branch.current {
            base.patch(theme.fg(Token::Text).add_modifier(Modifier::BOLD))
        } else {
            base.patch(theme.fg(Token::Text))
        };
        buf.set_stringn(rect.x.saturating_add(4), rect.y, &name, room, name_style);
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
        let caret = if self.remote_open.contains(&remote) {
            glyphs(self.icons).open
        } else {
            glyphs(self.icons).closed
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

/// The commit message box's height: its rows and the two borders.
pub(super) const BOX_HEIGHT: u16 = INLINE_ROWS + 2;
/// The last line of the changes, and the same for a narrow column: the two other parts of the tab, and the list of every
/// key.
const WAYS_ON: [&str; 2] = ["b branches · g history · ? all keys", "b branches · g history · ?"];
/// Most rows the notes of a write take in the foot; the note that does not fit is counted in a `… N more` row.
const WARNING_ROWS: usize = 4;
/// Most rows one note takes in the foot: a longer note ends in `…`.
const NOTE_LINES: usize = 2;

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

/// The caret after a name that opens a list: `▾`, or `v` in the ASCII set.
pub(super) fn caret(mode: IconMode) -> &'static str {
    glyphs(mode).open
}

/// The confirm box's keys in `room` columns: a single question takes `y` or `enter` (the shorter form names one key for
/// each answer); a question with choices names each key.
fn confirm_keys(options: &[super::Choice], room: usize) -> String {
    if let [only] = options {
        let all = format!("╰ {} / enter {} · n / esc cancels", only.key, only.label);
        if all.width() <= room {
            return all;
        }
        return format!("╰ {} {} · n cancels", only.key, only.label);
    }
    let mut parts: Vec<String> = options
        .iter()
        .map(|choice| format!("{} {}", choice.key, choice.label))
        .collect();
    parts.push("esc cancels".to_owned());
    format!("╰ {}", parts.join(" · "))
}

/// `↑a ↓b`, or nothing when the branch is level with its upstream.
fn track_label(ahead: u32, behind: u32) -> String {
    if ahead == 0 && behind == 0 {
        String::new()
    } else {
        format!("↑{ahead} ↓{behind}")
    }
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
pub(super) fn fit_right(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_owned();
    }
    if max <= 1 {
        return if max == 0 { String::new() } else { "…".to_owned() };
    }
    format!("{}…", crate::text::prefix_within(text, max - 1))
}

/// `text` word-wrapped to `width` columns and at most `max_lines` lines. A word longer than a line is cut by grapheme;
/// past `max_lines` the last line ends in `…`. Blank text is no lines.
pub(crate) fn wrap_words(text: &str, width: usize, max_lines: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let joined = if line.is_empty() {
            word.width()
        } else {
            line.width() + 1 + word.width()
        };
        if joined <= width {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        let mut pieces = crate::text::hard_wrap(word, width);
        line = pieces.pop().unwrap_or_default();
        lines.extend(pieces);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        if let Some(last) = lines.last_mut() {
            let cut = format!("{}…", crate::text::prefix_within(last, width.saturating_sub(1)));
            *last = cut;
        }
    }
    lines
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

#[cfg(test)]
mod layout_tests {
    use super::super::tests::{sample_view, settle};
    use super::*;
    use crate::panel::git::waiting::Waiting;

    fn canvas<'a>(buf: &'a mut Buffer, theme: &'a Theme) -> Canvas<'a> {
        Canvas { buf, theme }
    }

    #[test]
    fn a_commit_step_has_no_step_row_and_a_level_step_has_none_either() {
        let mut commit = sample_view();
        commit.status.as_mut().expect("status").staged = vec![status::Entry {
            letter: 'M',
            path: "a.txt".into(),
            from: None,
            added: Some(1),
            removed: Some(0),
        }];
        assert!(commit.step().is_some_and(Step::commits));
        assert!(!commit.rows().contains(&Row::Step), "the commit button is in the box");
        let mut level = sample_view();
        {
            let status = level.status.as_mut().expect("status");
            status.changed.clear();
            status.untracked.clear();
            status.staged.clear();
            status.ahead = 0;
            status.behind = 0;
        }
        level.waiting = Waiting::default();
        assert_eq!(level.step(), Some(Step::Level));
        assert!(!level.rows().contains(&Row::Step), "nothing to run: no button row");
    }

    #[test]
    fn the_list_gap_needs_more_than_three_rows_and_more_than_one_row_of_list() {
        assert_eq!(GitView::list_gap(3, 2), 0, "three rows: no gap");
        assert_eq!(GitView::list_gap(4, 2), 1);
        assert_eq!(GitView::list_gap(4, 1), 0, "a single row: no gap");
        assert_eq!(GitView::list_gap(4, 0), 0);
        assert_eq!(GitView::list_gap(10, 5), 1);
    }

    #[test]
    fn a_pending_tab_with_no_state_takes_no_blank_row_under_its_words() {
        let mut view = GitView::new();
        let theme = Theme::default();
        let body = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(body);
        view.draw_changes(body, &mut canvas(&mut buf, &theme));
        assert_eq!(view.list.y, body.y, "no words above: the list starts at the top");
    }

    #[test]
    fn the_room_ends_above_the_box_and_at_the_bottom() {
        let theme = Theme::default();
        let body = Rect::new(0, 0, 40, 20);
        // With the commit box open, the list ends above the box.
        let mut boxed = sample_view();
        boxed.status.as_mut().expect("status").staged = vec![status::Entry {
            letter: 'M',
            path: "a.txt".into(),
            from: None,
            added: Some(1),
            removed: Some(0),
        }];
        let mut buf = Buffer::empty(body);
        boxed.draw_changes(body, &mut canvas(&mut buf, &theme));
        assert!(boxed.message_area.height > 0, "the commit box is drawn");
        assert!(
            boxed.list.y + boxed.list.height <= body.bottom() - boxed.message_area.height,
            "the list ends above the box: list {:?}, box {:?}",
            boxed.list,
            boxed.message_area
        );
        // With no box, the list ends at the bottom whatever the blank row did.
        let mut plain = sample_view();
        {
            let status = plain.status.as_mut().expect("status");
            status.changed.clear();
            status.untracked.clear();
            status.staged.clear();
            status.ahead = 0;
            status.behind = 0;
        }
        plain.waiting = Waiting::default();
        let mut buf = Buffer::empty(body);
        plain.draw_changes(body, &mut canvas(&mut buf, &theme));
        assert_eq!(plain.message_area.height, 0);
        assert!(
            plain.list.y + plain.list.height <= body.bottom(),
            "the list ends at the bottom: {:?}",
            plain.list
        );
        // A read that is not shown changes nothing on screen.
        settle(&mut plain);
    }
}
