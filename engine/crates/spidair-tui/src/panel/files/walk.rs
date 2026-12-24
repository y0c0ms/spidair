//! The Files tab's folder walk: one read into a [`Listing`], folders first, three sorts applied in place
//! (name, modified time, size — `s` cycles them without reading the disk again), the name filter the search bar's
//! `name` chip uses, and the [`Window`] of a long list, which only ever materialises the rows on screen.
//!
//! [`read`] is the only part that touches the disk, and it walks the folders the view has opened (the `open` set) in
//! depth-first order, so a folder is read exactly when its parent is expanded; the view runs it on a thread of its
//! own so a folder of ten thousand entries never blocks the draw (`panel/side/files.rs`). A closed folder contributes
//! only its own row, never its children.
//!
//! Sorts: folders always come first, each group in its own order — name (without case, then as given), modified time
//! (newest first, a missing time last) and size (largest first; folders keep their name order, as their length says
//! nothing). The `..` row is never sorted: it stays at the top, and it is only drawn when the folder has children.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::SystemTime;

use super::icons::{self, Kind};

/// How the rows are ordered. `s` cycles [`Sort::Name`] → [`Sort::Mtime`] → [`Sort::Size`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    /// Folders, then files, each by name without case.
    #[default]
    Name,
    /// Folders and files, each newest first.
    Mtime,
    /// Folders (by name), then files largest first.
    Size,
}

impl Sort {
    /// The word the tab's sort chip shows.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Mtime => "mtime",
            Self::Size => "size",
        }
    }

    /// The sort `s` goes to next.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Name => Self::Mtime,
            Self::Mtime => Self::Size,
            Self::Size => Self::Name,
        }
    }
}

/// One child of a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The name the folder gives it (`crates`, `.gitignore`).
    pub name: String,
    /// The full path (`folder.join(name)`).
    pub path: PathBuf,
    /// Whether it is a folder (a symlink to one counts: `metadata` follows links).
    pub dir: bool,
    /// Length in bytes; 0 for folders.
    pub size: u64,
    /// Modified time, when the platform gives one.
    pub mtime: Option<SystemTime>,
    /// How many folders deep this entry sits under the shown folder (its children start at `depth + 1`).
    pub depth: usize,
    /// What the row is, for its glyph and colour (decided here, on the read thread, so the draw never opens a file).
    pub kind: Kind,
}

/// One drawn row: the way up, or a child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row<'a> {
    /// The `..` row, at the top of a folder with children.
    Up,
    /// One child of the folder.
    Entry(&'a Entry),
}

/// A folder as the tab lists it. See the [module docs](self).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// The folder this listing was read from: its children are the entries of depth 0.
    root: PathBuf,
    /// The entries, in the order the walk found them (depth-first, so re-sorting is stable).
    entries: Vec<Entry>,
    /// The display order: indices into `entries`, depth-first with each folder's children sorted.
    order: Vec<usize>,
    /// The sort in force.
    sort: Sort,
    /// The `..` row is drawn first (there is a folder above and the folder has children).
    up: bool,
}

impl Listing {
    /// A listing of `entries` in `sort` order, rooted at `root`. `up` asks for the `..` row: there is none when the
    /// folder has no children, so an empty folder shows its own `(empty folder)` state rather than a lone way out.
    #[must_use]
    pub fn new(entries: Vec<Entry>, sort: Sort, up: bool, root: PathBuf) -> Self {
        let up = up && !entries.is_empty();
        let mut listing = Self {
            root,
            entries,
            order: Vec::new(),
            sort,
            up,
        };
        listing.sort(sort);
        listing
    }

