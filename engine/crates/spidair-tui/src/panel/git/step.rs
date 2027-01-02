//! The next step of the Git tab: what the repository waits for, said in words above the list, and the one button that
//! does it. The label, the key and the action follow the repository:
//!
//! | State | Text | Button |
//! |---|---|---|
//! | changes, some staged | `2 files ready` | `Commit 2 files` |
//! | changes, none staged | `3 files changed` | `Commit all 3` (asks first) |
//! | clean, ahead | `2 commits to push to origin` | `Push 2 commits` |
//! | clean, not published | `branch is only on this PC` | `Publish branch` |
//! | clean, behind | `1 commit to pull from origin` | `Pull 1 commit` |
//! | ahead and behind | `both sides have new commits` | none: the text says what to do |
//! | clean, level | `up to date with origin` | none |
//!
//! The states without a step (a conflict, no remote, no branch, no commit) have no button either and say the way out.
//! The button never writes to a remote by itself: a push, a publish and a pull open their box, which `enter` confirms.
//!
//! The commit button is in the commit box; the others stand under the list as its last row ([`Row::Step`]).

use ratatui::layout::Rect;
use ratatui::style::Style;
use unicode_width::UnicodeWidthStr;

use super::view::{Canvas, wrap_words};
use super::waiting::{Commits, Head};
use super::{GitView, Group, Row, act, status};
use crate::overlay::git_commit::Verb as BoxVerb;
use crate::theme::Token;

/// Columns a commit's subject keeps before its age is dropped to make room for it.
const SUBJECT_MIN: usize = 16;

/// One side of the branch and its upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    /// The commits a push would send.
    Push,
    /// The commits a pull would bring.
    Pull,
}

/// What the repository waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// Files are staged: commit them.
    Commit(usize),
    /// Files are changed and none is staged: commit all of them, after a question.
    CommitAll(usize),
    /// Files with a conflict: nothing can be committed.
    Conflicts(usize),
    /// Commits wait for a push.
    Push(usize),
    /// No remote has the branch: publish it.
    Publish,
    /// The same, in a repository without a remote.
    NoRemote,
    /// Commits wait for a pull.
    Pull(usize),
    /// Both sides have commits the other lacks.
    Both,
    /// Nothing waits.
    Level,
    /// No branch is checked out.
    Detached,
    /// The branch has no commit yet.
    Unborn,
}

/// `1 commit`, `2 commits`.
pub(super) fn counted(count: usize, one: &str) -> String {
    format!("{count} {one}{}", if count == 1 { "" } else { "s" })
}

impl Step {
    /// The button: its label, and the key that does the same.
    pub(super) fn button(self) -> Option<(String, char)> {
        match self {
            Self::Commit(files) => Some((format!("Commit {}", counted(files, "file")), 'c')),
            Self::CommitAll(1) => Some(("Commit 1 file".to_owned(), 'c')),
            Self::CommitAll(files) => Some((format!("Commit all {files}"), 'c')),
            Self::Push(commits) => Some((format!("Push {}", counted(commits, "commit")), 'P')),
            Self::Publish => Some(("Publish branch".to_owned(), 'P')),
            Self::Pull(commits) => Some((format!("Pull {}", counted(commits, "commit")), 'p')),
            Self::Conflicts(_) | Self::NoRemote | Self::Both | Self::Level | Self::Detached | Self::Unborn => None,
        }
    }

    /// Whether the step is a commit: its button is in the commit box.
    pub(super) fn commits(self) -> bool {
        matches!(self, Self::Commit(_) | Self::CommitAll(_))
    }
}

