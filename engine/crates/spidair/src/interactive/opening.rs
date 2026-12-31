//! The start's screen while the engine loads (`spidair_tui::app::Opening`): which one it is, and the steps it names.

use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use spidair::config::{AgentDir, Config, Env};
use spidair_session::with_load_progress;
use spidair_tui::Theme;
use spidair_tui::app::{LoadStep, Look, Opening, animates, follow_marks};
use spidair_tui::boot::glyph::GlyphTier;
use spidair_tui::prompt_frame::icons::{IconMode, detect_mode};

use super::{icon_mode, start_theme};
use crate::args::Args;
use crate::{cmd_io, setup};

/// Sessions smaller than this load without a loading bar where the animation does not run: the bar would only flash.
const LOADING_MIN_BYTES: u64 = 1 << 20;

/// The start's screen, before anything is read: it draws nothing yet, and shows itself when the start takes long, whatever
/// holds it (see [`Opening::start`]).
pub(crate) fn start() -> Option<Arc<Opening>> {
    // Before the screen is taken: on Windows only the Browser tab has every terminal asked what it can draw.
    if AgentDir::locate().is_ok_and(|dir| cmd_io::browser_tab_on(dir.path())) {
        spidair_tui::panel::image::browser_tab_is_on();
    }
    let plain = Look {
        theme: Theme::default(),
        tier: tier(detect_mode(&|name: &str| std::env::var(name).ok())),
    };
    let opening = Arc::new(Opening::start(plain, steps(0, false, None))?);
    follow_marks(&opening);
    Some(opening)
}

/// Plays the boot animation from now on: the engine loads meanwhile. Not where it is off (the setting, `SPIDAIR_BOOT`,
/// `NO_COLOR`, a glyph set without the mascot, a small terminal).
pub(super) fn animate(opening: Option<&Arc<Opening>>, agent_dir: &Path, env: &Env) {
    let on = cmd_io::boot_animation_on(agent_dir, env.get("SPIDAIR_BOOT").as_deref());
    let look = look(agent_dir, env);
    if let Some(opening) = opening.filter(|_| animates(on, look.tier)) {
        opening.show(true, look);
    }
}

/// Tells the opening which session the start reads. Without the animation, a big session gets the loading bar now.
pub(super) fn with_session(opening: Option<&Arc<Opening>>, args: &Args, config: &Config, cwd: &Path) {
    let session = setup::session_to_load(args, config, cwd)
        .and_then(|path| std::fs::metadata(&path).ok().map(|meta| (path, meta.len())))
        .filter(|(_, size)| *size >= LOADING_MIN_BYTES);
    let (Some(opening), Some((path, size))) = (opening, session) else {
        return;
    };
    let mut index = path.into_os_string();
    index.push(".idx");
    let indexed = Path::new(&index).exists();
    let kept = config.dir().path().join("cache").join(TIMES_FILE);
    let steps = steps(size, indexed, Times::read(&kept).as_ref());
    let done = move |took: Vec<(&'static str, Duration)>| Times::of(size, indexed, &took).write(&kept);
    opening.session(size, steps, Box::new(done));
    opening.show(false, look(config.dir().path(), &Env::process()));
}

/// The theme and glyph set the app will have (see `ui_app`).
fn look(agent_dir: &Path, env: &Env) -> Look {
    Look {
        theme: start_theme(agent_dir).0,
        tier: tier(icon_mode::load(env, std::env::current_exe().ok().as_deref())),
    }
}

fn tier(icons: IconMode) -> GlyphTier {
    match icons {
        IconMode::Nerd => GlyphTier::Nerd,
        IconMode::Unicode => GlyphTier::Unicode,
        IconMode::Ascii => GlyphTier::Ascii,
    }
}

/// What the steps of the last big start took on this machine (`<agent dir>/cache/start-steps.json`): what the next one is
/// expected to take, so that the bar moves evenly here and not only where the table below was measured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Times {
    /// The size of the session file, and whether its index was there.
    size: u64,
    indexed: bool,
    /// Milliseconds by the mark that ends the step.
    ms: BTreeMap<String, u64>,
}

const TIMES_FILE: &str = "start-steps.json";

