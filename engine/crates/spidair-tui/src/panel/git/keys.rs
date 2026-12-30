//! The Git tab's keys and the operator's writes: the cursor, the row actions, the boxes and the confirm.

use std::sync::mpsc;
use std::thread;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::view::BOX_HEIGHT;
use super::{Choice, Confirm, GitView, Group, Row, act, branches, status};
use crate::overlay::git_commit::{BoxKey, GitBox, Target as BoxTarget, Verb as BoxVerb};
use crate::panel::side::ViewRequest;

// The state machine, the rows, the keys and the writes.
impl GitView {
    /// The row under the cursor.
    pub(super) fn current(&self) -> Option<Row> {
        self.rows().get(self.cursor).copied()
    }

    /// Moves the cursor to the next target row up (`down` false) or down.
    pub(super) fn move_cursor(&mut self, down: bool) -> bool {
        let rows = self.rows();
        let allowed: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| self.target(row))
            .map(|(index, _)| index)
            .collect();
        let found = if down {
            allowed.into_iter().find(|&index| index > self.cursor)
        } else {
            allowed.into_iter().rev().find(|&index| index < self.cursor)
        };
        match found {
            Some(index) => {
                self.cursor = index;
                self.follow = true;
                true
            }
            None => false,
        }
    }

    /// Puts the cursor on `row`, if it is there.
    pub(super) fn select(&mut self, row: Row) {
        if let Some(index) = self.rows().iter().position(|other| *other == row) {
            self.cursor = index;
            self.follow = true;
        }
    }

    /// The paths of a group's entries: what `space` on its header acts on (both names of a renamed file).
    pub(super) fn paths(&self, group: Group) -> Vec<String> {
        self.shown(group)
            .into_iter()
            .flat_map(|index| self.entry_paths(group, index))
            .collect()
    }

    /// The paths a stage or an unstage of one row takes: the file, and the name it had before a rename.
    fn entry_paths(&self, group: Group, index: usize) -> Vec<String> {
        self.entry(group, index)
            .map(|entry| std::iter::once(&entry.path).chain(&entry.from).cloned().collect())
            .unwrap_or_default()
    }

    /// `space`: stage an untracked or changed row, unstage a staged one, and take a whole group from its header.
    pub(super) fn act_on_cursor(&mut self) -> bool {
        match self.current() {
            Some(Row::Header(Group::Staged)) => self.unstage(self.paths(Group::Staged)),
            Some(Row::Header(group)) => self.stage(self.paths(group)),
            Some(Row::Stashes) => self.start(Some(act::Act::StashPush)),
            Some(Row::File { group, index }) => {
                let paths = self.entry_paths(group, index);
                match group {
                    Group::Staged => self.unstage(paths),
                    Group::Changed | Group::Untracked => self.stage(paths),
                }
            }
            _ => false,
        }
    }

    /// Stages `paths` (nothing to stage is not a failure).
    pub(super) fn stage(&mut self, paths: Vec<String>) -> bool {
        if paths.is_empty() {
            return false;
        }
        self.start(Some(act::Act::Stage(paths)))
    }

    /// Unstages `paths`.
    pub(super) fn unstage(&mut self, paths: Vec<String>) -> bool {
        if paths.is_empty() {
            return false;
        }
        self.start(Some(act::Act::Unstage(paths)))
    }

    /// Starts a write, unless one is already in flight: one at a time, and the button says `working…`.
    pub(super) fn start(&mut self, act: Option<act::Act>) -> bool {
        let Some(act) = act else {
            return false;
        };
        if self.running.is_some() {
            return self.say_busy();
        }
        // `git init` runs in the folder the empty state names; every other write in the repository the status read.
        let repo = match act {
            act::Act::Init => self.outside.clone(),
            _ => self.status.as_ref().map(|status| status.repo.clone()),
        };
        let Some(repo) = repo else {
            self.error = Some("nothing is read yet: no repository to write to".to_owned());
            return true;
        };
        self.start_in(repo, act)
    }

    /// Says which write is in the way, so a key or a confirmed question is not dropped without a word.
    pub(super) fn say_busy(&mut self) -> bool {
        if let Some(running) = &self.running {
            self.warning = Some(format!(
                "git {} is still running: try again when it is done",
                running.name()
            ));
        }
        true
    }

    /// Starts `act` in `repo`. Only for a caller that knows no write runs.
    pub(super) fn start_in(&mut self, repo: std::path::PathBuf, act: act::Act) -> bool {
        self.error = None;
        self.warning = None;
        self.commit = None;
        act::spawn(repo, act.clone(), self.done_tx.clone());
        self.running = Some(act);
        true
    }

    /// `c`: the commit message box takes the keys.
    pub(super) fn open_commit(&mut self) -> bool {
        if self.status.is_none() {
            return false;
        }
        self.message_focus = true;
        true
    }

    /// The row under the commit box's editor: what the commit takes, or the commit that just landed.
    pub(super) fn message_status(&self) -> String {
        if let Some(commit) = &self.commit {
            return format!("✓ committed {} {}", commit.hash, commit.subject);
        }
        let Some(status) = &self.status else {
            return String::new();
        };
        format!(
            "{} staged · {} changed · on {} ↑{} ↓{}",
            status.staged.len(),
            status.changed_files(),
            status.branch,
            status.ahead,
            status.behind
        )
    }

    /// `P`/`p`: the push or the pull box, whose summary is read on a thread of its own.
    pub(super) fn open_transfer(&mut self, verb: BoxVerb) -> bool {
        let Some(status) = &self.status else {
            return false;
        };
        let remote = self
            .branches
            .as_ref()
            .map_or_else(|| "origin".to_owned(), |all| all.push_remote(&status.branch));
        let target = BoxTarget {
            from: status.branch.clone(),
            to: status
                .upstream
                .clone()
                .unwrap_or_else(|| format!("{remote}/{}", status.branch)),
        };
        self.boxed = Some(GitBox::transfer(verb, target));
        let (tx, rx) = mpsc::channel();
        let repo = status.repo.clone();
        let upstream = status.upstream.clone();
        let toward = match verb {
            BoxVerb::Pull => status::Toward::Pull,
            BoxVerb::Push | BoxVerb::Commit => status::Toward::Push,
        };
        thread::spawn(move || {
            let _ = tx.send(status::summary(&repo, toward, upstream.as_deref()));
        });
        self.summary = Some(rx);
        true
    }

    /// `b`: the cursor goes to the branch tree, on the current branch when there is one.
    pub(super) fn focus_tree(&mut self) -> bool {
        self.keep_rows_cursor();
        self.branches_focus = true;
        let rows = self.rows();
        let current = self.branches.as_ref().and_then(branches::Branches::current);
        let found = current
            .and_then(|index| rows.iter().position(|row| *row == Row::Branch(index)))
            .or_else(|| rows.iter().position(|row| row.tree()));
        match found {
            Some(index) => {
                self.cursor = index;
                self.follow = true;
                true
            }
            None => false,
        }
    }

    /// `l`/`enter` on a remote group row: expands or collapses that remote.
    pub(super) fn toggle_remote(&mut self) -> bool {
        let Some(Row::Origin { remote }) = self.current() else {
            return false;
        };
        if !self.remote_open.remove(&remote) {
            self.remote_open.insert(remote);
        }
        true
    }

    /// `g`/`enter` in the branch tree: switch to the branch under the cursor, when it is another local one.
    pub(super) fn switch_branch(&mut self) -> bool {
        let Some(Row::Branch(index)) = self.current() else {
            return false;
        };
        self.branch_name(index).is_some_and(|name| self.checkout(name))
    }

    /// `enter`: opens the file in the main view with its changes marked, or acts on the branch tree.
    pub(super) fn enter(&mut self) -> bool {
        match self.current() {
            Some(Row::Origin { .. }) => self.toggle_remote(),
            Some(Row::Branch(index)) => self.branch_name(index).is_some_and(|name| self.show_branch(name)),
            Some(Row::Remote { remote, index }) => self
                .remote_branch(remote, index)
                .is_some_and(|name| self.show_branch(name)),
            Some(Row::Stash(index)) => self.open_stash_menu(index, self.row_position()),
            Some(Row::Repo(index)) => self.pick_repo(index),
            Some(Row::File { group, index }) => self.open_file(group, index),
            _ => false,
        }
    }

    /// `enter` on a repository row: the tab shows that repository from now on (for the session).
    pub(super) fn pick_repo(&mut self, index: usize) -> bool {
        let Some(repo) = self.repos.get(index).cloned() else {
            return false;
        };
        self.picked = Some(repo);
        self.repo_list_open = false;
        self.refresh();
        true
    }

    /// `R`: the list of repositories below the active folder, with the cursor on its first row.
    pub(super) fn open_repo_list(&mut self) -> bool {
        self.leave_panes();
        self.repo_list_open = true;
        self.rescan = true;
        self.cursor = 0;
        self.scroll = 0;
        self.follow = true;
        self.refresh();
        true
    }

    /// `I` in the empty state: `git init` in the folder it names, after the confirm box says yes.
    pub(super) fn init_here(&mut self) -> bool {
        let Some(dir) = self.outside.clone() else {
            return false;
        };
        self.confirm = Some(Confirm {
            question: format!("make a git repository in {}", dir.display()),
            options: vec![Choice {
                key: 'y',
                label: "runs git init",
                act: act::Act::Init,
            }],
        });
        true
    }

    /// The name of local branch `index`, as the branch tree lists it.
    pub(super) fn branch_name(&self, index: usize) -> Option<String> {
        self.branches
            .as_ref()
            .and_then(|all| all.local.get(index))
            .map(|branch| branch.name.clone())
    }

    /// The name of remote branch `index` of remote `remote` (`origin/main`), as git lists it.
    pub(super) fn remote_branch(&self, remote: usize, index: usize) -> Option<String> {
        self.branches
            .as_ref()
            .and_then(|all| all.remotes.get(remote))
            .and_then(|group| group.branches.get(index))
            .cloned()
    }

    /// Asks the app to open the whole file of a file row with its changes marked.
    fn open_file(&mut self, group: Group, index: usize) -> bool {
        let Some(entry) = self.entry(group, index) else {
            return false;
        };
        let Some(repo) = self.status.as_ref().map(|status| status.repo.clone()) else {
            return false;
        };
        self.request = Some(ViewRequest::OpenMarked {
            path: repo.join(&entry.path),
        });
        true
    }

    /// `esc`: out of the branch tree, or out of the view (the panel then unfocuses).
    pub(super) fn leave(&mut self) -> bool {
        if self.repo_list_open {
            self.repo_list_open = false;
            self.cursor = 0;
            self.refresh();
            return true;
        }
        if self.branches_focus {
            self.branches_focus = false;
            self.back_to_rows();
            return true;
        }
        false
    }

    /// A key while the filter row has the keys: typing filters, `enter` keeps the filter, `esc` drops it.
    pub(super) fn typing_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => {
                self.filter.clear();
                self.typing = false;
                true
            }
            KeyCode::Enter => {
                self.typing = false;
                self.cursor = 0;
                self.follow = true;
                true
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.cursor = 0;
                true
            }
            KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL.union(KeyModifiers::ALT)) => {
                self.filter.push(c);
                self.cursor = 0;
                true
            }
            _ => false,
        }
    }

    /// A key while a box is open: the box takes it, and what it asks for is the app's box to run.
    /// `x`: asks before discarding the file under the cursor, every changed file of the group header, or the untracked
    /// files (deleted). Only the working tree's own changes are asked about, so a staged file is not discarded here.
    pub(super) fn discard(&mut self) -> bool {
        let (act, question) = match self.current() {
            Some(Row::File { group, index }) => {
                let Some(path) = self.entry(group, index).map(|entry| entry.path.clone()) else {
                    return false;
                };
                match group {
                    Group::Changed => (
                        act::Act::Discard(vec![path.clone()]),
                        format!("discard the changes to {path}"),
                    ),
                    Group::Untracked if nested_repo(&path) => return self.refuse_nested(&path),
                    Group::Untracked => (act::Act::Clean(vec![path.clone()]), format!("delete untracked {path}")),
                    Group::Staged => return false,
                }
            }
            Some(Row::Header(Group::Changed)) => {
                let paths = self.paths(Group::Changed);
                let question = format!("discard the changes to all {} files", paths.len());
                if paths.is_empty() {
                    return false;
                }
                (act::Act::Discard(paths), question)
            }
            Some(Row::Header(Group::Untracked)) => {
                let (nested, paths): (Vec<_>, Vec<_>) = self
                    .paths(Group::Untracked)
                    .into_iter()
                    .partition(|path| nested_repo(path));
                let question = format!("delete all {} untracked files", paths.len());
                if paths.is_empty() {
                    return nested.first().is_some_and(|path| self.refuse_nested(path));
                }
                (act::Act::Clean(paths), question)
            }
            _ => return false,
        };
        self.confirm = Some(Confirm {
            question,
            options: vec![Choice {
                key: 'y',
                label: "confirms",
                act,
            }],
        });
        true
    }

    /// `git clean -f` leaves a repository inside this one alone and says nothing: the red row does.
    fn refuse_nested(&mut self, path: &str) -> bool {
        self.error = Some(format!("{path} is a git repository of its own: not deleted from here"));
        true
    }

    /// A key while the confirm box is up: `y` or `enter` runs the write, `n` or `esc` drops it, anything else is held.
    pub(super) fn confirm_key(&mut self, key: KeyEvent) -> bool {
        let Some(confirm) = &self.confirm else {
            return true;
        };
        // A chord is not the letter: ctrl+c does not pick the choice `c`.
        if key.modifiers.intersects(KeyModifiers::CONTROL.union(KeyModifiers::ALT)) {
            return true;
        }
        let index = match key.code {
            KeyCode::Char('n') | KeyCode::Esc => {
                self.confirm = None;
                return true;
            }
            // A single question takes `enter` as its yes; a question with choices names each key.
            KeyCode::Enter if confirm.options.len() == 1 => 0,
            KeyCode::Char(c) => match confirm.options.iter().position(|choice| choice.key == c) {
                Some(index) => index,
                None => return true,
            },
            _ => return true,
        };
        // The question stays up: its answer cannot run yet.
        if self.running.is_some() {
            return self.say_busy();
        }
        let Some(mut confirm) = self.confirm.take() else {
            return true;
        };
        let choice = confirm.options.swap_remove(index);
        self.start(Some(choice.act))
    }

    /// `home`/`end`: the first or the last row the cursor may stand on.
    pub(super) fn jump_cursor(&mut self, top: bool) -> bool {
        let rows = self.rows();
        let found = if top {
            rows.iter().position(|row| row.selectable())
        } else {
            rows.iter().rposition(|row| row.selectable())
        };
        let Some(at) = found else {
            return false;
        };
        self.cursor = at;
        self.follow = true;
        true
    }

    /// A key of the push or pull box: `esc` cancels it, `enter` runs it.
    pub(super) fn box_key(&mut self, key: KeyEvent) -> bool {
        let Some(boxed) = &mut self.boxed else {
            return false;
        };
        match boxed.on_key(key) {
            BoxKey::Cancel => {
                self.boxed = None;
                true
            }
            BoxKey::Submit | BoxKey::SubmitAndPush => self.submit_transfer(),
            BoxKey::Used => true,
            BoxKey::Ignored => false,
        }
    }

    /// A key while the commit message box has the keys: `esc` leaves it (the message stays), `enter` commits,
    /// `ctrl+enter` commits and pushes; the rest edits the message.
    pub(super) fn message_key(&mut self, key: KeyEvent) -> bool {
        match self.message.on_key(key) {
            BoxKey::Cancel => {
                self.message_focus = false;
                true
            }
            // While another write runs neither key starts anything, so neither may leave a push for a later commit.
            verb @ (BoxKey::Submit | BoxKey::SubmitAndPush) => {
                if self.running.is_none() {
                    self.push_after_commit = verb == BoxKey::SubmitAndPush;
                }
                self.submit_commit()
            }
            BoxKey::Used | BoxKey::Ignored => true,
        }
    }

    /// The commit message's write, started as the one write in flight; a commit needs a message (or an amend).
    pub(super) fn submit_commit(&mut self) -> bool {
        if self.running.is_some() {
            return self.say_busy();
        }
        let message = self.message.message().trim().to_owned();
        let (amend, signoff) = self.message.options();
        if message.is_empty() && !amend {
            self.push_after_commit = false;
            self.message.set_error("a commit needs a message".to_owned());
            return true;
        }
        if self.start(Some(act::Act::Commit {
            message,
            amend,
            signoff,
        })) {
            self.message.set_working(true);
        }
        true
    }

    /// The push or pull box's verb, started as the one write in flight.
    pub(super) fn submit_transfer(&mut self) -> bool {
        if self.running.is_some() {
            return self.say_busy();
        }
        let Some(boxed) = &self.boxed else {
            return false;
        };
        let act = match boxed.verb() {
            BoxVerb::Pull => act::Act::Pull,
            BoxVerb::Push | BoxVerb::Commit => act::Act::Push,
        };
        if self.start(Some(act))
            && let Some(boxed) = &mut self.boxed
        {
            boxed.set_working(true);
        }
        true
    }

    /// `+` and `-`: the commit box grows or shrinks by `delta` rows, within its bounds (see `view::box_height`).
    pub(super) fn resize_box(&mut self, delta: i32) -> bool {
        let current = i32::from(self.box_rows.max(BOX_HEIGHT));
        self.box_rows = u16::try_from((current + delta).max(i32::from(BOX_HEIGHT))).unwrap_or(u16::MAX);
        true
    }

    /// `a`: stage everything.
    pub(super) fn stage_all(&mut self) -> bool {
        self.start(Some(act::Act::StageAll))
    }

    /// `u`: unstage everything staged.
    pub(super) fn unstage_all(&mut self) -> bool {
        self.start(Some(act::Act::UnstageAll))
    }
}

