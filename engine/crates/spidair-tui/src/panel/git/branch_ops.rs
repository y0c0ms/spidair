//! The branch and stash verbs of the Git tab: the branch menu (`m` or a right click on a branch row), the checkout with its
//! dirty-tree choice, the branch picker on the header's branch name, the one-line name prompt, the stash menu, and the
//! compare request a branch row makes. Every write goes through [`super::act`] and runs as the tab's one write in
//! flight; the destructive ones ask first through the confirm box.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Position;

use super::menu::{Item, Menu};
use super::{Choice, Confirm, GitView, Row, act};
use crate::panel::side::ViewRequest;

/// The picker on the header's branch name: the text the filter row holds (`/` is not needed; typing filters).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Picker {
    /// The filter the branch names are matched against, and the name a new branch takes from the picker.
    pub(super) filter: String,
}

/// What a name prompt does with the name the operator types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Naming {
    /// `switch -c`: a new branch at HEAD.
    New,
    /// `switch -c <name> <hash>`: a new branch at a commit (the graph's `branch here`).
    At(String),
    /// `branch -m`: rename the branch with this name.
    Rename(String),
}

/// The one-line name prompt shown in the foot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Prompt {
    /// The name typed so far.
    pub(super) text: String,
    /// What the name is for.
    pub(super) naming: Naming,
}

/// The verbs a branch or stash menu carries; the name is the branch or the stash reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Action {
    /// Switch to the branch (the dirty-tree choice first).
    Checkout(String),
    /// Open the compare view of the branch with the current one.
    Compare(String),
    /// Merge the branch into the current one (confirmed).
    Merge(String),
    /// Rebase the current branch onto the branch (confirmed).
    Rebase(String),
    /// Push the branch to its remote (confirmed: it writes to the remote).
    Push(String),
    /// Rename the branch: the name prompt opens with the old name.
    Rename(String),
    /// Delete the branch (confirmed).
    Delete(String),
    /// Apply a stash (named by its commit) and keep it.
    Apply(String),
    /// Apply a stash and drop it.
    Pop(String),
    /// Drop a stash (confirmed): the reference the question names, and the stash's commit.
    Drop(String, String),
    /// Check out a commit with no branch (the working tree must be clean).
    Detach(String),
    /// Create a branch at a commit: the name prompt opens.
    BranchAt(String),
    /// Cherry-pick a commit onto the current branch (confirmed).
    CherryPick(String),
    /// Revert a commit with a new commit (confirmed).
    Revert(String),
    /// Copy the commit's full hash to the clipboard.
    CopyHash(String),
}

