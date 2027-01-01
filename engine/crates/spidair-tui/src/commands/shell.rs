//! `!command`: a command the user runs themselves, from the prompt. `!!command` runs too and the model is not told of it.

/// A `!command` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellLine {
    /// The command, trimmed; empty while only the marks are typed. It may have several lines.
    pub command: String,
    /// `!!command`: the model is not told of it.
    pub hidden: bool,
}

/// `line` read as a command of the user's own. Whether it is one is the editor's to say (see
/// [`Editor::is_shell_line`](crate::editor::Editor::is_shell_line)).
pub fn shell_line(line: &str) -> ShellLine {
    let line = line.trim();
    let line = line.strip_prefix('!').unwrap_or(line);
    let (hidden, command) = match line.strip_prefix('!') {
        Some(command) => (true, command),
        None => (false, line),
    };
    ShellLine {
        command: command.trim().to_owned(),
        hidden,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_mark_tells_the_model_and_two_do_not() {
        let read = |line| {
            let ShellLine { command, hidden } = shell_line(line);
            (command, hidden)
        };
        assert_eq!(read("!git status"), ("git status".to_owned(), false));
        assert_eq!(read("  ! ls -l "), ("ls -l".to_owned(), false));
        assert_eq!(read("!!env"), ("env".to_owned(), true));
        assert_eq!(read("!! env"), ("env".to_owned(), true));
        assert_eq!(read("!"), (String::new(), false));
        assert_eq!(read("!!"), (String::new(), true));
        assert_eq!(
            read("!for i in 1 2\ndo echo $i; done").0,
            "for i in 1 2\ndo echo $i; done"
        );
        // The shell's own `!` (not) after the marks and a space.
        assert_eq!(read("!!! true"), ("! true".to_owned(), true));
    }
}