    /// Re-sorts the rows in place, without reading the disk (`s` on the tab). Each folder's children are sorted on
    /// their own, then re-walked depth-first, so a sort never re-parents an entry. One pass groups the entries by folder:
    /// looking for the children of each folder among all the entries took 18 seconds for 20,000 folders, on the thread
    /// that draws the screen.
    pub fn sort(&mut self, sort: Sort) {
        self.sort = sort;
        let mut children: HashMap<&Path, Vec<usize>> = HashMap::new();
        for (at, entry) in self.entries.iter().enumerate() {
            if let Some(parent) = entry.path.parent() {
                children.entry(parent).or_default().push(at);
            }
        }
        let names: Vec<String> = self.entries.iter().map(|entry| entry.name.to_lowercase()).collect();
        for group in children.values_mut() {
            group.sort_by(|&a, &b| {
                compare_kind(&self.entries[a], &self.entries[b], sort)
                    .then_with(|| names[a].cmp(&names[b]))
                    .then_with(|| self.entries[a].name.cmp(&self.entries[b].name))
            });
        }
        let mut order = Vec::with_capacity(self.entries.len());
        self.collect_sorted(&self.root, &children, &mut order);
        self.order = order;
    }

    /// Appends the depth-first display order of `parent`'s children to `out`, from the sorted `children` of each folder.
    fn collect_sorted(&self, parent: &Path, children: &HashMap<&Path, Vec<usize>>, out: &mut Vec<usize>) {
        for &at in children.get(parent).into_iter().flatten() {
            out.push(at);
            if self.entries[at].dir {
                self.collect_sorted(&self.entries[at].path, children, out);
            }
        }
    }

    /// The sort in force.
    #[must_use]
    pub fn sort_mode(&self) -> Sort {
        self.sort
    }

    /// The entries, in the order the folder gave them.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// How many entries the walk read: the shown folder's children and, under every open folder, their descendants.
    #[must_use]
    pub fn children(&self) -> usize {
        self.entries.len()
    }

    /// Whether the `..` row is drawn.
    #[must_use]
    pub fn has_up(&self) -> bool {
        self.up
    }

    /// How many rows are drawn, the `..` row included.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len() + usize::from(self.up)
    }

    /// Whether there is nothing to draw (an empty folder has no `..` row either).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Row `row` (row 0 is `..` when the list has one).
    #[must_use]
    pub fn row(&self, row: usize) -> Option<Row<'_>> {
        if self.up {
            if row == 0 {
                return Some(Row::Up);
            }
            self.order.get(row - 1).map(|&i| Row::Entry(&self.entries[i]))
        } else {
            self.order.get(row).map(|&i| Row::Entry(&self.entries[i]))
        }
    }

    /// The row of the child at `path`.
    #[must_use]
    pub fn row_of(&self, path: &Path) -> Option<usize> {
        let at = self.order.iter().position(|&i| self.entries[i].path == path)?;
        Some(at + usize::from(self.up))
    }

    /// The entries' names, in display order (what a flat filter would hold instead of the paths).
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.order.iter().map(|&i| self.entries[i].name.clone()).collect()
    }

    /// The rows whose name matches `query`: a match keeps the folder chain that leads to it, so a hit deep in the tree
    /// never appears orphaned. The `..` row always matches. An empty query keeps everything.
    #[must_use]
    pub fn matching(&self, query: &str) -> Vec<usize> {
        let keep = self.kept(query);
        let mut rows: Vec<usize> = Vec::with_capacity(keep.len() + 1);
        if self.up {
            rows.push(0);
        }
        rows.extend(
            keep.iter()
                .enumerate()
                .filter_map(|(i, k)| k.then_some(i + usize::from(self.up))),
        );
        rows
    }

    /// Which rows `query` keeps, by position in `order`: a matching row and the open folders above it.
    fn kept(&self, query: &str) -> Vec<bool> {
        let mut keep = vec![false; self.order.len()];
        // The open folders on the way to the row being looked at, as positions in `order`.
        let mut stack: Vec<usize> = Vec::new();
        for (i, &ei) in self.order.iter().enumerate() {
            let entry = &self.entries[ei];
            while stack.len() > entry.depth {
                stack.pop();
            }
            if matches_name(&entry.name, query) {
                keep[i] = true;
                keep_chain(&mut keep, &stack);
            }
            if entry.dir {
                stack.push(i);
            }
        }
        keep
    }
}

