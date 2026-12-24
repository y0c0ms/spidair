//! The name search of the Files tab: which folder's paths it looks through, the walk that brings them in, and the ranking
//! of the query over them.
//!
//! The search covers the folder shown and everything below it. Its paths ([`FilesView::index`]) arrive in batches from a
//! walk on threads of its own ([`Walk`]), and each frame ranks the query over the ones that are new, for [`SLICE`] at most:
//! the first matches show while the walk goes on, and a key never waits for it. The paths of the last folders searched are
//! kept ([`FilesView::kept`]), so going back to one, or into a folder below one, reads no disk.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{FilesView, Mode};
use crate::panel::files::fuzzy::Ranking;
use crate::panel::files::index::{INDEX_CAP, Index, Walk};
use crate::panel::files::render::home_dir;

/// The longest one frame or key ranks paths, and the longest it takes them from the walk.
const SLICE: Duration = Duration::from_millis(8);
const DRAIN: Duration = Duration::from_millis(4);
/// Folders whose paths are kept after the search moved to another one (together at most [`INDEX_CAP`] paths).
const KEPT: usize = 8;

/// Drops lists of paths on a thread of their own: giving back the memory of a million paths takes longer than a frame.
fn free<T: Send + 'static>(paths: impl IntoIterator<Item = T>) {
    let paths: Vec<T> = paths.into_iter().collect();
    if !paths.is_empty() {
        std::thread::spawn(move || drop(paths));
    }
}

impl FilesView {
    /// The folder the name search and the contents search cover: the one shown, with everything below it.
    pub(crate) fn scope(&self) -> &Path {
        &self.dir
    }

    /// The name of the folder searched, as the search field and the counts say it.
    pub(crate) fn scope_name(&self) -> String {
        if self.home.as_deref().or(home_dir().as_deref()) == Some(self.scope()) {
            return "~".to_owned();
        }
        super::roots::folder_name(self.scope())
    }

    /// Starts reading the paths of the folder searched on threads of its own, unless that is under way or they are still
    /// fresh. Paths that are only old stay in use until the new ones are whole.
    pub(crate) fn ensure_index(&mut self) {
        let scope = self.scope().to_path_buf();
        if scope.as_os_str().is_empty() || self.walk.as_ref().is_some_and(|walk| walk.root == scope) {
            return;
        }
        self.walk = None;
        self.refresh = None;
        if self.index.root != scope {
            self.switch_index(scope.clone());
        }
        self.search_stopped = false;
        if self.index.fresh() {
            return;
        }
        if self.index.read_at.is_some() {
            self.refresh = Some(Index::of(scope.clone()));
        } else {
            free([std::mem::take(&mut self.index.entries)]);
            self.refind();
        }
        let above = self
            .kept
            .iter()
            .find(|kept| kept.fresh() && !kept.truncated && kept.root != scope && scope.starts_with(&kept.root));
        self.walk = Some(match above {
            Some(above) => Walk::within(Arc::clone(above), scope),
            None => Walk::start(scope),
        });
    }

    /// Makes the index the one of `scope`: the kept one, or an empty one. The paths of the folder searched before are kept.
    fn switch_index(&mut self, scope: PathBuf) {
        let next = match self.kept.iter().position(|kept| kept.root == scope) {
            Some(at) => Arc::unwrap_or_clone(self.kept.remove(at)),
            None => Index::of(scope),
        };
        let before = std::mem::replace(&mut self.index, next);
        if before.read_at.is_some() {
            self.kept.push(Arc::new(before));
        }
        while self.kept.len() > KEPT || self.kept.iter().map(|kept| kept.entries.len()).sum::<usize>() > INDEX_CAP {
            free([self.kept.remove(0)]);
        }
        self.found.clear();
        self.refind();
    }

    /// `r`: no path read so far is trusted any more. With a query there the folder is read again now, else at the next
    /// search.
    pub(super) fn reload_index(&mut self) {
        free(std::mem::take(&mut self.kept));
        self.walk = None;
        self.refresh = None;
        self.index.read_at = self
            .index
            .read_at
            .and_then(|at| at.checked_sub(Duration::from_hours(1)));
        if !self.query.text.trim().is_empty() && self.mode == Mode::Name {
            self.ensure_index();
        }
    }

    /// `esc`: the walk under way stops, and what it found stays.
    pub(super) fn stop_names(&mut self) {
        if self.walk.take().is_some() && self.refresh.take().is_none() {
            self.search_stopped = true;
        }
    }

    /// The paths are dropped, all of them (a view hidden for long). A query that is still there can be searched again.
    pub(super) fn forget_names(&mut self) {
        self.walk = None;
        self.refresh = None;
        free(std::mem::take(&mut self.kept));
        free([std::mem::take(&mut self.index)]);
        self.found.clear();
        self.ranking = Ranking::default();
        self.search_stopped = true;
    }

