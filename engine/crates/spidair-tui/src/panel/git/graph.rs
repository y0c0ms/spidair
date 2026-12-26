//! The commit graph of the Git tab: what `git log` lists, which references name each commit, and the lanes the commits are
//! drawn in. Reads only; the view runs [`read`] on the read thread with the same timeout as the other reads.
//!
//! Lanes are computed from the parents, not parsed from `git log --graph`: each lane is the hash the next commit of that
//! lane is expected to have. A commit takes the lane that expects it (or the first free one, for a branch tip), its
//! first parent continues that lane and each other parent (a merge) opens or joins another. A commit that more than one
//! lane expects closes the others there (where a branch forks back in). The rows are read a page of [`PAGE`] commits at a
//! time, and a page is laid out after the ones before it, so the lanes stay the same as more pages arrive.

use std::collections::HashSet;
use std::path::Path;

use super::branches;
use super::status::{self, TIMEOUT};

/// Commits per page: the first read and each further one on scroll.
pub(crate) const PAGE: usize = 200;

/// Which commits a read lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Filter {
    /// Every branch, remote branch and tag, and HEAD (no stashes).
    All,
    /// The checked-out branch's history (`HEAD`).
    Current,
    /// The commits the operator authored (`--author` of `user.name`).
    Mine,
}

/// One read of the graph: what to list and where the page starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Query {
    /// The filter the page is read under.
    pub(crate) filter: Filter,
    /// How many commits to list.
    pub(crate) count: usize,
    /// How many commits to skip (the commits already shown).
    pub(crate) skip: usize,
    /// The branch whose history is lit: its commits are flagged, and the view dims the others.
    pub(crate) lit: Option<String>,
}

/// A reference that names a commit, as the badge shows it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Ref {
    /// `HEAD`, the checked-out commit (its branch is listed beside it as a local ref).
    Head,
    /// A local branch.
    Local(String),
    /// A remote-tracking branch (`origin/main`).
    Remote(String),
    /// A tag.
    Tag(String),
}

/// One commit as the graph lists it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Commit {
    /// The full hash (the menus act on it).
    pub(crate) hash: String,
    /// The abbreviated hash the row shows.
    pub(crate) short: String,
    /// The parents, first parent first.
    pub(crate) parents: Vec<String>,
    /// The references that name it, in git's order.
    pub(crate) refs: Vec<Ref>,
    /// The author's name.
    pub(crate) author: String,
    /// The author time, in Unix seconds.
    pub(crate) when: i64,
    /// The subject line.
    pub(crate) subject: String,
    /// Whether the commit is in the history of the query's lit branch (false for every commit when none is lit).
    pub(crate) lit: bool,
}

/// A commit with its lane: the column its dot is drawn in and which lanes run past it. The edges of the row (where its
/// lines come from and go to) are kept for the image graph, which draws curves; the text graph reads only `passing`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Node {
    /// The commit.
    pub(crate) commit: Commit,
    /// The column of the commit's dot.
    pub(crate) column: usize,
    /// Whether each lane runs past this row (the dot's own column is never set).
    pub(crate) passing: Vec<bool>,
    /// Whether the dot's lane came into the commit from the row above (a child expected it).
    pub(crate) from_above: bool,
    /// The other lanes that ended at this commit: each joins it from the row above.
    pub(crate) joins: Vec<usize>,
    /// Whether the dot's lane runs on below the row (the first parent continues in it).
    pub(crate) below: bool,
    /// The lanes the commit's parents leave by, below the row: a lane that already runs there, or a new one.
    pub(crate) splits: Vec<usize>,
}

impl Node {
    /// How many columns the row takes: its dot's, or the last lane that runs past it.
    pub(crate) fn width(&self) -> usize {
        let last_passing = self.passing.iter().rposition(|&on| on).map_or(0, |index| index + 1);
        (self.column + 1).max(last_passing)
    }

    /// How many columns the image graph needs for the row: the text width, and the lanes the curves join.
    pub(crate) fn picture_width(&self) -> usize {
        let joined = self
            .joins
            .iter()
            .chain(&self.splits)
            .map(|lane| lane + 1)
            .max()
            .unwrap_or(0);
        self.width().max(joined)
    }
}