/// Keeps the folders a match sits under, so the chain that leads to it stays drawn.
fn keep_chain(keep: &mut [bool], stack: &[usize]) {
    for &ancestor in stack {
        keep[ancestor] = true;
    }
}

/// The order of two sibling entries under `sort`, before their names decide.
fn compare_kind(x: &Entry, y: &Entry, sort: Sort) -> Ordering {
    // Folders first, always: a folder of ten thousand files never buries its subfolders.
    if x.dir != y.dir {
        return if x.dir { Ordering::Less } else { Ordering::Greater };
    }
    match sort {
        // `Some` sorts above `None`, so this is newest first with a file of unknown time last.
        Sort::Mtime => y.mtime.cmp(&x.mtime),
        Sort::Size if !x.dir => y.size.cmp(&x.size),
        // By name, and folders by name whatever the sort: nothing else orders them.
        Sort::Name | Sort::Size => Ordering::Equal,
    }
}

/// Reads `folder` into a listing in `sort` order; `up` asks for the `..` row (see [`Listing::new`]). Only the folders
/// whose path is in `open` are descended into; a closed folder contributes its own row and nothing under it.
///
/// # Errors
///
/// The message of the shown folder's own `read_dir` failure (no such folder, no permission): the view shows it and
/// stays where it is. A folder deeper down that cannot be read is skipped, like a child whose metadata is missing.
pub fn read<S: BuildHasher>(
    folder: &Path,
    sort: Sort,
    up: bool,
    open: &HashSet<PathBuf, S>,
) -> Result<Listing, String> {
    let mut entries = Vec::new();
    read_dir_into(folder, 0, open, &mut entries)?;
    Ok(Listing::new(entries, sort, up, folder.to_path_buf()))
}

/// Reads `folder`'s children and, for each open directory among them, its descendants, all at `depth`, into `out`.
fn read_dir_into<S: BuildHasher>(
    folder: &Path,
    depth: usize,
    open: &HashSet<PathBuf, S>,
    out: &mut Vec<Entry>,
) -> Result<(), String> {
    let reader = match std::fs::read_dir(folder) {
        Ok(reader) => reader,
        // Only the shown folder's own failure is an error; a subfolder that cannot be read is skipped.
        Err(err) if depth == 0 => return Err(format!("{}: {err}", folder.display())),
        Err(_) => return Ok(()),
    };
    let mut children = Vec::new();
    for entry in reader {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.is_empty() {
            continue;
        }
        let path = entry.path();
        // `metadata` follows a symlink, so a link to a folder is entered like the folder.
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        let dir = meta.is_dir();
        children.push(Entry {
            name: name.clone(),
            path: path.clone(),
            dir,
            size: if meta.is_file() { meta.len() } else { 0 },
            mtime: meta.modified().ok(),
            depth,
            kind: icons::kind_of(&name, dir, &path),
        });
    }
    for child in children {
        let path = child.path.clone();
        let dir = child.dir;
        out.push(child);
        if dir && open.contains(&path) {
            read_dir_into(&path, depth + 1, open, out)?;
        }
    }
    Ok(())
}

/// Whether `name` matches a name query: a case-insensitive substring; an empty query matches every name.
#[must_use]
pub fn matches_name(name: &str, query: &str) -> bool {
    let query = query.trim();
    query.is_empty() || name.to_lowercase().contains(&query.to_lowercase())
}

/// The rows of `names` (a listing's children in display order) that a name query matches, as row indices: row 0 is
/// the `..` row when `up`, and it always matches, so the way out never disappears.
#[must_use]
pub fn matching_rows(names: &[&str], query: &str, up: bool) -> Vec<usize> {
    let offset = usize::from(up);
    let mut rows: Vec<usize> = Vec::new();
    if up {
        rows.push(0);
    }
    rows.extend(
        names
            .iter()
            .enumerate()
            .filter(|(_, name)| matches_name(name, query))
            .map(|(i, _)| i + offset),
    );
    rows
}