impl GitView {
    /// The next step, once a status is read.
    pub(super) fn step(&self) -> Option<Step> {
        let status = self.status.as_ref()?;
        let conflicts = self.conflicts().count();
        let files = status.changed_files();
        if conflicts > 0 {
            return Some(Step::Conflicts(conflicts));
        }
        if !status.staged.is_empty() {
            return Some(Step::Commit(status.staged.len()));
        }
        if files > 0 {
            return Some(Step::CommitAll(files));
        }
        let count = |commits: u32| usize::try_from(commits).unwrap_or(usize::MAX);
        Some(match self.waiting.head {
            Head::Detached => Step::Detached,
            Head::Unborn => Step::Unborn,
            Head::Branch if self.unpublished() => match self.waiting.remote {
                Some(_) => Step::Publish,
                None => Step::NoRemote,
            },
            Head::Branch => match (count(status.ahead), count(status.behind)) {
                (0, 0) => Step::Level,
                (ahead, 0) => Step::Push(ahead),
                (0, behind) => Step::Pull(behind),
                _ => Step::Both,
            },
        })
    }

    /// The files with a conflict.
    pub(super) fn conflicts(&self) -> impl Iterator<Item = &status::Entry> {
        self.entries(Group::Changed).iter().filter(|entry| entry.letter == 'U')
    }

    /// Whether the branch has something no remote has under its name: no upstream, or commits that `git push` would not
    /// send there.
    pub(super) fn unpublished(&self) -> bool {
        self.waiting.head == Head::Branch
            && self.waiting.apart
            && self
                .status
                .as_ref()
                .is_some_and(|status| status.upstream.is_none() || status.ahead > 0)
    }

    /// The other side as the words name it: the remote when the branch has the same name there, else the whole upstream.
    fn other_side(&self) -> &str {
        let Some(status) = &self.status else {
            return "";
        };
        let upstream = status.upstream.as_deref().unwrap_or("its remote");
        upstream
            .strip_suffix(status.branch.as_str())
            .and_then(|remote| remote.strip_suffix('/'))
            .filter(|remote| !remote.is_empty())
            .unwrap_or(upstream)
    }

    /// The state in words, above the list.
    pub(super) fn state_text(&self) -> String {
        let Some(step) = self.step() else {
            return String::new();
        };
        match step {
            Step::Commit(files) => format!("{} ready", counted(files, "file")),
            Step::CommitAll(files) => format!("{} changed", counted(files, "file")),
            Step::Conflicts(1) => "1 file has a conflict".to_owned(),
            Step::Conflicts(files) => format!("{files} files have a conflict"),
            Step::Push(commits) => format!("{} to push to {}", counted(commits, "commit"), self.other_side()),
            Step::Publish if self.waiting.known => {
                format!("branch does not follow {} yet", self.publish_target())
            }
            Step::Publish | Step::NoRemote => "branch is only on this PC".to_owned(),
            Step::Pull(commits) => format!("{} to pull from {}", counted(commits, "commit"), self.other_side()),
            Step::Both => "both sides have new commits".to_owned(),
            Step::Level => format!("up to date with {}", self.other_side()),
            Step::Detached => "no branch is checked out".to_owned(),
            Step::Unborn => "no commit yet".to_owned(),
        }
    }

    /// `origin/feat/x`: where an unpublished branch goes.
    pub(super) fn publish_target(&self) -> String {
        let branch = self.status.as_ref().map_or("", |status| status.branch.as_str());
        let remote = self.waiting.remote.as_deref().unwrap_or("origin");
        format!("{remote}/{branch}")
    }

    /// What to do where no button does it, or what the button will do where its name does not say.
    fn advice(&self) -> Option<String> {
        Some(match self.step()? {
            Step::Conflicts(_) => "Open the file, choose the lines to keep, then stage it with space.".to_owned(),
            Step::Both => "Pull is fast-forward only here. To join the two, run git pull --rebase in a terminal or \
                           ask the agent, then push."
                .to_owned(),
            Step::NoRemote => "There is no remote to publish it to. Add one: git remote add origin <url>".to_owned(),
            Step::Publish => format!("Publish sends it to {}.", self.publish_target()),
            Step::Level => "Nothing to commit, push or pull. f looks for new commits.".to_owned(),
            Step::Detached => "You are on a single commit. B goes to a branch.".to_owned(),
            Step::Unborn => "Add a file, then commit it here.".to_owned(),
            Step::Commit(_) | Step::CommitAll(_) | Step::Push(_) | Step::Pull(_) => return None,
        })
    }