/// Reads one page of the graph of the repository at `repo` (its top directory).
///
/// # Errors
///
/// When git fails or times out. A repository without commits reads as an empty page.
pub(crate) fn read(repo: &Path, query: &Query, remotes: &[String]) -> Result<Vec<Commit>, String> {
    let mut args: Vec<String> = vec!["log".to_owned(), "--topo-order".to_owned()];
    // Every branch: local and remote branches, tags and HEAD (a detached HEAD too), but not `refs/stash`: `--all`
    // listed each stash and its "index on ..." commit as history (2026-12-09, ~100 of them in this repo).
    // On a branch without a commit `HEAD` names nothing: the other branches' history is shown all the same.
    args.push("--ignore-missing".to_owned());
    match &query.filter {
        Filter::All | Filter::Mine => args.extend(["--branches", "--remotes", "--tags", "HEAD"].map(str::to_owned)),
        Filter::Current => args.push("HEAD".to_owned()),
    }
    if query.filter == Filter::Mine {
        let name = status::git(repo, &["config", "user.name"], TIMEOUT).unwrap_or_default();
        let name = name.trim();
        if !name.is_empty() {
            // The name is text, not a pattern: `[bot]` or a `.` in it.
            args.extend(["--fixed-strings".to_owned(), format!("--author={name}")]);
        }
    }
    args.push(format!("--max-count={}", query.count));
    args.push(format!("--skip={}", query.skip));
    args.push("--format=%H%x1f%h%x1f%P%x1f%D%x1f%an%x1f%ct%x1f%s".to_owned());
    // No paths follow: without this a file called `HEAD` makes the name ambiguous and the read fails.
    args.push("--".to_owned());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = status::git(repo, &refs, TIMEOUT)?;
    let mut commits = parse(&out, remotes);
    // A branch that is gone lights nothing; the commits are still listed.
    if let Some(branch) = &query.lit
        && let Ok(lit_hashes) = history(repo, branch)
    {
        for commit in &mut commits {
            commit.lit = lit_hashes.contains(&commit.hash);
        }
    }
    Ok(commits)
}

/// The hashes of every commit in `branch`'s history. Read on each page that lights a branch, so a large history costs a
/// listing per page.
fn history(repo: &Path, branch: &str) -> Result<HashSet<String>, String> {
    let out = status::git(repo, &["rev-list", &branches::revision(repo, branch), "--"], TIMEOUT)?;
    Ok(out.lines().map(|line| line.trim().to_owned()).collect())
}

/// Parses the `%H`, `%h`, `%P`, `%D`, `%an`, `%ct` and `%s` fields of `git log`, one commit a line.
pub(crate) fn parse(out: &str, remotes: &[String]) -> Vec<Commit> {
    out.lines()
        .filter_map(|line| {
            let mut fields = line.split('\u{1f}');
            let hash = fields.next()?.trim();
            let short = fields.next()?.trim();
            let parents = fields.next()?.split_whitespace().map(str::to_owned).collect();
            let refs = parse_refs(fields.next()?, remotes);
            let author = fields.next()?.trim();
            let when = fields.next()?.trim().parse().ok()?;
            let subject = fields.next().unwrap_or("").trim();
            (!hash.is_empty()).then(|| Commit {
                hash: hash.to_owned(),
                short: short.to_owned(),
                parents,
                refs,
                author: author.to_owned(),
                when,
                subject: subject.to_owned(),
                lit: false,
            })
        })
        .collect()
}

/// Parses git's `%D` decoration: `HEAD -> main, origin/main, tag: v1.0`. A `remote/branch` name is a remote-tracking
/// branch when `remote` is one of the remotes git lists; any other name with a slash is a local branch.
pub(crate) fn parse_refs(decoration: &str, remotes: &[String]) -> Vec<Ref> {
    let mut refs = Vec::new();
    for part in decoration.split(", ").map(str::trim).filter(|part| !part.is_empty()) {
        if let Some(name) = part.strip_prefix("HEAD -> ") {
            refs.push(Ref::Head);
            refs.push(Ref::Local(name.to_owned()));
        } else if part == "HEAD" {
            refs.push(Ref::Head);
        } else if let Some(name) = part.strip_prefix("tag: ") {
            refs.push(Ref::Tag(name.to_owned()));
        } else if part
            .split_once('/')
            .is_some_and(|(remote, _)| remotes.iter().any(|name| name == remote))
        {
            refs.push(Ref::Remote(part.to_owned()));
        } else {
            refs.push(Ref::Local(part.to_owned()));
        }
    }
    refs
}

/// [`layout`] for a list that leaves commits out (`mine`): a parent that is not listed is not waited for, or each such
/// commit holds a lane for ever and the graph is a wall of lines.
pub(crate) fn layout_listed(commits: &[Commit]) -> Vec<Node> {
    let listed: HashSet<&str> = commits.iter().map(|commit| commit.hash.as_str()).collect();
    let kept: Vec<Commit> = commits
        .iter()
        .map(|commit| {
            let mut commit = commit.clone();
            commit.parents.retain(|parent| listed.contains(parent.as_str()));
            commit
        })
        .collect();
    layout(&kept)
}