/// The rows of a list that fit on screen, and nothing more: a lazy window is the only thing a folder of ten thousand
/// entries ever asks the renderer to make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// The first visible row.
    pub start: usize,
    /// How many rows are visible (at most the height, and never more than the list).
    pub len: usize,
    /// How many rows the list has.
    pub total: usize,
}

impl Window {
    /// The window of `total` rows showing `height` of them, scrolled to `scroll` as far as the end allows.
    #[must_use]
    pub fn of(total: usize, height: usize, scroll: usize) -> Self {
        let len = height.max(1).min(total);
        Self {
            start: scroll.min(total - len),
            len,
            total,
        }
    }

    /// The window of `total` rows that shows `selected`, moving `scroll` only as far as it must.
    #[must_use]
    pub fn following(total: usize, height: usize, selected: usize, scroll: usize) -> Self {
        let height = height.max(1);
        let selected = selected.min(total.saturating_sub(1));
        let start = if selected < scroll {
            selected
        } else if selected >= scroll + height {
            selected + 1 - height
        } else {
            scroll
        };
        Self::of(total, height, start)
    }

    /// The visible rows as a slice range.
    #[must_use]
    pub fn range(&self) -> std::ops::Range<usize> {
        self.start..self.start + self.len
    }

    /// Whether some rows are out of sight (the counter and the scrollbar only show then).
    #[must_use]
    pub fn scrolled(&self) -> bool {
        self.len < self.total
    }

    /// The visible range as the tab prints it (`5,201–5,225 / 10,412`); empty while everything fits. The first `lead`
    /// rows (the `..` row) are not entries and are left out of both numbers, so the range and the header's entry count
    /// agree.
    #[must_use]
    pub fn counter_below(&self, lead: usize) -> String {
        if !self.scrolled() {
            return String::new();
        }
        let first = self.start.max(lead) + 1 - lead;
        let last = (self.start + self.len).saturating_sub(lead);
        if last < first {
            return String::new();
        }
        format!(
            "{}–{} / {}",
            thousands(first),
            thousands(last),
            thousands(self.total.saturating_sub(lead))
        )
    }

    /// The scrollbar's thumb: its first row and its height, over `height` cells of track.
    #[must_use]
    pub fn thumb(&self, height: usize) -> (usize, usize) {
        let cells = height.max(1);
        if self.total <= cells {
            return (0, cells);
        }
        let size = (cells * cells / self.total).max(1);
        // The first row walks 0..=(total - len), so the thumb walks 0..=(cells - size).
        let span = self.total.saturating_sub(self.len).max(1);
        let top = (self.start * (cells - size)) / span;
        (top.min(cells - size), size)
    }
}

/// A name filter running on a thread of its own: a long list's names matched without the draw waiting for them. The
/// view starts one when the query changes and takes the rows when they are there; a newer filter replaces it, and the
/// rows of the older one go nowhere.
#[derive(Debug)]
pub struct Filter {
    /// The query the rows are for.
    query: String,
    /// The rows, once the thread found them.
    rx: Receiver<Vec<usize>>,
    /// The rows, taken from `rx`.
    rows: Option<Vec<usize>>,
}

impl Filter {
    /// Starts matching `query` against `listing` on a thread.
    #[must_use]
    pub fn start(listing: &Listing, query: &str) -> Self {
        let (tx, rx) = channel();
        let listing = listing.clone();
        let theirs = query.to_owned();
        std::thread::spawn(move || {
            let _ = tx.send(listing.matching(&theirs));
        });
        Self {
            query: query.to_owned(),
            rx,
            rows: None,
        }
    }

    /// The query the rows are for.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    /// The rows, once the thread found them (taken: the view applies them and drops the filter).
    pub fn take(&mut self) -> Option<Vec<usize>> {
        if self.rows.is_none() {
            match self.rx.try_recv() {
                Ok(rows) => self.rows = Some(rows),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.rows = Some(Vec::new()),
            }
        }
        self.rows.take()
    }
}

