//! The Files tab's project search by name: an index of every path under the project root, built on a thread, and the
//! ranking of a query over it.
//!
//! The index holds the paths relative to the root (dot files included, `.git` left out, the `.gitignore` and `.ignore`
//! files honoured), at most [`INDEX_CAP`] of them. A query is matched against each path, lowercased, and the matches
//! come back in three tiers: a match in the **file name** first (`approval` in `approval.rs`), then a match of **whole
//! words** of the path (`bust` in `src/bust/mod.rs`, a word bounded by `/`, `.`, `_`, `-` or the ends), then a **loose**
//! match, where the query's characters occur in order with anything between them. Inside a tier a prefix of the name
//! comes first, then the shorter path, then the path's own order, so the same query always lists the same way.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

/// Paths one index keeps: past this the walk stops and the index says it was cut short.
pub const INDEX_CAP: usize = 100_000;

/// One path under the project root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The path relative to the root, with `/` separators.
    pub rel: String,
    /// `rel` lowercased: what the query is matched against.
    lower: String,
    /// Whether the path is a folder.
    pub dir: bool,
}

impl Entry {
    /// The entry of the path `rel` (relative, with `/` separators); `dir` says whether it is a folder.
    #[must_use]
    pub fn new(rel: String, dir: bool) -> Self {
        let lower = rel.to_lowercase();
        Self { rel, lower, dir }
    }

    /// The last component of the path, lowercased.
    fn name(&self) -> &str {
        self.lower.rsplit('/').next().unwrap_or(self.lower.as_str())
    }
}

/// Every path under a project root, as the name search reads them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Index {
    /// The folder the walk started from: the paths are relative to it, and the search is only for this folder.
    pub root: PathBuf,
    /// The paths, in the order the walk found them.
    pub entries: Vec<Entry>,
    /// Whether the walk stopped at [`INDEX_CAP`] (some paths are not searched).
    pub truncated: bool,
}

/// Walks `root` into an index. The walk reads the whole tree, so it belongs on a thread (see [`spawn`]).
#[must_use]
pub fn build(root: &Path) -> Index {
    let mut index = Index {
        root: root.to_path_buf(),
        ..Index::default()
    };
    let walk = ignore::WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .add_custom_ignore_filename(".rgignore")
        .filter_entry(|entry| entry.file_name().to_str() != Some(".git"))
        .build();
    for entry in walk.flatten() {
        if entry.depth() == 0 {
            continue;
        }
        if index.entries.len() >= INDEX_CAP {
            index.truncated = true;
            break;
        }
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let dir = entry.file_type().is_some_and(|kind| kind.is_dir());
        index.entries.push(Entry::new(rel, dir));
    }
    index
}

/// Builds the index of `root` on a thread and sends it over `tx` when it is done.
pub fn spawn(root: PathBuf, tx: Sender<Index>) {
    std::thread::spawn(move || {
        // The view that asked may be gone (a session switch): nobody is left to take the index, which is fine.
        let _ = tx.send(build(&root));
    });
}

/// Which part of a path a query matched, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// The query is inside the file name.
    Name,
    /// The query is a run of whole words of the path.
    Word,
    /// The query's characters occur in order in the path.
    Loose,
}

/// One path the query matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The index of the path in [`Index::entries`].
    pub at: usize,
    /// How it matched.
    pub tier: Tier,
    /// The characters of the path that matched (indices into its characters, ascending), for the highlight.
    pub hit: Vec<usize>,
}

/// The paths of `entries` the `query` matches and `keep` lets through, best match first. An empty query (after
/// trimming) matches nothing: the caller shows the folder then.
#[must_use]
pub fn rank<F: Fn(&str) -> bool>(query: &str, entries: &[Entry], keep: F) -> Vec<Found> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(Found, usize)> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| keep(entry.rel.as_str()))
        .filter_map(|(at, entry)| matched(&needle, entry).map(|(tier, rank, hit)| (Found { at, tier, hit }, rank)))
        .collect();
    found.sort_by(|(a, rank_a), (b, rank_b)| {
        let (ea, eb) = (&entries[a.at], &entries[b.at]);
        (a.tier, rank_a, ea.rel.len(), &ea.rel).cmp(&(b.tier, rank_b, eb.rel.len(), &eb.rel))
    });
    found.into_iter().map(|(found, _)| found).collect()
}

/// How `needle` (lowercase, not empty) matches `entry`: its tier, a rank inside the tier (smaller first), and the
/// characters that matched. `None` when it does not match at all.
fn matched(needle: &str, entry: &Entry) -> Option<(Tier, usize, Vec<usize>)> {
    let name = entry.name();
    let name_start = entry.lower.len() - name.len();
    if let Some(at) = name.find(needle) {
        let from = char_index(&entry.lower, name_start + at);
        // A prefix of the name ranks first, the rest by where it sits.
        return Some((Tier::Name, at, span(from, needle)));
    }
    let word = entry.lower.match_indices(needle).find(|(at, _)| {
        let before = entry.lower.get(..*at).and_then(|head| head.chars().next_back());
        let after = entry
            .lower
            .get(*at + needle.len()..)
            .and_then(|tail| tail.chars().next());
        before.is_none_or(|c| !c.is_alphanumeric()) && after.is_none_or(|c| !c.is_alphanumeric())
    });
    if let Some((at, _)) = word {
        return Some((Tier::Word, at, span(char_index(&entry.lower, at), needle)));
    }
    let mut wanted = needle.chars().peekable();
    let mut hit = Vec::new();
    for (index, c) in entry.lower.chars().enumerate() {
        if wanted.peek() == Some(&c) {
            hit.push(index);
            wanted.next();
        }
    }
    if wanted.peek().is_some() {
        return None;
    }
    let width = hit.last().zip(hit.first()).map_or(0, |(last, first)| last - first);
    Some((Tier::Loose, width, hit))
}