    /// The commits of one side.
    pub(super) fn side(&self, side: Side) -> &Commits {
        match side {
            Side::Push => &self.waiting.push,
            Side::Pull => &self.waiting.pull,
        }
    }

    /// The rows of the commits that wait, under a blank row when `below` says the list has rows above them.
    pub(super) fn waiting_rows(&self, below: bool) -> Vec<Row> {
        let mut rows = Vec::new();
        for side in [Side::Push, Side::Pull] {
            let commits = self.side(side);
            let shown: Vec<Row> = commits
                .listed
                .iter()
                .enumerate()
                .filter(|(_, commit)| self.matches(&commit.subject) || self.matches(&commit.short))
                .map(|(index, _)| Row::Commit { side, index })
                .collect();
            if shown.is_empty() {
                continue;
            }
            if below || !rows.is_empty() {
                rows.push(Row::Blank);
            }
            rows.push(Row::Waiting(side));
            rows.extend(shown);
            if commits.count > commits.listed.len() {
                rows.push(Row::More(side));
            }
        }
        rows
    }

    /// The key a side's heading names: only where the button does something else first and git would take the push or pull.
    pub(super) fn side_key(&self, side: Side) -> Option<&'static str> {
        let status = self.status.as_ref()?;
        if !self.step()?.commits() {
            return None;
        }
        match side {
            Side::Push if self.unpublished() => self.waiting.remote.as_ref().map(|_| "P publish"),
            Side::Push => (status.behind == 0).then_some("P push"),
            Side::Pull => (status.ahead == 0).then_some("p pull"),
        }
    }

    /// The button: `enter` or a click on it, and its key.
    pub(super) fn run_step(&mut self) -> bool {
        match self.step() {
            Some(Step::Commit(_) | Step::CommitAll(_)) => self.press_commit(),
            Some(Step::Push(_) | Step::Publish) => self.open_transfer(BoxVerb::Push),
            Some(Step::Pull(_)) => self.open_transfer(BoxVerb::Pull),
            _ => false,
        }
    }

    /// What a push of the checked-out branch runs: `git push`, or the publish of a branch that has no place there yet.
    pub(super) fn push_act(&self) -> act::Act {
        match (&self.waiting.remote, &self.status) {
            (Some(remote), Some(status)) if self.waiting.apart && self.waiting.head == Head::Branch => {
                act::Act::PushBranch {
                    remote: remote.clone(),
                    branch: status.branch.clone(),
                    set_upstream: true,
                }
            }
            _ => act::Act::Push,
        }
    }

    /// The lines above the list: the state, what the last action did, and what to do about the state. `most` is how many fit; the
    /// advice goes first when they do not.
    fn head_lines(&self, width: u16, most: usize) -> Vec<(String, Token)> {
        let room = usize::from(width);
        let state = self.state_text();
        if state.is_empty() {
            return Vec::new();
        }
        let token = match self.step() {
            Some(Step::Conflicts(_) | Step::Both) => Token::Warning,
            _ => Token::Text,
        };
        let results = self.result_lines(width);
        let mut lines: Vec<(String, Token)> = wrap_words(&state, room, 2)
            .into_iter()
            .map(|line| (line, token))
            .collect();
        let advice = self.advice().map_or_else(Vec::new, |text| wrap_words(&text, room, 5));
        lines.extend(results.into_iter().map(|line| (line, Token::Success)));
        if lines.len() + advice.len() <= most {
            lines.extend(advice.into_iter().map(|line| (line, Token::Dim)));
        }
        lines.truncate(most);
        lines
    }

    /// Draws the lines above the list at the top of `area` and returns how many rows they took.
    pub(super) fn draw_state(&self, area: Rect, canvas: &mut Canvas<'_>) -> u16 {
        // A low column keeps rows for the list and its button.
        let most = usize::from(area.height.saturating_sub(4).max(area.height.min(1)));
        let lines = self.head_lines(area.width, most);
        let mut y = area.y;
        for (line, token) in &lines {
            let room = usize::from(area.width);
            canvas.buf.set_stringn(area.x, y, line, room, canvas.theme.fg(*token));
            y = y.saturating_add(1);
        }
        y.saturating_sub(area.y)
    }

    /// What the last action did, one or two rows each: the commit that landed and the push after it are two.
    pub(super) fn result_lines(&self, width: u16) -> Vec<String> {
        let mark = if self.icons == crate::prompt_frame::icons::IconMode::Ascii {
            "+"
        } else {
            "✓"
        };
        let committed = self
            .commit
            .as_ref()
            .map(|commit| format!("Committed {} {}", commit.hash, commit.subject));
        committed
            .iter()
            .chain(&self.news.note)
            .flat_map(|text| wrap_words(&format!("{mark} {text}"), usize::from(width), 2))
            .collect()
    }

    /// Draws the button `[ Push 2 commits  P ]` at the left of `rect` and keeps its place for the mouse; `working…` while a
    /// write runs.
    pub(super) fn draw_step(&mut self, rect: Rect, canvas: &mut Canvas<'_>) {
        let Some((label, key)) = self.step().and_then(Step::button) else {
            return;
        };
        if rect.height == 0 {
            return;
        }
        if self.current() == Some(Row::Step) {
            canvas.buf.set_style(rect, canvas.theme.bg(Token::SelectedBg));
        }
        let room = usize::from(rect.width);
        if self.running.is_some() {
            canvas
                .buf
                .set_stringn(rect.x, rect.y, "working…", room, canvas.theme.fg(Token::Dim));
            return;
        }
        let whole = format!("[ {label}  {key} ]");
        // Too narrow for its key: the label alone says more than half a key.
        let text = if whole.width() <= room {
            whole
        } else {
            format!("[ {label} ]")
        };
        canvas
            .buf
            .set_stringn(rect.x, rect.y, &text, room, canvas.theme.filled(Token::Accent));
        let wide = u16::try_from(text.width()).unwrap_or(u16::MAX).min(rect.width);
        self.button = Rect::new(rect.x, rect.y, wide, 1);
    }

    /// The heading of a side, `TO PUSH (2)`, with the key at its right edge where the button is about something else.
    pub(super) fn draw_side(&self, side: Side, rect: Rect, base: Style, canvas: &mut Canvas<'_>) {
        let name = match side {
            Side::Push => "TO PUSH",
            Side::Pull => "TO PULL",
        };
        let text = format!("{name} ({})", self.side(side).count);
        let room = usize::from(rect.width);
        canvas
            .buf
            .set_stringn(rect.x, rect.y, &text, room, base.patch(canvas.theme.fg(Token::Muted)));
        if let Some(key) = self.side_key(side)
            && room > text.width() + key.width() + 1
        {
            let x = rect.right().saturating_sub(u16::try_from(key.width()).unwrap_or(0));
            canvas
                .buf
                .set_stringn(x, rect.y, key, key.width(), base.patch(canvas.theme.fg(Token::Dim)));
        }
    }

    /// A commit that waits: `  f98d284  add HSTS header`, its age at the right edge where the subject keeps enough room.
    pub(super) fn draw_commit(&self, side: Side, index: usize, rect: Rect, base: Style, canvas: &mut Canvas<'_>) {
        let Some(commit) = self.side(side).listed.get(index) else {
            return;
        };
        let theme = canvas.theme;
        let age = status::age_label(commit.when, status::now_secs());
        let used = 2 + commit.short.width() + 2;
        let whole = usize::from(rect.width).saturating_sub(used);
        let beside = whole.saturating_sub(age.width() + 1);
        let aged = beside >= SUBJECT_MIN;
        let room = if aged { beside } else { whole };
        let at = |column: usize| rect.x.saturating_add(u16::try_from(column).unwrap_or(u16::MAX));
        let right = usize::from(rect.width).saturating_sub(age.width());
        let buf = &mut *canvas.buf;
        let most = usize::from(rect.width).saturating_sub(2);
        buf.set_stringn(at(2), rect.y, &commit.short, most, base.patch(theme.fg(Token::Muted)));
        if room == 0 {
            return;
        }
        let subject = super::view::fit_right(&commit.subject, room);
        buf.set_stringn(at(used), rect.y, &subject, room, base.patch(theme.fg(Token::Text)));
        if aged {
            buf.set_stringn(at(right), rect.y, &age, age.width(), base.patch(theme.fg(Token::Dim)));
        }
    }

    /// The last row of a side with more commits than it lists.
    pub(super) fn draw_more(&self, side: Side, rect: Rect, canvas: &mut Canvas<'_>) {
        let commits = self.side(side);
        let text = format!("  … {} more", commits.count.saturating_sub(commits.listed.len()));
        canvas.buf.set_stringn(
            rect.x,
            rect.y,
            &text,
            usize::from(rect.width),
            canvas.theme.fg(Token::Dim),
        );
    }
}

