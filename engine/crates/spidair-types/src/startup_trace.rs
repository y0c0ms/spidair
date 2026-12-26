//! `SPIDAIR_STARTUP_TRACE=<file>`: one line per startup step (`<micros since the first mark> <step>`), appended to the
//! file: the steps of a resume before the first frame, and the first frame itself (`first_draw`). For finding where the
//! start of a big session goes. Off, and free, unless the variable is set.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static SINK: OnceLock<Option<Mutex<File>>> = OnceLock::new();
static START: OnceLock<Instant> = OnceLock::new();
static WATCHER: OnceLock<MarkWatcher> = OnceLock::new();

/// Told the name of each startup step as it is marked.
type MarkWatcher = Box<dyn Fn(&str) + Send + Sync>;

/// Tells `watcher` every step marked from now on: the loading screen names the step that runs. The first call wins.
pub fn watch(watcher: MarkWatcher) {
    WATCHER.set(watcher).ok();
}

fn sink() -> Option<&'static Mutex<File>> {
    SINK.get_or_init(|| {
        std::env::var_os("SPIDAIR_STARTUP_TRACE")
            .and_then(|path| OpenOptions::new().create(true).append(true).open(path).ok())
            .map(Mutex::new)
    })
    .as_ref()
}

/// Appends the line `step` with the time since the first mark, when the trace is on. The first mark is the process
/// start: it is called first thing in the binary.
pub fn mark(step: &str) {
    crate::startup_steps::marked(step);
    if let Some(watcher) = WATCHER.get() {
        watcher(step);
    }
    let Some(file) = sink() else { return };
    let start = START.get_or_init(Instant::now);
    if let Ok(mut file) = file.lock() {
        writeln!(file, "{:>10} {step}", start.elapsed().as_micros()).ok();
    }
}

/// [`mark`] once: `done` says whether the step was marked already, and is set now. For a step of a loop (the first draw).
pub fn mark_first(step: &str, done: &mut bool) {
    if !*done {
        *done = true;
        mark(step);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sink is read once per process, so the steps run in a child process that has the variable set.
    #[test]
    fn the_trace_file_gets_one_line_per_step() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("trace.txt");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "startup_trace::tests::marked_steps_child"])
            .env("SPIDAIR_STARTUP_TRACE", &file)
            .status()
            .unwrap();
        assert!(status.success());
        let text = std::fs::read_to_string(&file).unwrap();
        let steps: Vec<&str> = text
            .lines()
            .map(|l| l.trim_start().split_once(' ').unwrap().1)
            .collect();
        assert_eq!(steps, ["boot", "first_draw"]);
    }

    #[test]
    #[ignore = "run in a child process by the_trace_file_gets_one_line_per_step"]
    fn marked_steps_child() {
        mark("boot");
        let mut done = false;
        mark_first("first_draw", &mut done);
        mark_first("first_draw", &mut done);
        assert!(done);
    }

    #[test]
    fn the_first_watcher_is_told_every_step_marked_after_it() {
        static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
        if crate::own_process::is_own_process(
            "startup_trace::tests::the_first_watcher_is_told_every_step_marked_after_it",
            &[],
        ) {
            mark("boot");
            watch(Box::new(|step| SEEN.lock().unwrap().push(step.to_owned())));
            watch(Box::new(|_| panic!("the second watcher")));
            mark("wiring");
            mark("first_draw");
            assert_eq!(*SEEN.lock().unwrap(), ["wiring", "first_draw"]);
        }
    }
}
