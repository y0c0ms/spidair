//! The cards of the Board: one Markdown file each, a change record under `docs/engine/changes/`, read from the working
//! tree. A card's row is its `status:` line, its place in the row is its `rank:` line, and its history and answers are
//! its `## History` and `## Answers` sections. The file is the only copy of the card's state (spec-mode §7.4, O4). This
//! module reads cards and never writes them: the writes, a move and a reorder, are [`super::write`]'s.
//!
//! A file without a `status:` line, or with a status that is no row's, is not a card, and the Board does not show it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use crate::git_child;

/// The change records of this repository, relative to the git top level.
pub const CHANGES_DIR: &str = "docs/engine/changes";

/// The rows of the Board, in order. Each row holds the cards whose `status:` line is its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Row {
    /// A question or decision waiting for the operator.
    NeedsYou,
    /// A change record with no delta yet.
    Backlog,
    /// Change records waiting for the operator's approval.
    Proposed,
    /// Approved by the operator: the agent may start.
    Approved,
    /// Work running.
    InProgress,
    /// Ready, with proof.
    Review,
    /// Merged.
    Done,
}

impl Row {
    /// The rows in strip order.
    pub const ALL: [Row; 7] = [
        Row::NeedsYou,
        Row::Backlog,
        Row::Proposed,
        Row::Approved,
        Row::InProgress,
        Row::Review,
        Row::Done,
    ];

    /// The row's name on the Board.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsYou => "Needs you",
            Self::Backlog => "Backlog",
            Self::Proposed => "Proposed",
            Self::Approved => "Approved",
            Self::InProgress => "In progress",
            Self::Review => "Review",
            Self::Done => "Done",
        }
    }

    /// The `status:` value of the row's cards.
    #[must_use]
    pub fn status(self) -> &'static str {
        match self {
            Self::NeedsYou => "needs-you",
            Self::Backlog => "backlog",
            Self::Proposed => "proposed",
            Self::Approved => "approved",
            Self::InProgress => "in-progress",
            Self::Review => "review",
            Self::Done => "done",
        }
    }

    /// The row a `status:` value names, `None` for a value that is no row's.
    #[must_use]
    pub fn from_status(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|row| row.status() == value)
    }

    /// The row's place in [`Row::ALL`].
    #[must_use]
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|row| *row == self).unwrap_or(0)
    }
}

/// One card: a change record read from its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// The file's name without `.md` (the record's id).
    pub id: String,
    /// The file's absolute path.
    pub path: PathBuf,
    /// The first `# ` heading, without the `# `; the id when there is none.
    pub title: String,
    /// The `summary:` line: the one line the Board shows under the title.
    pub summary: String,
    /// The row the `status:` line names.
    pub row: Row,
    /// The `rank:` line: the card's place in its row, lowest first; `None` sorts after every ranked card.
    pub rank: Option<u32>,
    /// The `branch:` line, the branch the card is about.
    pub branch: Option<String>,
    /// The `release:` line, set at the merge.
    pub release: Option<String>,
    /// The `## History` lines, oldest first, without their `- `.
    pub history: Vec<String>,
    /// The `## Answers` lines, without their `- `.
    pub answers: Vec<String>,
    /// The day (`YYYY-MM-DD`) the card last changed, from its History lines, its `Merged:` line or the date that starts
    /// its id; `None` when none of them has one.
    pub dated: Option<String>,
    /// True when the file differs from the committed one (an uncommitted move or edit; see [`unsaved_paths`]).
    pub unsaved: bool,
    /// The digest of the file's text when it was read: a write names it, and a file changed since is not written.
    pub digest: u64,
}