#[cfg(test)]
mod step_head_tests {
    use super::super::status::Entry;
    use super::super::tests::sample_view;
    use super::super::waiting::{Head as WHead, Waiting};
    use super::*;

    fn entry(letter: char, path: &str) -> Entry {
        Entry {
            letter,
            path: path.to_owned(),
            from: None,
            added: None,
            removed: None,
        }
    }

    #[test]
    fn conflicts_and_both_sides_are_written_in_the_warning_colour() {
        let mut conflict = sample_view();
        conflict.status.as_mut().expect("status").changed = vec![entry('U', "a.txt")];
        let lines = conflict.head_lines(60, 10);
        assert!(
            lines.first().is_some_and(|(_, token)| *token == Token::Warning),
            "a conflict is a warning: {lines:?}"
        );
        let mut both = sample_view();
        {
            let status = both.status.as_mut().expect("status");
            status.changed.clear();
            status.untracked.clear();
            status.staged.clear();
            status.ahead = 2;
            status.behind = 1;
        }
        both.waiting = Waiting {
            head: WHead::Branch,
            apart: false,
            ..Waiting::default()
        };
        assert_eq!(both.step(), Some(Step::Both));
        let lines = both.head_lines(60, 10);
        assert!(
            lines.first().is_some_and(|(_, token)| *token == Token::Warning),
            "both sides is a warning: {lines:?}"
        );
    }