/// Whether an untracked path is a repository of its own: git lists it as one folder (`vendor/lib/`), not by its files.
fn nested_repo(path: &str) -> bool {
    path.ends_with('/')
}

impl GitView {
    /// The plain letter keys of the tab (the ones with no modifier).
    pub(super) fn char_key(&mut self, c: char) -> bool {
        // The repository pane has no rows to act on: only its own keys answer, the rest are not the tab's.
        if self.repo_mode() {
            match c {
                'j' => self.move_cursor(true),
                'k' => self.move_cursor(false),
                'I' => self.init_here(),
                'R' => self.open_repo_list(),
                'r' => self.reload(),
                _ => return false,
            };
            return true;
        }
        match c {
            'j' => self.move_cursor(true),
            'k' => self.move_cursor(false),
            'o' => self.enter(),
            'a' => self.stage_all(),
            'u' => self.unstage_all(),
            'c' => self.open_commit(),
            'P' => self.open_transfer(BoxVerb::Push),
            'p' => self.open_transfer(BoxVerb::Pull),
            'b' => self.focus_tree(),
            'g' => self.focus_graph(),
            '+' => self.resize_box(1),
            '-' => self.resize_box(-1),
            'F' => self.cycle_filter(),
            'S' => self.switch_branch(),
            'm' => self.open_menu_at_cursor(),
            'B' => self.open_picker(),
            'R' => self.open_repo_list(),
            'f' => self.start(Some(act::Act::Fetch)),
            'x' => self.discard(),
            'l' => self.toggle_remote(),
            'r' => self.reload(),
            '/' => {
                self.typing = true;
                true
            }
            _ => return false,
        };
        true
    }

    /// `r`: reads the repository again.
    fn reload(&mut self) -> bool {
        self.refresh();
        true
    }
}