/// Parses the text of a card file named `id` at `path`. `None` when it has no `status:` line or its status is no row's.
#[must_use]
pub(super) fn parse(id: &str, path: &Path, text: &str) -> Option<Card> {
    let text_as_read = text;
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut title = None;
    let mut status = None;
    let mut summary = String::new();
    let mut rank = None;
    let mut branch = None;
    let mut release = None;
    let mut dated = day(id);
    let mut history = Vec::new();
    let mut answers = Vec::new();
    let mut section = "";
    for line in text.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            section = match heading.trim() {
                "History" => "history",
                "Answers" => "answers",
                _ => "other",
            };
            continue;
        }
        if section == "history" {
            dated = dated.max(day(line.trim_start_matches(['-', ' '])));
            push_entry(&mut history, line);
            continue;
        }
        if section == "answers" {
            push_entry(&mut answers, line);
            continue;
        }
        if !section.is_empty() {
            continue;
        }
        if title.is_none()
            && let Some(heading) = line.strip_prefix("# ")
        {
            title = Some(heading.trim().to_owned());
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key {
            "status" => status = Some(value.to_owned()),
            "summary" => value.clone_into(&mut summary),
            "rank" => rank = value.parse().ok(),
            "branch" => branch = (!value.is_empty()).then(|| value.to_owned()),
            "Merged" => dated = dated.max(day(value)),
            "release" => release = (!value.is_empty()).then(|| value.to_owned()),
            _ => {}
        }
    }
    let row = Row::from_status(status?.as_str())?;
    Some(Card {
        id: id.to_owned(),
        path: path.to_path_buf(),
        title: title.unwrap_or_else(|| id.to_owned()),
        summary,
        row,
        rank,
        branch,
        release,
        history,
        answers,
        dated,
        unsaved: false,
        digest: super::write::digest(text_as_read),
    })
}

/// The `YYYY-MM-DD` that `text` starts with.
fn day(text: &str) -> Option<String> {
    let start = text.get(..10)?;
    let shaped = start.bytes().enumerate().all(|(at, byte)| match at {
        4 | 7 => byte == b'-',
        _ => byte.is_ascii_digit(),
    });
    shaped.then(|| start.to_owned())
}

/// Adds a History or Answers line to `entries` without its `- `; a blank line adds nothing.
fn push_entry(entries: &mut Vec<String>, line: &str) {
    let plain = line.trim();
    let entry = plain.strip_prefix("- ").unwrap_or(plain).trim();
    if !entry.is_empty() {
        entries.push(entry.to_owned());
    }
}

/// The cards of a row in its order: a ranked card first, lowest rank first, then the unranked ones, newest id first.
pub(super) fn sort_row(cards: &mut [Card]) {
    cards.sort_by(|a, b| {
        a.row
            .index()
            .cmp(&b.row.index())
            .then(a.rank.unwrap_or(u32::MAX).cmp(&b.rank.unwrap_or(u32::MAX)))
            .then(b.id.cmp(&a.id))
    });
}

/// The file stamp a cached parse is valid for: the modification time and the length.
type Stamp = (Option<SystemTime>, u64);

/// The cards of one folder, re-read only where a file's stamp changed since the last [`CardStore::refresh`].
#[derive(Debug, Default)]
pub struct CardStore {
    /// Each file's stamp and its parse (`None` when it is not a card).
    files: HashMap<PathBuf, (Stamp, Option<Card>)>,
}

impl CardStore {
    /// Reads the cards in `dir` (the `.md` files of the folder, not its subfolders) and returns them in row order. A
    /// file whose stamp did not change keeps its cached parse. `unsaved` is the set of paths git reports as changed.
    pub fn refresh(&mut self, dir: &Path, unsaved: &HashSet<PathBuf>) -> Vec<Card> {
        let mut seen = HashSet::new();
        let mut cards = Vec::new();
        for (path, stamp) in md_files(dir) {
            if self.files.get(&path).is_none_or(|(cached, _)| *cached != stamp) {
                let parsed = read_card(&path);
                self.files.insert(path.clone(), (stamp, parsed));
            }
            if let Some((_, Some(card))) = self.files.get(&path) {
                let mut card = card.clone();
                card.unsaved = unsaved.contains(&path);
                cards.push(card);
            }
            seen.insert(path);
        }
        self.files.retain(|path, _| seen.contains(path));
        sort_row(&mut cards);
        cards
    }
}

/// The `.md` files of `dir` (not of its subfolders), each with its stamp.
fn md_files(dir: &Path) -> Vec<(PathBuf, Stamp)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("md") || !path.is_file() {
                return None;
            }
            let meta = entry.metadata().ok()?;
            Some((path, (meta.modified().ok(), meta.len())))
        })
        .collect()
}

/// The card in the file at `path`; `None` when the file cannot be read or is not a card.
fn read_card(path: &Path) -> Option<Card> {
    let id = path.file_stem()?.to_str()?;
    let text = std::fs::read_to_string(path).ok()?;
    parse(id, path, &text)
}

