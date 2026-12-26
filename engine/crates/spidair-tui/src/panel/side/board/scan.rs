//! The Board's reading, off the screen's thread: git says which cards are not committed, and on a busy disk it can take
//! seconds, in which no key would be taken and nothing drawn.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use super::card::{CHANGES_DIR, Card, CardStore, Row, repo_root, unsaved_paths};
use super::{BoardView, Cursor, cutoff_day};

/// How often the Board looks for the answer of a scan under way.
pub(super) const POLL: Duration = Duration::from_millis(30);

/// What a scan read.
pub(super) struct Scan {
    /// The repository top level of the folder, `None` outside one.
    pub(super) root: Option<PathBuf>,
    pub(super) cards: Vec<Card>,
    /// The files git reports as changed.
    pub(super) unsaved: HashSet<PathBuf>,
    /// The parsed cards by file, for the next scan.
    pub(super) store: CardStore,
}

/// Reads the cards of the repository `cwd` is in; `root` is its top level when it is known already.
fn read(cwd: &Path, root: Option<PathBuf>, mut store: CardStore) -> Scan {
    let root = root.or_else(|| repo_root(cwd));
    let (mut cards, mut unsaved) = (Vec::new(), HashSet::new());
    if let Some(root) = &root {
        unsaved = unsaved_paths(root);
        cards = store.refresh(&root.join(CHANGES_DIR), &unsaved);
    }
    Scan {
        root,
        cards,
        unsaved,
        store,
    }
}

/// A scan under way.
pub(super) struct Scanning(Receiver<Scan>);

impl Scanning {
    /// Starts a scan on a thread of its own; `None` when the system has no thread to give.
    pub(super) fn start(cwd: PathBuf, root: Option<PathBuf>, store: CardStore) -> Option<Self> {
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("board-scan".into())
            .spawn(move || tx.send(read(&cwd, root, store)).ok())
            .ok()?;
        Some(Self(rx))
    }

    /// What it read: `Err` while it reads, `Ok(None)` when its thread ended without an answer.
    pub(super) fn answer(&self) -> Result<Option<Scan>, ()> {
        match self.0.try_recv() {
            Ok(scan) => Ok(Some(scan)),
            Err(TryRecvError::Disconnected) => Ok(None),
            Err(TryRecvError::Empty) => Err(()),
        }
    }
}

impl BoardView {
    /// Starts reading the cards again, on a thread of its own; [`Self::take_scan`] takes what it read.
    pub(super) fn scan(&mut self, now: Instant) {
        let Some(cwd) = self.cwd.clone() else {
            return;
        };
        // The top level found before is this folder's: `set_cwd` forgets it.
        let root = self.root.as_ref().and_then(|(_, root)| root.clone());
        self.scanned = Some(now);
        self.scanning = Scanning::start(cwd, root, std::mem::take(&mut self.store));
    }

    /// Takes what the scan under way has read. Returns true when the cards changed.
    pub(super) fn take_scan(&mut self) -> bool {
        let Some(Ok(answer)) = self.scanning.as_ref().map(Scanning::answer) else {
            return false;
        };
        self.scanning = None;
        let (Some(scan), Some(cwd)) = (answer, self.cwd.clone()) else {
            return false;
        };
        let Scan {
            root,
            cards,
            unsaved,
            store,
        } = scan;
        let first = self.root.replace((cwd, root)).is_none();
        self.unsaved = unsaved;
        self.store = store;
        self.show(cards) || first
    }

    /// The cards after a write to card `id`, at once: the files are read here, and git, which can be slow, is asked again by
    /// the next scan. One under way read them before the write.
    pub(super) fn reread(&mut self, id: &str) {
        self.scanning = None;
        self.scanned = None;
        if let Some(path) = self.card(id).map(|c| c.path.clone()) {
            self.unsaved.insert(path);
        }
        let Some((_, Some(root))) = &self.root else { return };
        let cards = self.store.refresh(&root.join(CHANGES_DIR), &self.unsaved);
        self.show(cards);
    }

    /// Shows `cards`, and the tab's state follows them: the selected card stays selected wherever it is now, and details whose
    /// card is gone close. Returns true when the cards changed.
    pub(super) fn show(&mut self, cards: Vec<Card>) -> bool {
        let changed = cards != self.cards;
        self.old.cutoff = cutoff_day();
        self.cards = cards;
        self.keep_selection();
        if let Some(id) = self.opened.clone()
            && !self.cards.iter().any(|c| c.id == id)
        {
            self.close();
        }
        changed
    }

    /// Keeps the cursor on its card. When that is gone it goes to the row's nearest one, and from an empty row to the first
    /// row with a card, so a Board with cards always has one selected.
    pub(super) fn keep_selection(&mut self) {
        if let Some(at) = self.selected_id.as_ref().and_then(|id| self.position_of(id)) {
            self.cursor = at;
            return;
        }
        let len = self.row_items(Row::ALL[self.cursor.row]).len();
        self.cursor.index = self.cursor.index.min(len.saturating_sub(1));
        if len == 0
            && let Some(row) = Row::ALL.iter().position(|row| !self.row_items(*row).is_empty())
        {
            self.cursor = Cursor { row, index: 0 };
        }
        self.remember_selection();
    }

    /// Keeps the id of the card at the cursor.
    pub(super) fn remember_selection(&mut self) {
        self.selected_id = self.selected().map(|i| self.cards[i].id.clone());
    }
}
