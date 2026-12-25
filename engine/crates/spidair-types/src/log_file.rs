//! Appends one whole line to a log file, so writers sharing the file (the host, an external provider's adapter, a
//! subagent, the panic report, each possibly in its own process) never interleave inside a line.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;

/// Appends `line` and a newline to the file at `path`, creating the file when it is missing. The line is formatted
/// first and written with one `write_all` on a handle opened for append: the bytes go to the end of the file in that
/// write, so a line another writer appends meanwhile lands before or after this one, not inside it.
///
/// `writeln!` must not be used for this: on an unbuffered `File` it is one write per piece of the format (the text, then
/// the newline), and another writer's piece can land between two of them (`spidair.log` of run 48932113188 held
/// `external spidair: gemini-enterprise-direct` with another writer's text mid-line).
pub fn append_log_line(path: &Path, line: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(format!("{line}\n").as_bytes())
}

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
            assert!(expected.remove(line), "not one whole line written: {line:.120}");
        }
        assert!(expected.is_empty(), "{} lines missing", expected.len());
    }
}