/// A git that reads the repository of `dir`. A hook or an alias that started spidair names its own repository in the
/// environment, and git would ask about that one.
fn git_in(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    command
}

/// The card files of the git repository at `root` that git reports as changed (staged, unstaged or untracked), by their
/// absolute path. Empty when git cannot say (no git, no repository): the Board then marks nothing as unsaved.
#[must_use]
pub(super) fn unsaved_paths(root: &Path) -> HashSet<PathBuf> {
    let mut command = git_in(root);
    command.args(["status", "--porcelain", "-z", "--", CHANGES_DIR]);
    let Ok(out) = git_child::output(&mut command) else {
        return HashSet::new();
    };
    if !out.status.success() {
        return HashSet::new();
    }
    let mut paths = HashSet::new();
    let mut entries = out.stdout.split(|b| *b == 0).filter(|e| !e.is_empty());
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        let code = &entry[..2];
        // A rename or copy carries its old path as the next entry, which is not a change of its own.
        if code.contains(&b'R') || code.contains(&b'C') {
            entries.next();
        }
        let rel = String::from_utf8_lossy(&entry[3..]).into_owned();
        paths.insert(root.join(rel));
    }
    paths
}

/// The git top level of `cwd`, `None` outside a repository.
#[must_use]
pub(super) fn repo_root(cwd: &Path) -> Option<PathBuf> {
    let mut command = git_in(cwd);
    command.args(["rev-parse", "--show-toplevel"]);
    let out = git_child::output(&mut command).ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.trim();
    (!line.is_empty()).then(|| PathBuf::from(line))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(text: &str) -> Option<Card> {
        parse(
            "2026-12-20-x",
            Path::new("/r/docs/engine/changes/2026-12-20-x.md"),
            text,
        )
    }

    /// A dep-update card as the dep-update tool writes it: a status line, a summary and a History section.
    const DEP: &str = "# Update shlex to 2.0.1\n\nstatus: backlog\nsummary: shlex ^1.3.0 -> 2.0.1: failed at budget\nbranch: deps/major-shlex-2.0.1\narea: dependencies\n\n## Failure\n```\nfailed\n```\n\n## History\n- 2026-12-20-0649 claude (dep-update): created in backlog\n\n## Answers\n";

    #[test]
    fn a_dep_update_card_reads_its_row_title_summary_branch_and_history() {
        let c = card(DEP).expect("a card");
        assert_eq!(c.row, Row::Backlog);
        assert_eq!(c.title, "Update shlex to 2.0.1");
        assert_eq!(c.summary, "shlex ^1.3.0 -> 2.0.1: failed at budget");
        assert_eq!(c.branch.as_deref(), Some("deps/major-shlex-2.0.1"));
        assert_eq!(c.history, ["2026-12-20-0649 claude (dep-update): created in backlog"]);
        assert_eq!(c.answers, Vec::<String>::new());
        assert_eq!(c.rank, None);
    }

    #[test]
    fn a_file_without_a_status_line_or_with_an_unknown_one_is_not_a_card() {
        assert!(card("# Inbox fixes\n\nMerged: pending\n").is_none());
        assert!(card("# Odd\nstatus: almost-done\n").is_none());
    }

    #[test]
    fn a_bom_and_crlf_do_not_change_the_fields() {
        let c = card("\u{feff}# T\r\nstatus: review\r\nrank: 3\r\n").expect("a card");
        assert_eq!((c.row, c.rank, c.title.as_str()), (Row::Review, Some(3), "T"));
    }

    #[test]
    fn answers_and_plain_lines_of_the_answers_section_are_read() {
        let c = card("# T\nstatus: needs-you\n## Answers\n- yes, skip it\nno dash line\n\n## Next\n- not an answer\n")
            .expect("a card");
        assert_eq!(c.answers, ["yes, skip it", "no dash line"]);
    }

    #[test]
    fn an_empty_branch_or_release_line_is_no_value() {
        let c = card("# T\nstatus: done\nbranch:\nrelease: 0.2.11\n").expect("a card");
        assert_eq!(c.branch, None);
        assert_eq!(c.release.as_deref(), Some("0.2.11"));
        let c = card("# T\nstatus: done\nrelease:\n").expect("a card");
        assert_eq!(c.release, None);
    }

    #[test]
    fn a_card_without_a_heading_is_titled_by_its_id() {
        let c = card("status: proposed\n").expect("a card");
        assert_eq!(c.title, "2026-12-20-x");
    }

    #[test]
    fn rows_sort_ranked_cards_first_then_newest_first() {
        let mk = |id: &str, row: Row, rank: Option<u32>| Card {
            id: id.into(),
            path: PathBuf::new(),
            title: String::new(),
            summary: String::new(),
            row,
            rank,
            branch: None,
            release: None,
            history: Vec::new(),
            answers: Vec::new(),
            dated: None,
            unsaved: false,
            digest: 0,
        };
        let mut cards = vec![
            mk("2026-12-17-old", Row::Backlog, None),
            mk("2026-12-20-new", Row::Backlog, None),
            mk("2026-12-19-ranked", Row::Backlog, Some(2)),
            mk("2026-12-18-first", Row::Backlog, Some(1)),
            mk("2026-12-20-review", Row::Review, None),
        ];
        sort_row(&mut cards);
        let ids: Vec<&str> = cards.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "2026-12-18-first",
                "2026-12-19-ranked",
                "2026-12-20-new",
                "2026-12-17-old",
                "2026-12-20-review"
            ],
            "the rows are in their order (Backlog before Review), ranked first in each"
        );
    }

    #[test]
    fn the_store_reads_a_folder_and_rereads_only_a_changed_file() {
        let dir = tempfile::tempdir().expect("a temp dir");
        std::fs::write(dir.path().join("2026-12-20-a.md"), "# A\nstatus: backlog\n").expect("write");
        std::fs::write(dir.path().join("notes.txt"), "status: backlog\n").expect("write");
        std::fs::write(dir.path().join("2026-12-20-b.md"), "no status\n").expect("write");
        let mut store = CardStore::default();
        let none = HashSet::new();
        let cards = store.refresh(dir.path(), &none);
        assert_eq!(
            cards.len(),
            1,
            "one card: the .txt and the file without a status are not cards"
        );
        assert_eq!(cards[0].title, "A");
        // New text of the same length under the old modification time: the stamp is the same, so the file is not reread.
        let a = dir.path().join("2026-12-20-a.md");
        let modified = std::fs::metadata(&a).and_then(|m| m.modified()).expect("mtime");
        std::fs::write(&a, "# Z\nstatus: backlog\n").expect("write");
        std::fs::File::options()
            .write(true)
            .open(&a)
            .and_then(|file| file.set_modified(modified))
            .expect("restore the mtime");
        assert_eq!(
            store.refresh(dir.path(), &none)[0].title,
            "A",
            "an unchanged stamp is served from the cache"
        );
        std::fs::write(
            dir.path().join("2026-12-20-a.md"),
            "# A\nstatus: review\nsummary: moved\n",
        )
        .expect("write");
        let cards = store.refresh(dir.path(), &none);
        assert_eq!((cards[0].row, cards[0].summary.as_str()), (Row::Review, "moved"));
        std::fs::remove_file(dir.path().join("2026-12-20-a.md")).expect("remove");
        assert_eq!(store.refresh(dir.path(), &none), Vec::<Card>::new());
    }

    #[test]
    fn the_store_marks_the_paths_git_reports() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("2026-12-20-a.md");
        std::fs::write(&path, "# A\nstatus: backlog\n").expect("write");
        let mut store = CardStore::default();
        let unsaved: HashSet<PathBuf> = [path].into_iter().collect();
        assert!(store.refresh(dir.path(), &unsaved)[0].unsaved);
    }

    #[test]
    fn the_boards_git_reads_the_folder_and_no_repository_of_the_environment() {
        let command = git_in(Path::new("/work"));
        let gone: Vec<&std::ffi::OsStr> = command
            .get_envs()
            .filter_map(|(name, value)| value.is_none().then_some(name))
            .collect();
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            assert!(gone.contains(&name.as_ref()), "{name}: {gone:?}");
        }
        let args: Vec<&std::ffi::OsStr> = command.get_args().collect();
        assert_eq!(args, ["-C", "/work"]);
    }
}