impl Times {
    fn of(size: u64, indexed: bool, took: &[(&'static str, Duration)]) -> Self {
        let ms = |d: &Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        Self {
            size,
            indexed,
            ms: took.iter().map(|(mark, d)| ((*mark).to_owned(), ms(d))).collect(),
        }
    }

    fn read(file: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(file).ok()?).ok()
    }

    /// A start does not fail over its bar: what cannot be written is measured again.
    fn write(&self, file: &Path) {
        if let (Some(dir), Ok(text)) = (file.parent(), serde_json::to_vec(self)) {
            std::fs::create_dir_all(dir).ok();
            std::fs::write(file, text).ok();
        }
    }

    /// The expected time of a step for a file of `size` bytes; a step that reads the session takes longer for a bigger one.
    fn expected(&self, mark: &str, size: u64, indexed: bool, grows: bool) -> Option<u64> {
        let ms = *self.ms.get(mark).filter(|_| self.indexed == indexed)?;
        // At least a millisecond: a step without a share of the bar would jump over its name.
        let scaled = if grows {
            ms.saturating_mul(size) / self.size.max(1)
        } else {
            ms
        };
        Some(scaled.max(1))
    }
}

/// The steps of a start that reads a session file of `size` bytes, by the startup mark that ends each. Their times are the
/// last start's (`kept`), else the ones measured with a 160 MB session (docs/engine/tui-perf.md, "Load times"): a fixed
/// part, and one that grows with the file. Without an index (`indexed`) the whole file is scanned first.
fn steps(size: u64, indexed: bool, kept: Option<&Times>) -> Vec<LoadStep> {
    let step = |ends, label, fixed: u64, per_100_mb: u64| {
        let measured = kept.and_then(|times| times.expected(ends, size, indexed, per_100_mb > 0));
        let ms = measured.unwrap_or(fixed + per_100_mb.saturating_mul(size) / 100_000_000);
        LoadStep {
            ends,
            label,
            expected: Duration::from_millis(ms),
            reads_file: ends == "session_open",
        }
    };
    vec![
        step("models", "Loading the models", 10, 0),
        step("agents", "Loading the agents and tools", 5, 0),
        step("session_open", "Loading file", 10, if indexed { 25 } else { 600 }),
        step("build_context", "Reading the conversation", 10, 65),
        step("job_restore", "Restoring the tools", 10, 170),
        step("history_shown", "Showing the conversation", 20, 20),
        step("first_draw", "Opening the prompt", 10, 0),
    ]
}

/// Runs `f` with the bytes it reads from the session reported to the opening, when there is one. Only for work on this
/// thread: the observer is set for the thread, and `f` must not await.
pub(super) fn while_loading<T>(opening: Option<&Arc<Opening>>, f: impl FnOnce() -> T) -> T {
    let Some(opening) = opening else {
        return f();
    };
    let opening = Arc::clone(opening);
    with_load_progress(Rc::new(move |bytes| opening.read(bytes)), f)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expected(steps: &[LoadStep], mark: &str) -> u128 {
        let step = steps
            .iter()
            .find(|step| step.ends == mark)
            .expect("a step of the table");
        step.expected.as_millis()
    }

    /// The bar is sized by what the steps took here the last time, for a file of this size; another kind of start (no index
    /// yet) and a broken file take the table.
    #[test]
    fn the_steps_take_what_they_took_at_the_last_start() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cache").join(TIMES_FILE);
        assert_eq!(Times::read(&file), None, "the first start");
        let took = [
            ("models", Duration::from_millis(400)),
            ("job_restore", Duration::from_millis(300)),
        ];
        Times::of(100_000_000, true, &took).write(&file);
        let kept = Times::read(&file);
        let next = steps(200_000_000, true, kept.as_ref());
        assert_eq!(expected(&next, "models"), 400, "does not grow with the file");
        assert_eq!(expected(&next, "job_restore"), 600);
        let table = steps(200_000_000, true, None);
        assert_eq!(
            expected(&next, "history_shown"),
            expected(&table, "history_shown"),
            "not measured"
        );
        let scanned = steps(200_000_000, false, kept.as_ref());
        assert_eq!(expected(&scanned, "job_restore"), expected(&table, "job_restore"));
        std::fs::write(&file, "{").unwrap();
        assert_eq!(Times::read(&file), None);
    }
}