/// Lays the commits out in lanes, newest first, as [`Node`]s. `commits` must be in topological order (`--topo-order`).
pub(crate) fn layout(commits: &[Commit]) -> Vec<Node> {
    let mut lanes: Vec<Option<String>> = Vec::new();
    let mut nodes = Vec::with_capacity(commits.len());
    for commit in commits {
        let column = match lanes
            .iter()
            .position(|lane| lane.as_deref() == Some(commit.hash.as_str()))
        {
            Some(column) => column,
            None => free_lane(&mut lanes),
        };
        let from_above = lanes[column].as_deref() == Some(commit.hash.as_str());
        // Every other lane that expected this commit ends here: the fork point where a branch joins back.
        let mut joins = Vec::new();
        for (index, lane) in lanes.iter_mut().enumerate() {
            if index != column && lane.as_deref() == Some(commit.hash.as_str()) {
                *lane = None;
                joins.push(index);
            }
        }
        let passing: Vec<bool> = lanes
            .iter()
            .enumerate()
            .map(|(index, lane)| index != column && lane.is_some())
            .collect();
        lanes[column] = None;
        let mut splits = Vec::new();
        for (order, parent) in commit.parents.iter().enumerate() {
            if let Some(lane) = lanes.iter().position(|lane| lane.as_deref() == Some(parent.as_str())) {
                splits.push(lane);
                continue;
            }
            if order == 0 {
                lanes[column] = Some(parent.clone());
            } else {
                let free = free_lane(&mut lanes);
                lanes[free] = Some(parent.clone());
                splits.push(free);
            }
        }
        let below = lanes[column].is_some();
        while lanes.last().is_some_and(Option::is_none) {
            lanes.pop();
        }
        nodes.push(Node {
            commit: commit.clone(),
            column,
            passing,
            from_above,
            joins,
            below,
            splits,
        });
    }
    nodes
}

/// The first free lane, or a new one at the end when every lane is taken.
fn free_lane(lanes: &mut Vec<Option<String>>) -> usize {
    if let Some(free) = lanes.iter().position(Option::is_none) {
        return free;
    }
    lanes.push(None);
    lanes.len() - 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(hash: &str, parents: &[&str]) -> Commit {
        Commit {
            hash: hash.to_owned(),
            short: hash.to_owned(),
            parents: parents.iter().map(|p| (*p).to_owned()).collect(),
            refs: Vec::new(),
            author: "test".to_owned(),
            when: 0,
            subject: hash.to_owned(),
            lit: false,
        }
    }

    #[test]
    fn a_merge_puts_the_second_parent_in_a_new_lane_and_the_fork_joins_back() {
        // M merges A (first parent) and B; A and B both continue from R.
        let commits = [
            commit("M", &["A", "B"]),
            commit("A", &["R"]),
            commit("B", &["R"]),
            commit("R", &[]),
        ];
        let nodes = layout(&commits);
        assert_eq!(nodes.iter().map(|n| n.column).collect::<Vec<_>>(), vec![0, 0, 1, 0]);
        assert_eq!(nodes[1].passing, vec![false, true], "B's lane runs past A's row");
        assert_eq!(nodes[2].passing, vec![true, false], "A's lane runs past B's row");
        assert!(
            nodes[3].passing.iter().all(|on| !on),
            "the fork point closes the second lane"
        );
    }

    #[test]
    fn a_branch_off_takes_a_lane_of_its_own_until_it_meets_the_fork_point() {
        // main (M) and a feature tip (T) both sit on F: T is not expected by any lane, so it takes a new one.
        let commits = [commit("M", &["F"]), commit("T", &["F"]), commit("F", &[])];
        let nodes = layout(&commits);
        assert_eq!(nodes.iter().map(|n| n.column).collect::<Vec<_>>(), vec![0, 1, 0]);
        assert_eq!(nodes[1].passing, vec![true, false]);
        assert_eq!(nodes[1].width(), 2, "the feature row takes two columns");
    }

    #[test]
    fn a_linear_history_stays_in_the_first_lane() {
        let commits = [commit("C", &["B"]), commit("B", &["A"]), commit("A", &[])];
        let nodes = layout(&commits);
        assert!(nodes.iter().all(|n| n.column == 0 && n.width() == 1));
    }

    #[test]
    fn decorations_name_head_branches_remotes_and_tags() {
        assert_eq!(
            parse_refs("HEAD -> main, origin/main, tag: v1.0", &["origin".to_owned()]),
            vec![
                Ref::Head,
                Ref::Local("main".to_owned()),
                Ref::Remote("origin/main".to_owned()),
                Ref::Tag("v1.0".to_owned()),
            ]
        );
        assert_eq!(parse_refs("", &[]), Vec::new());
        assert_eq!(
            parse_refs("feat/x", &["origin".to_owned()]),
            vec![Ref::Local("feat/x".to_owned())],
            "a local branch with a slash is not a remote"
        );
    }

    #[test]
    fn a_log_line_is_its_hashes_parents_refs_author_time_and_subject() {
        let out = "aaa111\u{1f}aaa\u{1f}bbb222 ccc333\u{1f}HEAD -> main\u{1f}test\u{1f}1765000000\u{1f}merge x\n";
        let commits = parse(out, &[]);
        assert_eq!(
            commits,
            vec![Commit {
                hash: "aaa111".to_owned(),
                short: "aaa".to_owned(),
                parents: vec!["bbb222".to_owned(), "ccc333".to_owned()],
                refs: vec![Ref::Head, Ref::Local("main".to_owned())],
                author: "test".to_owned(),
                when: 1_765_000_000,
                subject: "merge x".to_owned(),
                lit: false,
            }]
        );
    }
}