/// The characters from `from` (a character index) that a `needle` of `needle`'s length covers.
fn span(from: usize, needle: &str) -> Vec<usize> {
    (from..from + needle.chars().count()).collect()
}

/// The character index of byte `at` in `text`.
fn char_index(text: &str, at: usize) -> usize {
    text.get(..at).map_or(0, |head| head.chars().count())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn index_of(paths: &[&str]) -> Vec<Entry> {
        paths.iter().map(|rel| Entry::new((*rel).to_owned(), false)).collect()
    }

    fn names(entries: &[Entry], found: &[Found]) -> Vec<String> {
        found.iter().map(|f| entries[f.at].rel.clone()).collect()
    }

    #[test]
    fn a_file_name_match_ranks_before_a_loose_match() {
        let entries = index_of(&["src/predicted_bust.rs", "docs/approval-flow.md", "a/b/approval.rs"]);
        let found = rank("approval", &entries, |_| true);
        assert_eq!(
            names(&entries, &found),
            ["a/b/approval.rs", "docs/approval-flow.md"],
            "two name matches: the shorter path first"
        );
        assert_eq!(found[0].tier, Tier::Name);
    }

    #[test]
    fn approval_rs_ranks_before_predicted_bust_rs() {
        // `e` is in the name of `predicted_bust.rs` and only in the path of `approval.rs`'s folder: the name wins.
        let entries = index_of(&["engine/approval.rs", "engine/predicted_bust.rs"]);
        let found = rank("e", &entries, |_| true);
        assert_eq!(
            names(&entries, &found),
            ["engine/predicted_bust.rs", "engine/approval.rs"]
        );
        assert_eq!(found[0].tier, Tier::Name);
        assert_eq!(found[1].tier, Tier::Loose);
    }

    #[test]
    fn a_whole_word_of_the_path_ranks_between_a_name_and_a_loose_match() {
        let entries = index_of(&["bustle/x.rs", "a/bust/mod.rs", "b/cbust.rs", "c/rebus-tool.rs"]);
        let found = rank("bust", &entries, |_| true);
        assert_eq!(
            names(&entries, &found),
            ["b/cbust.rs", "a/bust/mod.rs", "bustle/x.rs", "c/rebus-tool.rs"],
            "the name, then the whole word, then the loose matches by how tight they are"
        );
        assert_eq!(
            found.iter().map(|f| f.tier).collect::<Vec<_>>(),
            [Tier::Name, Tier::Word, Tier::Loose, Tier::Loose]
        );
    }

    #[test]
    fn the_query_is_case_insensitive_and_trimmed() {
        let entries = index_of(&["Docs/README.md"]);
        assert_eq!(rank("  readme ", &entries, |_| true).len(), 1);
        assert!(
            rank("   ", &entries, |_| true).is_empty(),
            "an empty query matches nothing"
        );
    }

    #[test]
    fn a_loose_match_needs_every_character_in_order() {
        let entries = index_of(&["src/panel/files.rs", "src/files/panel.rs"]);
        let found = rank("fpf", &entries, |_| true);
        assert!(
            found.is_empty(),
            "f, p, f in order: `files` then `panel` has no second f"
        );
        let found = rank("spf", &entries, |_| true);
        assert_eq!(
            names(&entries, &found),
            ["src/panel/files.rs"],
            "s, p, f: only the first has an f after its p"
        );
        assert_eq!(found[0].tier, Tier::Loose);
    }

    #[test]
    fn the_matched_characters_are_the_highlight() {
        let entries = index_of(&["engine/approval.rs"]);
        let found = rank("appr", &entries, |_| true);
        // `appr` is at the start of the name `approval.rs`, which begins at character 7.
        assert_eq!(found[0].hit, vec![7, 8, 9, 10]);
    }

    #[test]
    fn keep_drops_the_paths_it_does_not_let_through() {
        let entries = index_of(&["a/one.rs", "a/two.rs"]);
        let changed: HashSet<String> = ["a/two.rs".to_owned()].into_iter().collect();
        let found = rank("a", &entries, |rel| changed.contains(rel));
        assert_eq!(names(&entries, &found), ["a/two.rs"]);
    }

    #[test]
    fn build_lists_the_tree_relative_and_leaves_out_git() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).expect("mkdir");
        std::fs::create_dir_all(root.join(".git")).expect("mkdir");
        std::fs::write(root.join("src/main.rs"), "").expect("write");
        std::fs::write(root.join(".env.example"), "").expect("write");
        std::fs::write(root.join(".git/HEAD"), "").expect("write");
        std::fs::write(root.join(".ignore"), "ignored.log\n").expect("write");
        std::fs::write(root.join("ignored.log"), "").expect("write");
        let index = build(root);
        let rels: Vec<&str> = index.entries.iter().map(|e| e.rel.as_str()).collect();
        assert!(rels.contains(&"src/main.rs"), "{rels:?}");
        assert!(rels.contains(&"src"), "folders are searched too");
        assert!(rels.contains(&".env.example"), "dot files are kept");
        assert!(
            !rels.iter().any(|rel| rel.starts_with(".git")),
            "git is left out: {rels:?}"
        );
        assert!(!rels.contains(&"ignored.log"), "the .ignore file is honoured: {rels:?}");
        assert!(!index.truncated);
        assert!(index.entries.iter().any(|e| e.rel == "src" && e.dir));
    }
}
