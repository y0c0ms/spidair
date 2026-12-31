//! The cursor stays on its row when a read changes the list: the rows are numbered, and a file that another one took the
//! place of would be staged or discarded by the next key. The row is remembered by what it is (a file of a group, a
//! branch, a stash) and found again; when it is gone, the next one of the same list takes the cursor. A group header never
//! gets it unless the cursor was on that header: `space` there takes the whole group.

use std::path::PathBuf;

use super::{GitView, Group, Row};

/// What a row is, whatever its number.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Name {
    Header(Group),
    File(Group, String),
    Branch(String),
    Pick(String),
    Remote(String),
    Origin(String),
    Stash(String),
    Repo(PathBuf),
    /// A commit that waits for a push or a pull, by its hash.
    Commit(String),
    /// A row there is one of (the stashes' header, the picker's new-branch row).
    Single(Row),
}

impl Name {
    /// Whether `other` is a neighbour that may take this row's cursor: a file of the same group, another branch, and so on.
    fn same_list(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File(group, _), Self::File(there, _)) => group == there,
            (Self::Branch(_), Self::Branch(_))
            | (Self::Pick(_), Self::Pick(_))
            | (Self::Remote(_), Self::Remote(_))
            | (Self::Origin(_), Self::Origin(_))
            | (Self::Stash(_), Self::Stash(_))
            | (Self::Repo(_), Self::Repo(_))
            | (Self::Commit(_), Self::Commit(_)) => true,
            _ => false,
        }
    }
}

/// Where the cursor stood before a read was applied: every row by name, the cursor's among them.
#[derive(Debug)]
pub(super) struct Anchor {
    names: Vec<Name>,
    at: usize,
    /// The row was drawn at the last render, so the list keeps showing it.
    drawn: bool,
}

impl GitView {
    fn name_of(&self, row: Row) -> Name {
        let branch = |index: usize| self.branch_name(index).unwrap_or_default();
        match row {
            Row::Header(group) => Name::Header(group),
            Row::File { group, index } => Name::File(
                group,
                self.entry(group, index)
                    .map(|entry| entry.path.clone())
                    .unwrap_or_default(),
            ),
            Row::Branch(index) => Name::Branch(branch(index)),
            Row::Pick(index) => Name::Pick(branch(index)),
            Row::Remote { remote, index } => Name::Remote(self.remote_branch(remote, index).unwrap_or_default()),
            Row::Origin { remote } => Name::Origin(
                self.branches
                    .as_ref()
                    .and_then(|all| all.remotes.get(remote))
                    .map(|group| group.name.clone())
                    .unwrap_or_default(),
            ),
            Row::Stash(index) => Name::Stash(
                self.stashes
                    .get(index)
                    .map(|stash| stash.hash.clone())
                    .unwrap_or_default(),
            ),
            Row::Repo(index) => Name::Repo(self.repos.get(index).cloned().unwrap_or_default()),
            Row::Commit { side, index } => Name::Commit(
                self.side(side)
                    .listed
                    .get(index)
                    .map(|commit| commit.hash.clone())
                    .unwrap_or_default(),
            ),
            Row::Branches | Row::Stashes | Row::NewBranch | Row::Blank | Row::Waiting(_) | Row::More(_) | Row::Step => {
                Name::Single(row)
            }
        }
    }

    /// Remembers the cursor's row, before the lists are replaced.
    pub(super) fn cursor_anchor(&self) -> Option<Anchor> {
        let rows = self.rows();
        let row = *rows.get(self.cursor)?;
        Some(Anchor {
            names: rows.iter().map(|&row| self.name_of(row)).collect(),
            at: self.cursor,
            drawn: self.hits.iter().any(|&(_, hit)| hit == row),
        })
    }

    /// Puts the cursor back on the row of `anchor`; when that row left its list, on the next one there, else the one
    /// before, else the same file in its new group, else the first row that is no header.
    pub(super) fn restore_cursor(&mut self, anchor: Option<Anchor>) {
        let Some(Anchor { names, at, drawn }) = anchor else {
            return;
        };
        let Some(on) = names.get(at) else {
            return;
        };
        let now: Vec<Name> = self.rows().into_iter().map(|row| self.name_of(row)).collect();
        let find = |name: &Name| now.iter().position(|other| other == name);
        let found = find(on)
            .or_else(|| {
                // From the row itself on: it was not found, so the first hit is behind it.
                let after = names.iter().skip(at);
                let before = names.iter().take(at).rev();
                after.chain(before).filter(|name| on.same_list(name)).find_map(find)
            })
            .or_else(|| {
                let Name::File(_, path) = on else {
                    return None;
                };
                now.iter()
                    .position(|other| matches!(other, Name::File(_, there) if there == path))
            })
            .or_else(|| {
                now.iter()
                    .position(|other| !matches!(other, Name::Header(_) | Name::Single(_)))
            });
        if let Some(found) = found
            && found != self.cursor
        {
            self.cursor = found;
            self.follow |= drawn;
        }
    }
}

impl GitView {
    /// The hash of the commit under the graph's cursor; `None` on the first row, which stays the newest commit.
    pub(super) fn graph_spot(&self) -> Option<String> {
        let at = *self.graph_shown().get(self.graph_cursor)?;
        (self.graph_cursor > 0).then(|| self.graph.get(at).map(|node| node.commit.hash.clone()))?
    }

    /// Puts the graph's cursor back on the commit it stood on, or on a row that exists.
    pub(super) fn keep_graph_cursor(&mut self, spot: Option<&str>) {
        let shown = self.graph_shown();
        let found = spot.and_then(|hash| {
            shown
                .iter()
                .position(|&at| self.graph.get(at).is_some_and(|node| node.commit.hash == hash))
        });
        self.graph_cursor = found.unwrap_or(self.graph_cursor).min(shown.len().saturating_sub(1));
    }

    /// Takes the cursor off a row it may not stand on (a heading, a blank row, past the end): the next one it may, else the
    /// last one before.
    pub(super) fn leave_labels(&mut self) {
        let rows = self.rows();
        let allowed = |index: &usize| rows.get(*index).is_some_and(|row| self.target(row));
        if allowed(&self.cursor) {
            return;
        }
        let next = (self.cursor..rows.len()).find(allowed);
        if let Some(index) = next.or_else(|| (0..rows.len()).rev().find(allowed)) {
            self.cursor = index;
            self.follow = true;
        }
    }

    /// Remembers the cursor of the changes before the branch overlay or the picker takes the list.
    pub(super) fn keep_rows_cursor(&mut self) {
        if self.picker.is_none() && !self.branches_focus {
            self.rows_cursor = self.cursor;
        }
    }

    /// The changes are shown again after the branch overlay or the picker: their cursor is where it was.
    pub(super) fn back_to_rows(&mut self) {
        self.cursor = self.rows_cursor.min(self.rows().len().saturating_sub(1));
        self.follow = true;
        self.leave_labels();
    }
}