impl GitView {
    /// Whether the tree holds changes that a checkout would have to carry: staged or changed files (untracked files do
    /// not stop a checkout).
    pub(super) fn dirty(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| !status.staged.is_empty() || !status.changed.is_empty())
    }

    /// Switches to `name`: at once on a clean tree, else the confirm box asks to stash the changes or carry them.
    pub(super) fn checkout(&mut self, name: String) -> bool {
        if self.status.as_ref().is_some_and(|status| status.branch == name) {
            return true;
        }
        if !self.dirty() {
            return self.start(Some(act::Act::Switch(name)));
        }
        self.confirm = Some(Confirm {
            question: format!("switch to {name} with uncommitted changes"),
            options: vec![
                Choice {
                    key: 's',
                    label: "stash and switch",
                    act: act::Act::StashSwitch(name.clone()),
                },
                Choice {
                    key: 'c',
                    label: "carry the changes",
                    act: act::Act::Switch(name),
                },
            ],
        });
        true
    }

    /// A click or `enter` on a branch row: the graph lights that branch's history, and the compare view opens.
    pub(super) fn show_branch(&mut self, name: String) -> bool {
        self.toggle_graph_branch(name.clone());
        self.compare_request(name)
    }

    /// Asks the app to open the compare view of `branch` with the checked-out branch.
    pub(super) fn compare_request(&mut self, branch: String) -> bool {
        let Some(status) = self.status.as_ref() else {
            return false;
        };
        let (repo, current) = (status.repo.clone(), status.branch.clone());
        self.request = Some(ViewRequest::OpenCompare { repo, branch, current });
        true
    }

    /// The menu of local branch `index`: the verbs that make sense for it (the current branch cannot be merged or
    /// rebased onto itself, nor compared with itself).
    pub(super) fn open_branch_menu(&mut self, index: usize, at: Position) -> bool {
        let Some(branch) = self.branches.as_ref().and_then(|all| all.local.get(index)).cloned() else {
            return false;
        };
        let name = branch.name;
        let mut items = Vec::new();
        if !branch.current {
            items.push(item('c', "checkout", Action::Checkout(name.clone())));
            items.push(item('v', "compare with current", Action::Compare(name.clone())));
            items.push(item('m', "merge into current", Action::Merge(name.clone())));
            items.push(item('r', "rebase current onto it", Action::Rebase(name.clone())));
        }
        items.push(item('P', "push", Action::Push(name.clone())));
        items.push(item('R', "rename", Action::Rename(name.clone())));
        if !branch.current {
            items.push(item('d', "delete", Action::Delete(name)));
        }
        self.menu = Some(Menu::new(items, at));
        true
    }

    /// The menu of stash `index`: apply, pop or drop it.
    pub(super) fn open_stash_menu(&mut self, index: usize, at: Position) -> bool {
        let Some(stash) = self.stashes.get(index) else {
            return false;
        };
        let hash = stash.hash.clone();
        let items = vec![
            item('a', "apply", Action::Apply(hash.clone())),
            item('p', "pop", Action::Pop(hash.clone())),
            item('d', "drop", Action::Drop(stash.reference.clone(), hash)),
        ];
        self.menu = Some(Menu::new(items, at));
        true
    }

    /// `m` on the cursor's row: the menu of a branch or a stash row, opened under the row.
    pub(super) fn open_menu_at_cursor(&mut self) -> bool {
        let at = self.row_position();
        match self.current() {
            Some(Row::Branch(index)) => self.open_branch_menu(index, at),
            Some(Row::Stash(index)) => self.open_stash_menu(index, at),
            _ => false,
        }
    }

    /// The screen cell under the cursor's row: where a menu opens (the row's second column).
    pub(super) fn row_position(&self) -> Position {
        let y = self
            .hits
            .iter()
            .find(|(_, row)| Some(*row) == self.current())
            .map_or(0, |(y, _)| *y);
        Position::new(4, y.saturating_add(1))
    }

    /// Runs a menu's verb; the menu is closed first, so a verb that opens a box or a prompt is not hidden by it.
    pub(super) fn run_action(&mut self, action: Action) -> bool {
        self.menu = None;
        match action {
            Action::Checkout(name) => self.checkout(name),
            Action::Compare(name) => self.compare_request(name),
            Action::Merge(name) => {
                let question = format!("merge {name} into the current branch");
                self.ask(question, act::Act::Merge(name))
            }
            Action::Rebase(name) => {
                let question = format!("rebase the current branch onto {name}");
                self.ask(question, act::Act::Rebase(name))
            }
            Action::Push(name) => {
                let remote = self
                    .branches
                    .as_ref()
                    .map_or_else(|| "origin".to_owned(), |all| all.push_remote(&name));
                let set_upstream = !self.branches.as_ref().is_some_and(|all| {
                    all.local
                        .iter()
                        .any(|local| local.name == name && local.upstream_remote.is_some())
                });
                let question = format!("push {name} to {remote}");
                self.ask(
                    question,
                    act::Act::PushBranch {
                        remote,
                        branch: name,
                        set_upstream,
                    },
                )
            }
            Action::Rename(name) => {
                self.prompt = Some(Prompt {
                    text: name.clone(),
                    naming: Naming::Rename(name),
                });
                true
            }
            Action::Delete(name) => {
                let question = format!("delete the branch {name}");
                self.ask(question, act::Act::Delete(name))
            }
            Action::Apply(hash) => self.start(Some(act::Act::StashApply(hash))),
            Action::Pop(hash) => self.start(Some(act::Act::StashPop(hash))),
            Action::Drop(reference, hash) => {
                let question = format!("drop {reference}");
                self.ask(question, act::Act::StashDrop(hash))
            }
            Action::Detach(hash) => {
                if self.dirty() {
                    self.error = Some("commit or stash the changes before checking out a commit".to_owned());
                    return true;
                }
                self.start(Some(act::Act::SwitchDetached(hash)))
            }
            Action::BranchAt(hash) => {
                self.prompt = Some(Prompt {
                    text: String::new(),
                    naming: Naming::At(hash),
                });
                true
            }
            Action::CherryPick(hash) => {
                let question = format!("cherry-pick {} onto the current branch", short(&hash));
                self.ask(question, act::Act::CherryPick(hash))
            }
            Action::Revert(hash) => {
                let question = format!("revert {}", short(&hash));
                self.ask(question, act::Act::Revert(hash))
            }
            Action::CopyHash(hash) => {
                self.request = Some(ViewRequest::CopyText(hash));
                true
            }
        }
    }

    /// Opens the confirm box with one yes choice.
    fn ask(&mut self, question: String, act: act::Act) -> bool {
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

    /// A key while the menu is open: `j`/`k` move, `enter` runs the cursor's verb, a verb's key runs it, `esc` closes.
    /// Any other key is held by the menu.
    pub(super) fn menu_key(&mut self, key: KeyEvent) -> bool {
        let Some(menu) = &mut self.menu else {
            return false;
        };
        match key.code {
            KeyCode::Esc => {
                self.menu = None;
                true
            }
            KeyCode::Down | KeyCode::Char('j') => {
                menu.cursor = (menu.cursor + 1).min(menu.items.len().saturating_sub(1));
                true
            }
            KeyCode::Up | KeyCode::Char('k') => {
                menu.cursor = menu.cursor.saturating_sub(1);
                true
            }
            KeyCode::Enter => {
                let value = menu.items.get(menu.cursor).map(|item| item.value.clone());
                value.is_none_or(|action| self.run_action(action))
            }
            KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                let value = menu.by_key(c).map(|item| item.value.clone());
                value.is_none_or(|action| self.run_action(action))
            }
            _ => true,
        }
    }

    /// `B` or a click on the header's branch name: the branch picker opens, with every branch and a new-branch row.
    pub(super) fn open_picker(&mut self) -> bool {
        self.menu = None;
        self.keep_rows_cursor();
        // The picker is a list of the changes' body: what has the keys is what is drawn.
        self.set_graph_focus(false);
        self.message_focus = false;
        self.picker = Some(Picker::default());
        self.cursor = 0;
        self.follow = true;
        true
    }

    /// The picker's rows: a new branch from the current one, then the local branches the filter matches.
    pub(super) fn picker_rows(&self) -> Vec<Row> {
        let filter = self
            .picker
            .as_ref()
            .map(|picker| picker.filter.trim().to_lowercase())
            .unwrap_or_default();
        let mut rows = vec![Row::NewBranch];
        if let Some(branches) = &self.branches {
            rows.extend(
                branches
                    .local
                    .iter()
                    .enumerate()
                    .filter(|(_, branch)| filter.is_empty() || branch.name.to_lowercase().contains(&filter))
                    .map(|(index, _)| Row::Pick(index)),
            );
        }
        rows
    }

    /// `enter` or a double click on a picker row: the new-branch name is asked, or the branch is checked out.
    pub(super) fn pick(&mut self) -> bool {
        match self.current() {
            Some(Row::NewBranch) => {
                let text = self.picker.take().map(|picker| picker.filter).unwrap_or_default();
                self.prompt = Some(Prompt {
                    text,
                    naming: Naming::New,
                });
                true
            }
            Some(Row::Pick(index)) => {
                let name = self.branch_name(index);
                self.picker = None;
                name.is_none_or(|name| self.checkout(name))
            }
            _ => true,
        }
    }

    /// A key while the picker is open: typing filters (the cursor goes to the first branch), `enter` checks out the
    /// branch under the cursor or opens the new-branch prompt, `esc` closes it.
    pub(super) fn picker_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => {
                self.picker = None;
                // Over the branch overlay the list goes back to its first row; over the changes, to where it was.
                if self.branches_focus {
                    self.cursor = 0;
                    self.follow = true;
                } else {
                    self.back_to_rows();
                }
                true
            }
            KeyCode::Enter => self.pick(),
            KeyCode::Up => self.move_cursor(false),
            KeyCode::Down => self.move_cursor(true),
            KeyCode::Backspace => {
                if let Some(picker) = &mut self.picker {
                    picker.filter.pop();
                }
                self.first_pick();
                true
            }
            KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                if let Some(picker) = &mut self.picker {
                    picker.filter.push(c);
                }
                self.first_pick();
                true
            }
            _ => true,
        }
    }

    /// Puts the cursor on the first branch of the picker, or on the new-branch row when no branch matches.
    pub(super) fn first_pick(&mut self) {
        self.cursor = self
            .rows()
            .iter()
            .position(|row| matches!(row, Row::Pick(_)))
            .unwrap_or(0);
        self.follow = true;
    }

    /// A key while the name prompt is open: typing edits the name, `enter` runs it, `esc` drops it.
    pub(super) fn prompt_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => {
                self.prompt = None;
                true
            }
            KeyCode::Backspace => {
                if let Some(prompt) = &mut self.prompt {
                    prompt.text.pop();
                }
                true
            }
            KeyCode::Enter => self.submit_name(),
            KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                if let Some(prompt) = &mut self.prompt {
                    prompt.text.push(c);
                }
                true
            }
            _ => true,
        }
    }

    /// `enter` in the prompt: a blank name is refused, a name runs its write and closes the prompt.
    fn submit_name(&mut self) -> bool {
        let Some(prompt) = self.prompt.clone() else {
            return false;
        };
        let name = prompt.text.trim().to_owned();
        if name.is_empty() {
            self.error = Some("a branch needs a name".to_owned());
            return true;
        }
        if self.running.is_some() {
            return self.say_busy();
        }
        let write = match prompt.naming {
            Naming::New => act::Act::CreateBranch(name),
            Naming::At(hash) => act::Act::CreateBranchAt { name, hash },
            Naming::Rename(from) => act::Act::Rename(from, name),
        };
        self.prompt = None;
        self.start(Some(write))
    }

    /// The menu's and the picker's clicks: a verb row runs its verb, a click elsewhere closes the menu.
    pub(super) fn menu_click(&mut self, position: Position, area: ratatui::layout::Rect) -> bool {
        let Some(menu) = &self.menu else {
            return false;
        };
        if let Some(index) = menu.item_at(area, position) {
            let value = menu.items.get(index).map(|item| item.value.clone());
            value.is_none_or(|action| self.run_action(action))
        } else {
            self.menu = None;
            true
        }
    }
}

/// A commit's short form for a question: the first seven characters of its hash.
fn short(hash: &str) -> &str {
    hash.get(..7).unwrap_or(hash)
}

/// One menu verb.
fn item(key: char, label: &'static str, value: Action) -> Item<Action> {
    Item { key, label, value }
}
