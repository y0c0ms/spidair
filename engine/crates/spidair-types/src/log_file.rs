//! Appends one whole line to a log file, so writers sharing the file (the host, an external provider's adapter, a
//! subagent, the panic report, each possibly in its own process) never interleave inside a line.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::ids::now_iso;

/// Appends `line` and a newline to the file at `path`, creating the file when it is missing. The line is formatted
/// first and written with one `write_all` on a handle opened for append: the bytes go to the end of the file in that
/// write, so a line another writer appends meanwhile lands before or after this one, not inside it.
///
/// `writeln!` must not be used for this: on an unbuffered `File` it is one write per piece of the format (the text, then
/// the newline), and another writer's piece can land between two of them (`spidair.log` of run 48932113188 held
/// `external spidair: gemini-enterprise-direct` with another writer's text mid-line).
///
/// Each line starts with the time (UTC) and the process id: many engines share one file, and an incident is dated by it. A
/// line that cannot be written (a full disk) is kept, up to [`KEPT_LINES`] of them, and written before the next line
/// that can be, with why.
pub fn append_log_line(path: &Path, line: &str) -> io::Result<()> {
    let line = format!("{} [{}] {line}\n", now_iso(), std::process::id());
    let mut unwritten = UNWRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
    let kept = unwritten
        .iter()
        .position(|k| k.path == path)
        .map(|i| unwritten.swap_remove(i));
    let text = match &kept {
        None => line.clone(),
        Some(k) => format!("{}{}{line}", k.lines.concat(), k.summary()),
    };
    let result = append(path, &text);
    if let Err(e) = &result {
        let mut kept = kept.unwrap_or_else(|| Unwritten {
            path: path.to_owned(),
            lines: Vec::new(),
            count: 0,
            why: String::new(),
        });
        kept.count += 1;
        kept.why = e.to_string();
        if kept.lines.len() < KEPT_LINES {
            kept.lines.push(line);
        }
        unwritten.push(kept);
    }
    result
}

fn append(path: &Path, text: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(text.as_bytes())
}

/// The most unwritten lines kept for a file: the first ones, which name the cause.
const KEPT_LINES: usize = 50;

/// The lines of one log file that could not be written yet.
struct Unwritten {
    path: PathBuf,
    /// The first [`KEPT_LINES`] of them, whole.
    lines: Vec<String>,
    /// All of them.
    count: usize,
    /// The last error.
    why: String,
}

impl Unwritten {
    /// The line after the kept ones: how many there were, and why.
    fn summary(&self) -> String {
        let lost = match self.count - self.lines.len() {
            0 => String::new(),
            n => format!(", {n} more are lost"),
        };
        format!(
            "{} [{}] spidair: {} log line(s) above could not be written at their time{lost}: {}\n",
            now_iso(),
            std::process::id(),
            self.lines.len(),
            self.why
        )
    }
}

static UNWRITTEN: Mutex<Vec<Unwritten>> = Mutex::new(Vec::new());

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    /// Appends the lines of writer `writer` (`lines` of them, each ending in `body`) to `path`, one write per line.
    fn append_writer_lines(path: &Path, writer: usize, lines: usize, body: &str) {
        for i in 0..lines {
            append_log_line(path, &format!("writer {writer} line {i:04} {body}")).unwrap();
        }
    }

    /// The text of a log line after its time and process id, which must be there.
    fn after_stamp(line: &str) -> &str {
        let (time, rest) = line.split_once(' ').unwrap_or_default();
        assert!(crate::ids::parse_iso_timestamp(time).is_some(), "no time: {line:.120}");
        rest.strip_prefix(&format!("[{}] ", std::process::id()))
            .unwrap_or_else(|| panic!("no process id: {line:.120}"))
    }

    #[test]
    fn lines_a_full_disk_refused_are_written_with_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        // The folder of the log does not exist yet: every write fails.
        let path = dir.path().join("agent").join("spidair.log");
        for i in 0..KEPT_LINES + 3 {
            assert!(append_log_line(&path, &format!("refused {i}")).is_err());
        }
        // Another log of the same process is not concerned.
        let other = dir.path().join("other.log");
        append_log_line(&other, "elsewhere").unwrap();
        assert_eq!(std::fs::read_to_string(&other).unwrap().lines().count(), 1);

        std::fs::create_dir(dir.path().join("agent")).unwrap();
        append_log_line(&path, "written").unwrap();
        append_log_line(&path, "after").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().map(after_stamp).collect();
        assert_eq!(lines.len(), KEPT_LINES + 3);
        assert_eq!((lines[0], lines[KEPT_LINES - 1]), ("refused 0", "refused 49"));
        let summary = lines[KEPT_LINES];
        assert!(
            summary.starts_with("spidair: 50 log line(s) above could not be written at their time, 3 more are lost: "),
            "{summary}"
        );
        assert_eq!(lines[KEPT_LINES + 1..], ["written", "after"]);
    }

    #[test]
    fn one_refused_line_is_written_later_and_none_is_said_to_be_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent").join("spidair.log");
        append_log_line(&path, "refused").unwrap_err();
        std::fs::create_dir(dir.path().join("agent")).unwrap();
        append_log_line(&path, "written").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().map(after_stamp).collect();
        assert_eq!((lines[0], lines[2], lines.len()), ("refused", "written", 3));
        assert!(
            lines[1].contains("1 log line(s) above could not be written at their time: "),
            "{}",
            lines[1]
        );
    }

    /// Eight writers, each with its own handle, append 200 lines of about 900 bytes to one file at the same time. Every
    /// line of the file must be one of the lines written, whole, each exactly once. Lines this long make a split between
    /// the pieces of one write likely.
    #[test]
    fn concurrent_appenders_write_whole_lines() {
        const WRITERS: usize = 8;
        const LINES: usize = 200;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spidair.log");
        let body = "x".repeat(900);
        std::thread::scope(|s| {
            for writer in 0..WRITERS {
                let (path, body) = (&path, &body);
                s.spawn(move || append_writer_lines(path, writer, LINES, body));
            }
        });
        let body = &body;
        let mut expected: HashSet<String> = (0..WRITERS)
            .flat_map(|writer| (0..LINES).map(move |i| format!("writer {writer} line {i:04} {body}")))
            .collect();
        let text = std::fs::read_to_string(&path).unwrap();
        for line in text.lines() {
            let line = after_stamp(line);
            assert!(expected.remove(line), "not one whole line written: {line:.120}");
        }
        assert!(expected.is_empty(), "{} lines missing", expected.len());
    }
}
