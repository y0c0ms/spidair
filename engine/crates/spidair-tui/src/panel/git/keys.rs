//! The Git tab's keys and the operator's writes: the cursor, the row actions, the boxes and the confirm.

use std::sync::mpsc;
use std::thread;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::step::{Side, counted};
use super::view::BOX_HEIGHT;
use super::waiting::Head;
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
            Some(Row::Step) => self.run_step(),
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
        self.news = super::said::News::default();
        act::spawn(repo, act.clone(), self.done_tx.clone());
        self.running = Some(act);
        true
    }

    /// `c`: the commit message box takes the keys, when there is something to commit.
    pub(super) fn open_commit(&mut self) -> bool {
        if self.status.is_none() {
            return false;
        }
        if self.count() == 0 && !self.message.options().0 {
            self.warning = Some("nothing to commit · alt+a changes the last commit".to_owned());
            return true;
        }
        self.message_focus = true;
        true
    }

    /// `alt+a` in the list: the commit box opens to change the last commit; again, and that is off.
    pub(super) fn ask_amend(&mut self) -> bool {
        if self.status.is_none() || self.waiting.head == Head::Unborn {
            self.warning = Some("there is no commit to amend yet".to_owned());
            return true;
        }
        self.message_focus = self.message.toggle_amend();
        true
    }

    /// The commit button's label and its key: `c` goes to the message, `enter` there commits.
    pub(super) fn commit_button(&self) -> (String, &'static str) {
        let staged = self.entries(Group::Staged).len();
        let label = match self.step().filter(|step| step.commits()) {
            _ if self.message.options().0 && staged > 0 => format!("Amend with {}", counted(staged, "file")),
            _ if self.message.options().0 => "Amend last commit".to_owned(),
            Some(step) => step.button().map_or_else(String::new, |(label, _)| label),
            None => "Commit".to_owned(),
        };
        (label, if self.message_focus { "enter" } else { "c" })
    }

    /// The row under the commit box's editor: what the keys do there.
    pub(super) fn message_status(&self) -> String {
        let amend = self.message.options().0;
        match (self.message_focus, amend) {
            (true, true) => "enter amends · an empty message keeps the old one".to_owned(),
            (true, false) => "enter commits · ctrl+enter also pushes".to_owned(),
            (false, true) => "alt+a leaves the last commit as it is".to_owned(),
            (false, false) if self.entries(Group::Staged).is_empty() => {
                "space stages · c writes the message".to_owned()
            }
            (false, false) => "c writes the message".to_owned(),
        }
    }

    /// The commit button: it commits a message that is there, and goes to the message box for one that is not.
    pub(super) fn press_commit(&mut self) -> bool {
        if self.message.message().trim().is_empty() && !self.message.options().0 {
            self.message_focus = true;
            return true;
        }
        self.submit_commit(false)
    }

    /// `P`/`p`: the push or the pull box, whose summary is read on a thread of its own. The push of a branch that no remote
    /// has is its publish.
    pub(super) fn open_transfer(&mut self, verb: BoxVerb) -> bool {
        let Some(status) = &self.status else {
            return false;
        };
        let publish = verb == BoxVerb::Push && self.unpublished();
        let refused = match self.waiting.head {
            _ if verb != BoxVerb::Push => None,
            Head::Detached => Some("no branch is checked out: there is nothing to push"),
            Head::Unborn => Some("there is no commit to push yet"),
            Head::Branch if publish && self.waiting.remote.is_none() => {
                Some("there is no remote to push to: git remote add origin <url>")
            }
            Head::Branch => None,
        };
        if let Some(refused) = refused {
            self.error = Some(refused.to_owned());
            return true;
        }
        if publish {
            return self.open_publish();
        }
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
        let act = match verb {
            BoxVerb::Pull => act::Act::Pull,
            BoxVerb::Push | BoxVerb::Publish | BoxVerb::Commit => act::Act::Push,
        };
        let (tx, rx) = mpsc::channel();
        let repo = status.repo.clone();
        let upstream = status.upstream.clone();
        let toward = match verb {
            BoxVerb::Pull => status::Toward::Pull,
            BoxVerb::Push | BoxVerb::Publish | BoxVerb::Commit => status::Toward::Push,
        };
        thread::spawn(move || {
            let _ = tx.send(status::summary(&repo, toward, upstream.as_deref()));
        });
        self.boxed = Some(GitBox::transfer(verb, target));
        self.boxed_act = Some(act);
        self.summary = Some(rx);
        true
    }

    /// The publish box: the branch goes to its remote under its own name and follows it from then on. Its commits are read
    /// already, for the list.
    fn open_publish(&mut self) -> bool {
        let act = self.push_act();
        let target = BoxTarget {
            from: self
                .status
                .as_ref()
                .map(|status| status.branch.clone())
                .unwrap_or_default(),
            to: self.publish_target(),
        };
        let mut boxed = GitBox::transfer(BoxVerb::Publish, target);
        let commits = &self.waiting.push;
        let newest = commits.listed.iter().take(3).map(|commit| status::Commit {
            hash: commit.short.clone(),
            subject: commit.subject.clone(),
        });
        boxed.set_summary(Ok(status::Summary {
            commits: commits.count,
            subjects: newest.collect(),
            ..status::Summary::default()
        }));
        self.boxed = Some(boxed);
        self.boxed_act = Some(act);
        self.summary = None;
        true
    }

    /// Closes the push or pull box.
    pub(super) fn close_box(&mut self) {
        self.boxed = None;
        self.boxed_act = None;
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
            Some(Row::Commit { side, index }) => self.open_waiting(side, index),
            Some(Row::Step) => self.run_step(),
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

    /// `enter` or a click on a commit that waits: its diff opens in the main view, as from the graph.
    pub(super) fn open_waiting(&mut self, side: Side, index: usize) -> bool {
        let Some(commit) = self.side(side).listed.get(index) else {
            return false;
        };
        let Some(repo) = self.status.as_ref().map(|status| status.repo.clone()) else {
            return false;
        };
        self.request = Some(ViewRequest::OpenCommit {
            repo,
            hash: commit.hash.clone(),
            subject: commit.subject.clone(),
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
                self.drop_commit_all();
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
        let commits = matches!(choice.act, act::Act::CommitAll { .. });
        let started = self.start(Some(choice.act));
        if commits {
            self.message.set_working(true);
        }
        started
    }

    /// The question about committing every file goes unanswered: the push that was to follow does not wait for another
    /// commit.
    pub(super) fn drop_commit_all(&mut self) {
        let asked = self.confirm.as_ref().is_some_and(|confirm| {
            let all = |choice: &Choice| matches!(choice.act, act::Act::CommitAll { .. });
            confirm.options.iter().any(all)
        });
        if asked {
            self.push_after_commit = None;
        }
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
                self.close_box();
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
            BoxKey::Submit => self.submit_commit(false),
            BoxKey::SubmitAndPush => self.submit_commit(true),
            BoxKey::Used | BoxKey::Ignored => true,
        }
    }

    /// The commit message's write, started as the one write in flight, with a push after it when `push` says so. A commit
    /// needs a message (or an amend) and a file; with none staged the question is whether to take all of them.
    pub(super) fn submit_commit(&mut self, push: bool) -> bool {
        // While another write runs nothing starts, so no push may be left for a later commit.
        if self.running.is_some() {
            return self.say_busy();
        }
        self.push_after_commit = None;
        let message = self.message.message().trim().to_owned();
        let (amend, signoff) = self.message.options();
        let conflict = self.conflicts().next().map(|entry| entry.path.clone());
        let refused = if let Some(path) = conflict {
            Some(format!("{path} has a conflict: fix it, then stage it"))
        } else if message.is_empty() && !amend {
            Some("a commit needs a message".to_owned())
        } else if self.count() == 0 && !amend {
            Some("nothing to commit: no file is changed".to_owned())
        } else {
            None
        };
        if let Some(refused) = refused {
            self.message.set_error(refused);
            return true;
        }
        self.push_after_commit = push.then(|| self.push_act());
        if self.entries(Group::Staged).is_empty() && !amend {
            self.ask_commit_all(message, signoff);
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

    /// Nothing is staged: asks whether the commit takes every changed file, the new ones included. The files are the ones
    /// listed now, so one that appears while the question is up is not committed unseen.
    fn ask_commit_all(&mut self, message: String, signoff: bool) {
        let mut paths: Vec<String> = Vec::new();
        for group in [Group::Changed, Group::Untracked] {
            paths.extend((0..self.entries(group).len()).flat_map(|index| self.entry_paths(group, index)));
        }
        paths.sort();
        paths.dedup();
        let question = match (self.count(), self.entries(Group::Untracked).len()) {
            (1, 0) => "commit 1 file".to_owned(),
            (1, _) => "commit 1 new file".to_owned(),
            (all, 0) => format!("commit all {all} files"),
            (all, new) => format!("commit all {all} ({new} new)"),
        };
        self.confirm = Some(Confirm {
            question,
            options: vec![Choice {
                key: 'y',
                label: "commits",
                act: act::Act::CommitAll {
                    paths,
                    message,
                    signoff,
                },
            }],
        });
    }

    /// The push or pull box's verb, started as the one write in flight.
    pub(super) fn submit_transfer(&mut self) -> bool {
        if self.running.is_some() {
            return self.say_busy();
        }
        let Some(boxed) = &self.boxed else {
            return false;
        };
        if boxed.is_working() {
            return true;
        }
        let act = self.boxed_act.clone();
        if self.start(act)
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
