//! What a provider program prints beside the protocol, as lines of the engine's log: redacted, cut, and only so many a minute.
//! A program that prints a token while debugging puts it in a file that is kept and read, and one in a retry loop fills the disk.

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The characters kept of one line.
const LINE_MAX: usize = 500;
/// The lines of the program's output logged in one minute; the rest is counted.
const LINES_A_MINUTE: usize = 200;
const MINUTE: Duration = Duration::from_mins(1);
/// The program's output is not logged while the log file holds this much: at [`LINES_A_MINUTE`] a program that prints in a
/// loop would still add to it for ever. Nothing rotates the file; it is the user's to delete.
const FILE_MAX: u64 = 50 * 1024 * 1024;

/// The log of one program.
pub(super) struct ProgramLog {
    pub(super) name: String,
    pub(super) file: Option<PathBuf>,
    /// Hides the secrets of a line (see [`super::ExternalSpec::redact`]).
    pub(super) redact: fn(&str) -> String,
    pub(super) minute: Mutex<Minute>,
}

/// The minute that is being counted.
#[derive(Default)]
pub(super) struct Minute {
    start: Option<Instant>,
    logged: usize,
    left_out: usize,
    /// The log has said that the file is full.
    said_full: bool,
}

impl Minute {
    /// Counts a line at `now`: `None` when it is one too many, else the lines left out before it that no line has told of.
    fn admit(&mut self, now: Instant) -> Option<usize> {
        if self.start.is_none_or(|start| now.duration_since(start) >= MINUTE) {
            self.start = Some(now);
            self.logged = 0;
        }
        if self.logged >= LINES_A_MINUTE {
            self.left_out += 1;
            return None;
        }
        self.logged += 1;
        Some(std::mem::take(&mut self.left_out))
    }
}

impl ProgramLog {
    /// Appends `external <name>: <text>` to the log file (and the tracing log): what the engine says about the program.
    pub(super) fn say(&self, text: &str) {
        let text = cut(&(self.redact)(text));
        tracing::debug!("external {}: {text}", self.name);
        let Some(path) = &self.file else { return };
        spidair_types::append_log_line(path, &format!("external {}: {text}", self.name)).ok();
    }

    /// The same for a line the program printed: at most [`LINES_A_MINUTE`], and none while the file holds [`FILE_MAX`].
    pub(super) fn output(&self, line: &str) {
        self.output_at(line, Instant::now());
    }

    fn output_at(&self, line: &str, now: Instant) {
        let full = self
            .file
            .as_ref()
            .and_then(|path| std::fs::metadata(path).ok())
            .is_some_and(|file| file.len() >= FILE_MAX);
        let (admitted, say_full) = {
            let mut minute = self.minute.lock().unwrap_or_else(PoisonError::into_inner);
            let say_full = full && !minute.said_full;
            minute.said_full = full;
            (if full { None } else { minute.admit(now) }, say_full)
        };
        if say_full {
            self.say(&format!(
                "the log file is over {} MB: what the program prints is left out until the file is smaller",
                FILE_MAX / 1024 / 1024
            ));
        }
        let Some(left_out) = admitted else { return };
        if left_out > 0 {
            self.say(&format!(
                "{left_out} lines left out (over {LINES_A_MINUTE} in a minute)"
            ));
        }
        self.say(line);
    }
}

/// `text`, cut at [`LINE_MAX`] characters with the count of the rest.
fn cut(text: &str) -> String {
    match text.char_indices().nth(LINE_MAX) {
        Some((end, _)) => format!("{}… ({} more bytes)", &text[..end], text.len() - end),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(dir: &tempfile::TempDir) -> ProgramLog {
        ProgramLog {
            name: "p".into(),
            file: Some(dir.path().join("log")),
            redact: |text| text.replace("hunter2", "***"),
            minute: Mutex::default(),
        }
    }

    /// The texts of the lines in the file, without what the log puts before them.
    fn lines(dir: &tempfile::TempDir) -> Vec<String> {
        let text = std::fs::read_to_string(dir.path().join("log")).unwrap_or_default();
        let after = |l: &str| l.split_once("external p: ").map(|(_, t)| t.to_owned());
        text.lines().filter_map(after).collect()
    }

    #[test]
    fn a_line_is_redacted_and_then_cut() {
        let dir = tempfile::tempdir().expect("dir");
        let log = log(&dir);
        log.output("the key is hunter2");
        log.say("sent hunter2");
        // A secret across the cut: cutting first would leave its first half.
        log.output(&format!("{}hunter2{}", "é".repeat(LINE_MAX - 3), "x".repeat(10)));
        log.output(&"y".repeat(LINE_MAX));
        let got = lines(&dir);
        assert_eq!(got[..2], ["the key is ***", "sent ***"]);
        assert_eq!(got[2], format!("{}***… (10 more bytes)", "é".repeat(LINE_MAX - 3)));
        assert_eq!(got[3], "y".repeat(LINE_MAX), "a line of just that length is whole");
    }

    #[test]
    fn a_flood_is_cut_off_and_counted_and_the_engines_own_words_are_not() {
        let dir = tempfile::tempdir().expect("dir");
        let log = log(&dir);
        let start = Instant::now();
        for i in 0..LINES_A_MINUTE + 7 {
            log.output_at(&format!("line {i}"), start);
        }
        assert_eq!(lines(&dir).len(), LINES_A_MINUTE);
        log.say("exited");
        log.output_at("just before the minute ends", start + Duration::from_millis(59_999));
        log.output_at("the next minute", start + MINUTE);
        log.output_at("and on", start + MINUTE);
        let got = lines(&dir);
        assert_eq!(
            got[LINES_A_MINUTE - 1..],
            [
                "line 199",
                "exited",
                "8 lines left out (over 200 in a minute)",
                "the next minute",
                "and on"
            ]
        );
    }

    #[test]
    fn a_full_log_file_takes_no_more_of_the_programs_output() {
        let dir = tempfile::tempdir().expect("dir");
        let log = log(&dir);
        let path = dir.path().join("log");
        let file = std::fs::File::create(&path).expect("log");
        let now = Instant::now();
        let text = || {
            let bytes = std::fs::read(&path).expect("read");
            String::from_utf8_lossy(&bytes).trim_start_matches('\0').to_owned()
        };
        // One byte short of the cap: still logged.
        file.set_len(FILE_MAX - 1).expect("size");
        log.output_at("the last one", now);
        assert!(text().contains("external p: the last one"));
        file.set_len(FILE_MAX).expect("size");
        log.output_at("one too many", now);
        log.output_at("and another", now);
        log.say("exited");
        let got = text();
        let said: Vec<&str> = got
            .lines()
            .filter_map(|l| l.split_once("external p: ").map(|(_, t)| t))
            .collect();
        assert_eq!(
            said,
            [
                "the log file is over 50 MB: what the program prints is left out until the file is smaller",
                "exited"
            ]
        );
        // Emptied by the user: logged again, and full is said again.
        file.set_len(0).expect("size");
        log.output_at("back", now);
        assert!(text().ends_with("external p: back\n"), "{}", text());
        file.set_len(FILE_MAX).expect("size");
        log.output_at("full again", now);
        assert!(text().contains("the log file is over 50 MB"), "{}", text());
    }
}
