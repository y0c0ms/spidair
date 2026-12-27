//! The roots row of the Files tab: the folders the tab jumps to, in the order they are drawn and numbered.
//!
//! The order is fixed: the session folder first, then the repository root (when it is not the session folder), the
//! worktrees of the repository, the home folder, the filesystem root (on Windows one per drive detected at start),
//! the pinned folders of the settings in the order the operator set, the roots an extension adds, and last the view
//! root (the folder Shift+Enter set, see the Files tab). A folder that is not there is left out; one that has not answered
//! yet, or does not (a network drive that is not connected), is listed and says so. A pinned folder is
//! listed even when another root already shows its folder (the pin is what the operator asked for). A name two roots
//! share gets its parent in front (`spidair/engine` next to `wt-midconvo/engine`). More than [`WORKTREE_GROUP_OVER`] worktrees are one [`Item::Worktrees`] button rather than
//! one each.
//!
//! The model is pure: [`build`] and [`items`] take what the view read from the disk ([`Sources`]) and return the list,
//! so the order, the labels and the grouping are tested without a terminal.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::folders::There;
use crate::git_child;

/// Worktrees above this many are grouped under one button.
pub const WORKTREE_GROUP_OVER: usize = 3;

/// What a root is, which picks its glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The session's folder.
    Session,
    /// The repository the session folder sits in, when that is not the session folder.
    Repo,
    /// A worktree of the repository.
    Worktree,
    /// The home folder.
    Home,
    /// A filesystem root: `/`, or a drive on Windows.
    Filesystem,
    /// A folder pinned in the settings (`files.pins`).
    Pin,
    /// A folder an extension added.
    Extension,
    /// The view root: the folder Shift+Enter made the root of the Files tab's view (not a pin).
    View,
}

/// One root: its kind, its folder and the label its button shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    /// What the root is.
    pub kind: Kind,
    /// The folder it opens.
    pub path: PathBuf,
    /// The text of its button, without the number and the glyph.
    pub label: String,
    /// Whether the folder answered. A root that is [`There::No`] is not listed.
    pub there: There,
}

/// A root an extension added: its label and its folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionRoot {
    /// The button's text.
    pub label: String,
    /// The folder it opens.
    pub path: PathBuf,
}

/// One button of the roots row, in the order it is drawn: a single root, or the worktrees grouped under one button
/// (the indices are into the roots).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// A root's own button.
    Root(usize),
    /// The worktrees' button, which opens a menu of them.
    Worktrees(Vec<usize>),
}

/// What the roots are built from: the folders the view has read.
pub struct Sources<'a> {
    /// The session's folder.
    pub session: &'a Path,
    /// The repository root, when the session folder sits in one.
    pub repo: Option<&'a Path>,
    /// The worktrees of the repository (see [`worktrees`]), the repository's own folder among them or not.
    pub worktrees: &'a [PathBuf],
    /// The home folder.
    pub home: Option<&'a Path>,
    /// The filesystem roots (see [`filesystem`]).
    pub filesystem: &'a [PathBuf],
    /// The pinned folders, in the order the operator set.
    pub pins: &'a [PathBuf],
    /// The roots extensions added.
    pub extensions: &'a [ExtensionRoot],
    /// The view root, when Shift+Enter set one.
    pub view: Option<&'a Path>,
}

impl Sources<'_> {
    /// Every folder but the session's, which the app runs in: the ones to ask about before [`build`].
    pub fn folders(&self) -> impl Iterator<Item = &Path> {
        let owned = [self.worktrees, self.filesystem, self.pins].into_iter().flatten();
        owned
            .map(PathBuf::as_path)
            .chain([self.repo, self.home, self.view].into_iter().flatten())
            .chain(self.extensions.iter().map(|extension| extension.path.as_path()))
    }
}

