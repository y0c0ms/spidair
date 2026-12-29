//! `/export [path]`: export the session as HTML or JSONL (Pi: `/export [path]`). The host does the work.

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;
use crate::text::slice_or_empty;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "export",
    description: "Export session (HTML default, or specify path: .html/.jsonl)",
    argument_hint: None,
    inline: false,
    run,
};

fn run(args: &str, _data: &CommandData) -> CommandOutcome {
    CommandOutcome::Send(AppCommand::Export(path_argument(args)))
}

/// The path argument: the contents of a quoted path (up to its closing quote; no closing quote gives none), else all of the
/// text. Pi takes the first word of it, and `/export my notes.html` wrote a file `my`. Empty when there is no path.
fn path_argument(args: &str) -> String {
    let args = args.trim_start();
    match args.chars().next() {
        Some(quote @ ('"' | '\'')) => {
            let rest = slice_or_empty(args, quote.len_utf8()..);
            rest.find(quote)
                .map_or_else(String::new, |end| slice_or_empty(rest, ..end).to_owned())
        }
        _ => args.trim_end().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::path_argument;

    #[test]
    fn the_path_is_the_whole_text_or_a_quoted_span() {
        assert_eq!(path_argument(""), "");
        assert_eq!(path_argument("   "), "");
        assert_eq!(path_argument("out.html"), "out.html");
        assert_eq!(path_argument("  out \u{e7}\u{e3}o.html "), "out \u{e7}\u{e3}o.html");
        assert_eq!(path_argument("\"my notes/out.html\" tail"), "my notes/out.html");
        assert_eq!(path_argument("'single quoted.jsonl'"), "single quoted.jsonl");
        assert_eq!(
            path_argument("\"unclosed path"),
            "",
            "an unclosed quote gives no path, as Pi"
        );
    }
}