/// `n` with a comma every three digits (`10,412`).
#[must_use]
pub fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, SystemTime};

    use super::*;

    /// A temp folder with `files` (path, content) written under it; the folders are `a/`, `b/deep/`.
    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for (path, content) in files {
            let p = dir.path().join(path);
            fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            fs::write(p, content).expect("write");
        }
        dir
    }

    fn read_all(dir: &Path, open: &[&str]) -> Listing {
        let open: HashSet<PathBuf> = open.iter().map(|p| dir.join(*p)).collect();
        read(dir, Sort::Name, true, &open).expect("read")
    }

    /// The glyph of an extensionless file is read from its first line: a pipe has none until something writes to it, and a
    /// disk image has no line end. Neither may keep the folder from being listed.
    #[cfg(unix)]
    #[test]
    fn a_pipe_and_a_huge_file_without_an_extension_do_not_hold_the_listing() {
        use crate::panel::changes::tests::{mkfifo, within_seconds};

        let dir = tree(&[("a.txt", ""), ("run", "#!/usr/bin/env python3\n")]);
        mkfifo(&dir.path().join("pipe"));
        let disk = fs::File::create(dir.path().join("disk")).expect("create");
        // Sparse, and longer than the memory of the machine where the file system allows it.
        if disk.set_len(1 << 42).is_err() {
            disk.set_len(1 << 30).expect("set_len");
        }
        let root = dir.path().to_path_buf();
        let listing = within_seconds(move || read_all(&root, &[])).expect("the folder is listed");
        assert_eq!(names(&listing), ["..", "a.txt", "disk", "pipe", "run"]);
        let kind = |name: &str| {
            listing
                .entries()
                .iter()
                .find(|entry| entry.name == name)
                .map(|entry| entry.kind)
        };
        assert_eq!(
            kind("run"),
            Some(Kind::Python),
            "a script is still told by its first line"
        );
        assert_eq!((kind("pipe"), kind("disk")), (Some(Kind::Plain), Some(Kind::Plain)));
    }

    fn names(listing: &Listing) -> Vec<String> {
        (0..listing.len())
            .filter_map(|row| listing.row(row))
            .map(|row| match row {
                Row::Up => "..".to_owned(),
                Row::Entry(e) => e.name.clone(),
            })
            .collect()
    }

    #[test]
    fn folders_come_first_and_everything_is_sorted_by_name_without_case() {
        let d = tree(&[("b.txt", "b"), ("A.txt", "a"), ("zeta/one", "1"), ("Alpha/two", "2")]);
        let listing = read_all(d.path(), &[]);
        assert_eq!(names(&listing), ["..", "Alpha", "zeta", "A.txt", "b.txt"]);
        assert_eq!(listing.children(), 4);
        assert!(listing.has_up());
        assert_eq!(listing.sort_mode(), Sort::Name);
        assert!(listing.row(1).is_some_and(|r| matches!(r, Row::Entry(e) if e.dir)));
        assert!(listing.row(3).is_some_and(|r| matches!(r, Row::Entry(e) if !e.dir)));
    }

    /// The listing of a folder of folders is sorted when it is read and again on every `s`. The bound is wide for a debug
    /// build on a loaded machine; comparing every entry with every folder took minutes there.
    #[test]
    fn a_folder_of_twenty_thousand_folders_sorts_at_once() {
        let root = PathBuf::from("/big");
        let entries: Vec<Entry> = (0..20_000_u64)
            .map(|n| Entry {
                name: format!("folder-{n:05}"),
                path: root.join(format!("folder-{n:05}")),
                dir: true,
                size: 0,
                mtime: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(n)),
                depth: 0,
                kind: Kind::Folder,
            })
            .collect();
        let start = std::time::Instant::now();
        let mut listing = Listing::new(entries, Sort::Name, true, root);
        listing.sort(Sort::Mtime);
        let took = start.elapsed();
        assert!(took < Duration::from_secs(5), "two sorts took {took:?}");
        assert_eq!(listing.len(), 20_001);
        assert_eq!(names(&listing)[1], "folder-19999", "newest first");
    }

    #[test]
    fn an_open_folder_shows_its_children_indented_and_a_closed_one_does_not() {
        let d = tree(&[
            ("src/main.rs", "fn main() {}"),
            ("src/lib.go", "package main"),
            ("docs/README.md", "hi"),
        ]);
        let listing = read_all(d.path(), &["src"]);
        assert_eq!(names(&listing), ["..", "docs", "src", "lib.go", "main.rs"]);
        // `src` is depth 0, its children depth 1.
        let rows: Vec<(&str, usize)> = (0..listing.len())
            .filter_map(|row| match listing.row(row) {
                Some(Row::Entry(e)) => Some((e.name.as_str(), e.depth)),
                _ => None,
            })
            .collect();
        assert_eq!(rows, [("docs", 0), ("src", 0), ("lib.go", 1), ("main.rs", 1)]);
        // The filter keeps a match's folder chain.
        assert_eq!(
            listing.matching("main"),
            vec![0, 2, 4],
            "`..`, `src` and its matching child"
        );
    }

    #[test]
    fn the_three_sorts_reorder_without_reading_again() {
        let d = tree(&[("a.txt", "1"), ("b.txt", &"x".repeat(400)), ("c.txt", &"y".repeat(40))]);
        fs::create_dir_all(d.path().join("sub")).expect("mkdir");
        // The mtimes are set explicitly: three files written in the same second would order by name.
        let now = SystemTime::now();
        let touch = |name: &str, age: u64| {
            let file = fs::OpenOptions::new()
                .write(true)
                .open(d.path().join(name))
                .expect("open");
            file.set_modified(now - Duration::from_secs(age)).expect("set mtime");
        };
        touch("a.txt", 10);
        touch("b.txt", 300);
        touch("c.txt", 200);
        let mut listing = read_all(d.path(), &[]);
        assert_eq!(
            names(&listing),
            ["..", "sub", "a.txt", "b.txt", "c.txt"],
            "folders first, by name"
        );
        listing.sort(Sort::Size);
        assert_eq!(
            names(&listing),
            ["..", "sub", "b.txt", "c.txt", "a.txt"],
            "largest first"
        );
        listing.sort(Sort::Mtime);
        assert_eq!(
            names(&listing),
            ["..", "sub", "a.txt", "c.txt", "b.txt"],
            "newest first"
        );
        listing.sort(Sort::Size.next());
        assert_eq!(names(&listing), ["..", "sub", "a.txt", "b.txt", "c.txt"], "name again");
        assert_eq!(Sort::Name.next(), Sort::Mtime);
        assert_eq!(Sort::Mtime.next(), Sort::Size);
        assert_eq!(Sort::Size.next(), Sort::Name);
        assert_eq!(Sort::Size.label(), "size");
    }

    #[test]
    fn an_empty_folder_has_no_up_row() {
        let d = tree(&[]);
        let listing = read_all(d.path(), &[]);
        assert!(listing.is_empty());
        assert!(!listing.has_up());
        assert_eq!(listing.len(), 0);
        assert_eq!(listing.matching("x"), Vec::<usize>::new());
    }

    #[test]
    fn a_missing_folder_is_an_error() {
        let err = read(
            Path::new("/nonexistent/spidair-files-walk"),
            Sort::Name,
            false,
            &HashSet::new(),
        );
        assert!(err.is_err());
    }

    #[test]
    fn row_of_finds_a_child_with_and_without_the_up_row() {
        let d = tree(&[("a.txt", ""), ("b.txt", "")]);
        let with = read_all(d.path(), &[]);
        assert_eq!(with.row_of(&d.path().join("a.txt")), Some(1));
        assert_eq!(with.row_of(&d.path().join("zzz")), None);
        let without = read(d.path(), Sort::Name, false, &HashSet::new()).expect("read");
        assert_eq!(without.row_of(&d.path().join("b.txt")), Some(1));
    }

    #[test]
    fn the_name_filter_is_case_insensitive_and_keeps_the_way_up() {
        let names = ["Alpha", "beta", "Gamma"];
        assert_eq!(matching_rows(&names, "", false), [0, 1, 2]);
        assert_eq!(
            matching_rows(&names, "  ", false),
            [0, 1, 2],
            "a blank query matches all"
        );
        assert_eq!(matching_rows(&names, "a", false), [0, 1, 2]);
        assert_eq!(matching_rows(&names, "AL", false), [0], "case does not matter");
        assert_eq!(matching_rows(&names, "mm", false), [2]);
        assert_eq!(matching_rows(&names, "zz", false), Vec::<usize>::new());
        assert_eq!(matching_rows(&names, "zz", true), [0], "the `..` row always matches");
        assert_eq!(matching_rows(&names, "mma", true), [0, 3]);
        assert!(matches_name("Cargo.toml", "cargo"));
        assert!(matches_name("Cargo.toml", "O.T"));
    }

    #[test]
    fn the_window_keeps_the_selection_visible_and_reports_the_range() {
        let w = Window::following(10_412, 25, 5_224, 0);
        assert_eq!((w.start, w.len, w.total), (5_200, 25, 10_412));
        assert_eq!(w.counter_below(0), "5,201–5,225 / 10,412");
        assert_eq!(w.range(), 5_200..5_225);
        assert!(w.scrolled());
        let up = Window::following(10_412, 25, 5, 5_200);
        assert_eq!(up.start, 5, "scrolling back follows the selection");
        let fits = Window::of(3, 10, 0);
        assert_eq!((fits.start, fits.len), (0, 3));
        assert!(!fits.scrolled());
        assert_eq!(fits.counter_below(0), "", "everything fits: no counter");
        assert_eq!(Window::of(0, 10, 0).len, 0);
        assert_eq!(Window::of(100, 10, 90).start, 90, "the last page stops at the end");
        assert_eq!(Window::of(100, 10, 999).start, 90, "and never scrolls past it");
    }

    #[test]
    fn the_scrollbar_thumb_tracks_the_window() {
        let w = Window::of(10_412, 25, 5_200);
        let (top, size) = w.thumb(25);
        assert!(size >= 1 && top + size <= 25, "{top} + {size}");
        let first = Window::of(10_412, 25, 0).thumb(25);
        assert_eq!(first.0, 0, "at the top the thumb is at the top");
        let last = Window::of(10_412, 25, 10_412).thumb(25);
        assert_eq!(last.0 + last.1, 25, "at the end the thumb is at the end");
        assert_eq!(
            Window::of(4, 10, 0).thumb(10),
            (0, 10),
            "no thumb while everything fits"
        );
    }

    #[test]
    fn thousands_groups_by_three() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(10_412), "10,412");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }

    #[test]
    fn a_folder_of_five_thousand_entries_is_listed_and_windowed() {
        let dir = tempfile::tempdir().expect("tempdir");
        for i in 0..5_000 {
            fs::write(dir.path().join(format!("f{i:05}.txt")), "").expect("write");
        }
        let listing = read(dir.path(), Sort::Name, true, &HashSet::new()).expect("read");
        assert_eq!(listing.children(), 5_000);
        assert_eq!(listing.len(), 5_001, "the `..` row");
        let w = Window::following(listing.len(), 25, 4_000, 0);
        assert_eq!(w.start, 4_000 - 24);
        assert_eq!(w.counter_below(0), "3,977–4,001 / 5,001");
        assert_eq!(w.len, 25);
        // Only the visible rows are ever made: the window is the only range the renderer asks for.
        let rows: Vec<String> = w
            .range()
            .filter_map(|row| listing.row(row))
            .map(|row| match row {
                Row::Up => "..".to_owned(),
                Row::Entry(e) => e.name.clone(),
            })
            .collect();
        assert_eq!(rows.len(), 25);
        assert_eq!(rows[0], "f03975.txt");
        assert_eq!(rows[24], "f03999.txt");
        let filtered = listing.matching("f0499");
        assert_eq!(filtered.len(), 11, "f04990..f04999, and the `..` row always matches");
        assert_eq!(filtered[0], 0, "the way out is first");
    }
}