/// The roots, in the on-screen order, each folder once (the first place it appears wins) and without the folders `is_there`
/// knows to be missing, with the labels disambiguated. Nothing is read from the disk.
#[must_use]
pub fn build(src: &Sources<'_>, is_there: impl Fn(&Path) -> There) -> Vec<Root> {
    let mut roots = Vec::new();
    let add = |roots: &mut Vec<Root>, kind, path: &Path, label| {
        let there = if kind == Kind::Session {
            There::Yes
        } else {
            is_there(path)
        };
        add(roots, kind, path, label, there);
    };
    if !src.session.as_os_str().is_empty() {
        add(&mut roots, Kind::Session, src.session, "session".to_owned());
    }
    if let Some(repo) = src.repo {
        add(&mut roots, Kind::Repo, repo, folder_name(repo));
    }
    for worktree in src.worktrees {
        add(&mut roots, Kind::Worktree, worktree, folder_name(worktree));
    }
    if let Some(home) = src.home {
        add(&mut roots, Kind::Home, home, "home".to_owned());
    }
    for root in src.filesystem {
        add(&mut roots, Kind::Filesystem, root, filesystem_label(root));
    }
    for pin in src.pins {
        add(&mut roots, Kind::Pin, pin, folder_name(pin));
    }
    for extension in src.extensions {
        add(&mut roots, Kind::Extension, &extension.path, extension.label.clone());
    }
    if let Some(view) = src.view {
        add(&mut roots, Kind::View, view, folder_name(view));
    }
    disambiguate(&mut roots);
    roots
}

/// Appends a root for `path` when it is not missing and not listed yet. A pin is listed unless another pin has the
/// folder; any other root is left out when a root already has it.
fn add(roots: &mut Vec<Root>, kind: Kind, path: &Path, label: String, there: There) {
    let listed = |root: &&Root| root.path == path && (kind != Kind::Pin || root.kind == Kind::Pin);
    if there == There::No || roots.iter().any(|root| listed(&root)) {
        return;
    }
    roots.push(Root {
        kind,
        path: path.to_path_buf(),
        label,
        there,
    });
}