    /// Whether the view holds paths of the name search.
    pub(super) fn holds_names(&self) -> bool {
        !self.index.entries.is_empty() || !self.kept.is_empty()
    }

    /// Whether more matches of the query may still come: the folder is being read for the first time, or paths that were
    /// read are not matched yet.
    pub(crate) fn names_busy(&self) -> bool {
        (self.walk.is_some() && self.refresh.is_none()) || self.names_unranked()
    }

    /// Whether there are paths the query was not matched against yet.
    pub(super) fn names_unranked(&self) -> bool {
        self.index.root == self.scope() && !self.ranking.done(&self.index.entries)
    }

    /// How many paths match the query (more than the list holds when there are over a thousand).
    pub(crate) fn names_total(&self) -> usize {
        self.ranking.total()
    }

    /// Matches the query again from the first path, when the list shows names. The selection stays on its match when it is
    /// still one.
    pub(crate) fn refind(&mut self) {
        let chosen = self.chosen();
        self.refind_on(chosen);
    }

    /// [`FilesView::refind`], with the selection kept on the path `chosen` when it matches.
    fn refind_on(&mut self, chosen: Option<String>) {
        // An index of another folder (the folder shown moved on) has paths this view cannot open: no matches.
        if self.mode != Mode::Name || self.index.root != self.scope() {
            self.ranking = Ranking::default();
            self.found.clear();
            return;
        }
        self.ranking = Ranking::new(&self.query.text);
        self.rank_slice(chosen);
    }

    /// The path of the selected match.
    fn chosen(&self) -> Option<String> {
        let found = self.found.get(self.selected)?;
        self.index.entries.get(found.at).map(|entry| entry.rel.clone())
    }

    /// Matches the query against the next paths, for [`SLICE`] at most, and puts the matches in the list.
    fn rank_slice(&mut self, chosen: Option<String>) {
        let mut ranking = std::mem::take(&mut self.ranking);
        let changed_only = self.changed_only;
        ranking.advance(
            &self.index.entries,
            |rel| !changed_only || self.change_key(rel).is_some_and(|key| self.changed.contains_key(&key)),
            Some(Instant::now() + SLICE),
        );
        self.found = ranking.found(&self.index.entries);
        self.ranking = ranking;
        if self.showing() != super::Showing::Names {
            return;
        }
        let at = chosen.and_then(|rel| {
            self.found
                .iter()
                .position(|found| self.index.entries.get(found.at).is_some_and(|entry| entry.rel == rel))
        });
        self.selected = at.unwrap_or(self.selected).min(self.found.len().saturating_sub(1));
    }

    /// Takes the paths the walk found since the last frame. When it ended and old paths were in use until now, the new ones
    /// replace them. True when there was something to take.
    fn take_paths(&mut self) -> bool {
        let Some(walk) = &self.walk else {
            return false;
        };
        let index = self.refresh.as_mut().unwrap_or(&mut self.index);
        let before = index.entries.len();
        let ended = walk.drain(index, Instant::now() + DRAIN);
        let changed = ended || index.entries.len() != before;
        if ended {
            self.walk = None;
        }
        if let Some(next) = self.refresh.take_if(|_| ended) {
            let chosen = self.chosen();
            free([std::mem::replace(&mut self.index, next)]);
            self.refind_on(chosen);
        }
        changed
    }

    /// Takes the paths the walk found since the last frame, and matches the query against the new ones. True when the
    /// matches or the counts changed.
    pub(super) fn pump_names(&mut self) -> bool {
        let mut changed = self.take_paths();
        if self.names_unranked() {
            // A better match that arrives takes the first place, and the selection with it until the operator moves it.
            let chosen = self.chosen().filter(|_| self.selected > 0);
            self.rank_slice(chosen);
            changed = true;
        }
        if changed {
            self.flush_open();
        }
        changed
    }

    /// The key the change list holds the path `rel` under: `rel` is relative to the folder searched, the changes to the
    /// project root. None for a path outside the project, where no change is.
    pub(crate) fn change_key(&self, rel: &str) -> Option<String> {
        let slashed = |path: &Path| path.to_string_lossy().replace('\\', "/");
        if let Ok(within) = self.scope().strip_prefix(&self.root) {
            if within.as_os_str().is_empty() {
                return Some(rel.to_owned());
            }
            return Some(format!("{}/{rel}", slashed(within)));
        }
        // The folder searched is above the project.
        let project = slashed(self.root.strip_prefix(self.scope()).ok()?);
        Some(rel.strip_prefix(&project)?.strip_prefix('/')?.to_owned())
    }
}