    #[test]
    fn the_advice_is_kept_while_the_state_and_advice_fit_together() {
        let mut view = sample_view();
        {
            let status = view.status.as_mut().expect("status");
            status.changed.clear();
            status.untracked.clear();
            status.staged.clear();
            status.ahead = 0;
            status.behind = 0;
        }
        view.waiting = Waiting {
            head: WHead::Branch,
            apart: false,
            ..Waiting::default()
        };
        let Some((width, state, advice)) = (4..=25).find_map(|width| {
            let all = view.head_lines(width, 1000);
            let state = all.iter().filter(|(_, token)| *token == Token::Text).count();
            let advice = all.iter().filter(|(_, token)| *token == Token::Dim).count();
            (state > 1 && advice > 1 && state * advice > state + advice).then_some((width, state, advice))
        }) else {
            panic!("no width wraps both the state and the advice into several lines");
        };
        let fit = view.head_lines(width, state + advice);
        assert_eq!(
            fit.iter().filter(|(_, token)| *token == Token::Dim).count(),
            advice,
            "at {width} columns the state ({state}) and advice ({advice}) fit together"
        );
        let tight = view.head_lines(width, state + advice - 1);
        assert!(
            tight.iter().all(|(_, token)| *token != Token::Dim),
            "one row short: the advice goes whole"
        );
    }
}