/// The last component of `path` (its whole text when it has none).
pub(crate) fn folder_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.to_string_lossy().into_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The label of a filesystem root: `/`, or `C:` for `C:\`.
pub(crate) fn filesystem_label(path: &Path) -> String {
    let text = path.to_string_lossy();
    let trimmed = text.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Puts the parent folder in front of the label of a folder-named root whose name another root shares.
fn disambiguate(roots: &mut [Root]) {
    let labels: Vec<String> = roots.iter().map(|root| root.label.clone()).collect();
    for root in roots.iter_mut().filter(|root| {
        matches!(root.kind, Kind::Repo | Kind::Worktree | Kind::Pin | Kind::View)
            && labels.iter().filter(|l| **l == root.label).count() > 1
    }) {
        if let Some(parent) = root.path.parent().and_then(Path::file_name) {
            root.label = format!("{}/{}", parent.to_string_lossy(), root.label);
        }
    }
    // Every other root kind sharing a name gets its parent in front by the same rule (second pass so a name two roots
    // share never hides one of them).
    for root in roots.iter_mut().filter(|root| {
        matches!(
            root.kind,
            Kind::Session | Kind::Home | Kind::Filesystem | Kind::Extension
        ) && labels.iter().filter(|l| **l == root.label).count() > 1
    }) {
        if let Some(parent) = root.path.parent().and_then(Path::file_name) {
            root.label = format!("{}/{}", parent.to_string_lossy(), root.label);
        }
    }
}

/// The buttons of `roots` in the order they are drawn: each root, except that the worktrees are one button when there
/// are more than [`WORKTREE_GROUP_OVER`] of them.
#[must_use]
pub fn items(roots: &[Root]) -> Vec<Item> {
    let worktrees: Vec<usize> = roots
        .iter()
        .enumerate()
        .filter(|(_, root)| root.kind == Kind::Worktree)
        .map(|(at, _)| at)
        .collect();
    let grouped = worktrees.len() > WORKTREE_GROUP_OVER;
    let mut items = Vec::with_capacity(roots.len());
    let mut group_placed = false;
    for (at, root) in roots.iter().enumerate() {
        if grouped && root.kind == Kind::Worktree {
            if !group_placed {
                items.push(Item::Worktrees(worktrees.clone()));
                group_placed = true;
            }
        } else {
            items.push(Item::Root(at));
        }
    }
    items
}

/// The worktrees of the repository at `repo`, from `git worktree list`. Empty outside a repository, or when git fails
/// (no git on the machine is no error here: the row just has no worktrees).
#[must_use]
pub fn worktrees(repo: &Path) -> Vec<PathBuf> {
    if repo.as_os_str().is_empty() {
        return Vec::new();
    }
    let mut command = Command::new("git");
    command.arg("-C").arg(repo).args(["worktree", "list", "--porcelain"]);
    let Ok(output) = git_child::output(&mut command) else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(PathBuf::from)
        .collect()
}

/// What a drive letter is, as the drive probe tells it (see [`probe_drives`]).
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveKind {
    /// A local disk (a fixed or a removable one: the probe cannot tell them apart, see [`probe_drives`]).
    Local,
    /// A mapped network drive. Never listed: it is an SMB share, not the operator's folder.
    Network,
}

/// The filesystem roots for the drive letters `A..Z` that `kind_of` reports as local disks, in letter order. The root of
/// a letter is its `X:\`. A drive `kind_of` does not answer for is left out, and so is one of any other kind.
#[cfg(any(windows, test))]
#[must_use]
pub fn drives(kind_of: impl Fn(char) -> Option<DriveKind>) -> Vec<PathBuf> {
    ('A'..='Z')
        .filter(|&letter| kind_of(letter) == Some(DriveKind::Local))
        .map(|letter| PathBuf::from(format!("{letter}:\\")))
        .collect()
}

/// The filesystem roots of this machine, read when the view starts: `/`. On Windows there are none yet; the drives come
/// from [`probe_drives`].
#[must_use]
pub fn filesystem() -> Vec<PathBuf> {
    if cfg!(windows) {
        Vec::new()
    } else {
        vec![PathBuf::from("/")]
    }
}

/// How long the drive probe waits for the drives to answer. A drive that has not answered by then is left out (a
/// disconnected network drive can take the SMB timeout, tens of seconds).
#[cfg(windows)]
const DRIVE_PROBE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Starts reading the drives of this machine on threads of their own (Windows only; `None` elsewhere, where
/// [`filesystem`] is the whole list). The list is sent once every drive has answered or [`DRIVE_PROBE_WAIT`] has
/// passed, so the view never waits for a drive.
///
/// The crate forbids `unsafe`, so `GetDriveTypeW` is not called (no safe wrapper of it is in the dependency tree). A
/// drive is `Local` when its `X:\` canonicalizes to a local path, and `Network` when the path comes back as a
/// `\\?\UNC\` one (Windows resolves a mapped drive to its share). That reads the drive, so it runs on a thread per
/// letter: a stalled network drive is left out after the wait, and the view never waits for it.
#[cfg(windows)]
#[must_use]
pub fn probe_drives() -> Option<std::sync::mpsc::Receiver<Vec<PathBuf>>> {
    use std::collections::HashMap;
    use std::sync::mpsc::channel;
    use std::time::Instant;

    let (answers_tx, answers_rx) = channel();
    for letter in 'A'..='Z' {
        let answers_tx = answers_tx.clone();
        std::thread::spawn(move || {
            let _ = answers_tx.send((letter, drive_kind(letter)));
        });
    }
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let deadline = Instant::now() + DRIVE_PROBE_WAIT;
        let mut answers: HashMap<char, Option<DriveKind>> = HashMap::new();
        while answers.len() < 26 {
            let Ok((letter, kind)) = answers_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) else {
                break;
            };
            answers.insert(letter, kind);
        }
        let _ = tx.send(drives(|letter| answers.get(&letter).copied().flatten()));
    });
    Some(rx)
}

/// Starts no probe off Windows: the filesystem root is `/`, already listed by [`filesystem`].
#[cfg(not(windows))]
#[must_use]
pub fn probe_drives() -> Option<std::sync::mpsc::Receiver<Vec<PathBuf>>> {
    None
}

/// The kind of drive `letter` is, from its root's canonical path (see [`probe_drives`]). `None` when there is no drive.
#[cfg(windows)]
fn drive_kind(letter: char) -> Option<DriveKind> {
    let root = PathBuf::from(format!("{letter}:\\"));
    let canonical = std::fs::canonicalize(root).ok()?;
    let text = canonical.to_string_lossy();
    Some(if text.starts_with(r"\\?\UNC\") {
        DriveKind::Network
    } else {
        DriveKind::Local
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The roots of `src` as the disk of this machine has them.
    fn build(src: &Sources<'_>) -> Vec<Root> {
        super::build(src, |path| if path.is_dir() { There::Yes } else { There::No })
    }

    #[test]
    fn a_folder_that_has_not_answered_is_listed_and_a_missing_one_is_not() {
        let (session, share, gone) = (Path::new("/work"), PathBuf::from("/mnt/share"), PathBuf::from("/gone"));
        let pins = [share.clone(), gone.clone()];
        let src = Sources {
            session,
            repo: None,
            worktrees: &[],
            home: None,
            filesystem: &[],
            pins: &pins,
            extensions: &[],
            view: None,
        };
        assert_eq!(
            src.folders().collect::<Vec<_>>(),
            [share.as_path(), gone.as_path()],
            "the session is not asked"
        );
        let roots = super::build(&src, |path| if path == share { There::Silent } else { There::No });
        let listed: Vec<_> = roots.iter().map(|root| (root.kind, root.there)).collect();
        assert_eq!(listed, [(Kind::Session, There::Yes), (Kind::Pin, There::Silent)]);
    }

    fn dir(root: &Path, rel: &str) -> PathBuf {
        let path = root.join(rel);
        std::fs::create_dir_all(&path).expect("mkdir");
        path
    }

    #[test]
    fn the_roots_are_in_the_order_the_row_draws_them() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = tmp.path();
        let session = dir(base, "work/spidair");
        let repo = dir(base, "work/spidair-repo");
        let worktree = dir(base, "wt/alpha");
        let home = dir(base, "home");
        let fs = dir(base, "fs");
        let pin = dir(base, "pins/notes");
        let ext = dir(base, "ext/dash");
        let roots = build(&Sources {
            session: &session,
            repo: Some(repo.as_path()),
            worktrees: std::slice::from_ref(&worktree),
            home: Some(home.as_path()),
            filesystem: std::slice::from_ref(&fs),
            pins: std::slice::from_ref(&pin),
            extensions: &[ExtensionRoot {
                label: "dash".to_owned(),
                path: ext,
            }],
            view: None,
        });
        let kinds: Vec<Kind> = roots.iter().map(|r| r.kind).collect();
        assert_eq!(
            kinds,
            [
                Kind::Session,
                Kind::Repo,
                Kind::Worktree,
                Kind::Home,
                Kind::Filesystem,
                Kind::Pin,
                Kind::Extension
            ]
        );
        assert_eq!(
            roots[0].label, "session",
            "session is always first and labelled `session`"
        );
        assert_eq!(roots[1].label, "spidair-repo");
        assert_eq!(roots[3].label, "home");
        assert_eq!(roots[6].label, "dash");
    }

    #[test]
    fn a_missing_folder_is_left_out_and_a_repeated_one_is_listed_once() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let session = dir(tmp.path(), "s");
        let gone = tmp.path().join("gone");
        let roots = build(&Sources {
            session: &session,
            repo: Some(session.as_path()),
            worktrees: std::slice::from_ref(&gone),
            home: None,
            filesystem: &[],
            pins: &[session.clone(), gone.clone()],
            extensions: &[],
            view: None,
        });
        assert_eq!(
            roots.iter().map(|r| r.kind).collect::<Vec<_>>(),
            [Kind::Session, Kind::Pin],
            "the repository is the session folder (listed once), the worktree is missing, the pin of the session folder is listed"
        );
    }

    #[test]
    fn a_pin_of_a_folder_another_root_shows_is_listed_and_a_view_root_comes_last() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let session = dir(tmp.path(), "s");
        let other = dir(tmp.path(), "o");
        let ext = dir(tmp.path(), "ext");
        let roots = build(&Sources {
            session: &session,
            repo: None,
            worktrees: &[],
            home: None,
            filesystem: &[],
            pins: std::slice::from_ref(&session),
            extensions: &[ExtensionRoot {
                label: "dash".to_owned(),
                path: ext,
            }],
            view: Some(other.as_path()),
        });
        let kinds: Vec<Kind> = roots.iter().map(|r| r.kind).collect();
        assert_eq!(kinds, [Kind::Session, Kind::Pin, Kind::Extension, Kind::View]);
        assert_eq!(roots[3].label, "o");
    }

    #[test]
    fn two_roots_with_one_name_show_their_parents() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let session = dir(tmp.path(), "a");
        let first = dir(tmp.path(), "spidair/engine");
        let second = dir(tmp.path(), "wt-midconvo/engine");
        let roots = build(&Sources {
            session: &session,
            repo: None,
            worktrees: &[first, second],
            home: None,
            filesystem: &[],
            pins: &[],
            extensions: &[],
            view: None,
        });
        let labels: Vec<&str> = roots.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["session", "spidair/engine", "wt-midconvo/engine"]);
    }

    #[test]
    fn worktrees_group_under_one_button_only_above_three() {
        let root = |kind, label: &str| Root {
            kind,
            path: PathBuf::from(label),
            label: label.to_owned(),
            there: There::Yes,
        };
        let three = vec![
            root(Kind::Session, "s"),
            root(Kind::Worktree, "w1"),
            root(Kind::Worktree, "w2"),
            root(Kind::Worktree, "w3"),
        ];
        assert_eq!(
            items(&three),
            [Item::Root(0), Item::Root(1), Item::Root(2), Item::Root(3)],
            "three worktrees are three buttons"
        );
        let four = vec![
            root(Kind::Session, "s"),
            root(Kind::Home, "h"),
            root(Kind::Worktree, "w1"),
            root(Kind::Worktree, "w2"),
            root(Kind::Worktree, "w3"),
            root(Kind::Worktree, "w4"),
            root(Kind::Pin, "p"),
        ];
        assert_eq!(
            items(&four),
            [
                Item::Root(0),
                Item::Root(1),
                Item::Worktrees(vec![2, 3, 4, 5]),
                Item::Root(6)
            ],
            "four and more: one group, placed where the first worktree was"
        );
    }

    #[test]
    fn a_filesystem_label_is_the_slash_or_the_drive() {
        assert_eq!(filesystem_label(Path::new("/")), "/");
        assert_eq!(filesystem_label(Path::new("C:\\")), "C:");
        assert_eq!(filesystem_label(Path::new("D:/")), "D:");
    }

    #[test]
    fn only_local_drives_are_filesystem_roots_and_a_network_drive_is_not() {
        // A fake drive-type source: C: is fixed, E: removable, P: and Q: mapped network drives, D: has no drive.
        let kind_of = |letter: char| match letter {
            'C' | 'E' => Some(DriveKind::Local),
            'P' | 'Q' => Some(DriveKind::Network),
            _ => None,
        };
        assert_eq!(
            drives(kind_of),
            [PathBuf::from("C:\\"), PathBuf::from("E:\\")],
            "the local drives in letter order; the network drives and the empty letters are left out"
        );
        assert!(
            drives(|_| None).is_empty(),
            "a probe that answers for no drive lists none"
        );
    }

    /// The Windows probe lists the system drive, and no share (a `\\` path), within its wait.
    #[cfg(windows)]
    #[test]
    fn the_drive_probe_lists_the_system_drive_and_no_share() {
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
        let answered = probe_drives()
            .expect("the probe starts on Windows")
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the probe answers");
        assert!(
            answered.contains(&PathBuf::from(format!("{system}\\"))),
            "the system drive is a root: {answered:?}"
        );
        assert!(
            answered.iter().all(|root| !root.to_string_lossy().starts_with(r"\\")),
            "no share is a root: {answered:?}"
        );
    }

    #[test]
    fn worktrees_outside_a_repository_are_none() {
        let tmp = tempfile::tempdir().expect("tempdir");
        assert!(worktrees(Path::new("")).is_empty(), "no folder, no git");
        assert!(
            worktrees(tmp.path()).is_empty(),
            "a folder outside a repository has none"
        );
    }
}
