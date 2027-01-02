//! The preview a `.tex` source gets in Canvas: built in the background into the cache ([`crate::tex_build`]) and built
//! again when a source of the document changes, as long as its page is the one on show.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime};

use super::App;
use crate::tex_build::{self, Built, TexTools};
use crate::widgets::Level;

/// How often the sources of the previewed document are looked at.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// How long the sources must rest before they are built: a save of many files is one build.
const SETTLE: Duration = Duration::from_millis(600);
/// How often a running build is asked for its answer.
const BUILD_POLL: Duration = Duration::from_millis(100);

/// The tools of the previews, and the document that is watched.
#[derive(Debug)]
pub(super) struct TexPreviews {
    pub(super) tools: TexTools,
    watched: Option<Watched>,
    /// The main files whose `LuaLaTeX` build the operator approved, for this session.
    approved: HashSet<PathBuf>,
}

/// No programs: an app builds previews only with the tools it is given ([`App::set_tex_tools`]), so no test runs TeX
/// by opening a file.
impl Default for TexPreviews {
    fn default() -> Self {
        let mut tools = TexTools::from_env();
        tools.search.clear();
        Self {
            tools,
            watched: None,
            approved: HashSet::new(),
        }
    }
}

#[derive(Debug)]
struct Watched {
    root: PathBuf,
    /// The source and line whose page is asked for.
    file: PathBuf,
    line: u32,
    /// The sources the last build started from, and as they were last looked at.
    built: Vec<(PathBuf, SystemTime, u64)>,
    seen: Vec<(PathBuf, SystemTime, u64)>,
    changed: Instant,
    next_look: Instant,
    building: Option<Receiver<Built>>,
    /// No page is shown yet: the build brings it to Canvas.
    wanted: bool,
}

impl TexPreviews {
    /// The tools a build of the document at `root` runs with.
    fn tools_for(&self, root: &Path) -> TexTools {
        let mut tools = self.tools.clone();
        tools.lua = self.approved.contains(root);
        tools
    }

    /// Whether the document at `root` is not built until the operator says so.
    pub(super) fn held(&self, root: &Path) -> bool {
        self.tools_for(root).needs_yes(root)
    }

    /// Watches the document at `root`, and builds it when `build` says its preview is old.
    pub(super) fn watch(&mut self, root: &Path, file: &Path, line: u32, build: bool, wanted: bool) {
        let now = Instant::now();
        let running = self.watched.take().filter(|w| w.root == root).and_then(|w| w.building);
        let sources = tex_build::fingerprint(root);
        let building =
            running.or_else(|| build.then(|| tex_build::compile_in_turn(root.to_path_buf(), self.tools_for(root))));
        self.watched = Some(Watched {
            root: root.to_path_buf(),
            file: file.to_path_buf(),
            line,
            built: sources.clone(),
            seen: sources,
            changed: now,
            next_look: now + LOOK_EVERY,
            building,
            wanted,
        });
    }

    pub(super) fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let watched = self.watched.as_ref()?;
        Some(if watched.building.is_some() {
            now + BUILD_POLL
        } else {
            watched.next_look
        })
    }
}

impl App {
    /// The programs that build the previews of `.tex` sources, and where they are kept.
    pub fn set_tex_tools(&mut self, tools: TexTools) {
        self.tex.tools = tools;
    }

    /// Shows or takes down the `Build` row over the source `file`.
    pub(super) fn hold_build(&mut self, file: &Path, held: bool) {
        if let Some(view) = self.edit.view_of(file) {
            view.hold_build(held);
            self.dirty = true;
        }
    }

    /// The operator pressed `Build` over the source `file`: its document builds from now on, this session.
    pub(super) fn approve_build(&mut self, file: &Path, now: Instant) {
        let Some(root) = self.root_of(file) else {
            return;
        };
        self.tex.approved.insert(root);
        self.hold_build(file, false);
        if let Err(why) = self.show_tex_page(file, 1)
            && !why.starts_with("building")
        {
            self.widgets.notify(format!("no page: {why}"), Level::Info, now);
        }
    }

    /// Takes what a build answered and looks at the sources; true when something moved.
    pub(super) fn tick_tex_preview(&mut self, now: Instant) -> bool {
        let Some(watched) = &mut self.tex.watched else {
            return false;
        };
        if let Some(built) = watched.building.as_ref().and_then(|rx| rx.try_recv().ok()) {
            watched.building = None;
            let name = super::edit::file_label(&watched.root);
            match built {
                Ok(()) => self.tex_built(now),
                Err(e) => self
                    .widgets
                    .notify(format!("preview of {name} not built: {e}"), Level::Error, now),
            }
            return true;
        }
        if watched.building.is_some() || now < watched.next_look {
            return false;
        }
        watched.next_look = now + LOOK_EVERY;
        // Nothing is built for a page that is not on show any more.
        let preview = self.tex.tools.preview(&watched.root);
        let beside = watched.root.with_extension("pdf");
        let on_show = self
            .side
            .views_mut()
            .any(|view| view.open_document().is_some_and(|pdf| pdf == preview || pdf == beside));
        if !on_show && !watched.wanted {
            self.tex.watched = None;
            return false;
        }
        let sources = tex_build::fingerprint(&watched.root);
        if sources != watched.seen {
            watched.seen = sources;
            watched.changed = now;
            return false;
        }
        if watched.seen == watched.built || now < watched.changed + SETTLE {
            return false;
        }
        watched.built.clone_from(&watched.seen);
        let (root, file) = (watched.root.clone(), watched.file.clone());
        let held = self.tex.held(&root);
        self.hold_build(&file, held);
        if held {
            return true;
        }
        let building = tex_build::compile_in_turn(root.clone(), self.tex.tools_for(&root));
        if let Some(watched) = &mut self.tex.watched {
            watched.building = Some(building);
        }
        self.widgets.notify("building the preview…", Level::Info, now);
        true
    }

    /// The build succeeded: the page comes to Canvas if none was there, else the one on show follows.
    fn tex_built(&mut self, now: Instant) {
        let Some(watched) = &mut self.tex.watched else {
            return;
        };
        let (root, file, line) = (watched.root.clone(), watched.file.clone(), watched.line);
        if std::mem::take(&mut watched.wanted) {
            if self.edit.has(&file)
                && let Err(why) = self.show_tex_page(&file, line)
            {
                self.widgets.notify(format!("no preview: {why}"), Level::Warning, now);
            }
            return;
        }
        // The operator's own PDF, now older than the sources, gives way too. The view reads a rebuilt file itself.
        let preview = self.tex.tools.preview(&root);
        let beside = root.with_extension("pdf");
        let behind = self
            .side
            .views_mut()
            .find(|view| view.open_document() == Some(beside.as_path()));
        if let Some(view) = behind {
            view.open_file(&preview);
        }
        self.dirty = true;
    }
}

#[cfg(test)]
#[path = "tex_preview_tests.rs"]
mod tests;
