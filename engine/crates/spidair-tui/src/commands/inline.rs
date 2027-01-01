//! Inline commands: a `/rename` token in the middle of a prompt runs its command with the rest of the prompt as the
//! argument, as if the line had been typed with the token first (`use /loop until you are done` runs as
//! `/loop use until you are done`). Only the rows with `inline: true` in [`TABLE`] run this way; the others are text
//! mid-line.
//!
//! The token rule: `/rename` after the start of the line or whitespace, then the end of the line, whitespace, or one of
//! `.,;:!?)` that is itself followed by the end or whitespace. So paths (`/home/x`, `src/loop/x`), URLs, `a/b`,
//! `/loopy` and `/loop/x` are no tokens. `\/rename` (a backslash in front of the token) stays text, and the backslash
//! goes when the prompt is sent ([`unescape`]).

use std::ops::Range;

use super::{Command, TABLE};
use crate::text::slice_or_empty;

/// The punctuation that may follow a command name and end its token (`/loop, then` and `/loop.` both run).
const PUNCTUATION: &str = ".,;:!?)";

/// A command name in a line: `range` is the `/rename` in the line.
#[derive(Debug, Clone)]
pub(super) struct Token {
    pub(super) range: Range<usize>,
    pub(super) command: &'static Command,
}

/// The command tokens of `text`, every name in [`TABLE`] inline or not, in order.
fn tokens(text: &str) -> impl Iterator<Item = Token> + '_ {
    text.match_indices('/').filter_map(move |(slash, _)| {
        preceded_by_space(text, slash)
            .then(|| command_at(text, slash))
            .flatten()
    })
}

/// The command named by the `/` at `slash` (a byte index): the run of name characters after it, and the character
/// after the run must end the token.
fn command_at(text: &str, slash: usize) -> Option<Token> {
    let rest = slice_or_empty(text, slash + 1..);
    let name_len = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(rest.len());
    let end = slash + 1 + name_len;
    let command = TABLE.iter().find(|c| c.name == slice_or_empty(rest, ..name_len))?;
    ends_token(slice_or_empty(text, end..)).then_some(Token {
        range: slash..end,
        command,
    })
}

/// True when the byte at `index` starts the line or follows whitespace.
fn preceded_by_space(text: &str, index: usize) -> bool {
    slice_or_empty(text, ..index)
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace)
}

/// True when `after` (the text following a name) ends the token: nothing, whitespace, or sentence punctuation that is
/// itself followed by nothing or whitespace.
fn ends_token(after: &str) -> bool {
    let mut chars = after.chars();
    match chars.next() {
        None => true,
        Some(c) if c.is_whitespace() => true,
        Some(c) if PUNCTUATION.contains(c) => chars.next().is_none_or(char::is_whitespace),
        Some(_) => false,
    }
}

/// Whether `text` holds a token of the command `name`.
pub(super) fn holds(text: &str, name: &str) -> bool {
    tokens(text).any(|t| t.command.name == name)
}

/// The first token of `text` whose command runs inline.
pub(super) fn inline_token(text: &str) -> Option<Token> {
    tokens(text).find(|t| t.command.inline)
}

/// The line `text` runs as its inline command: `/rename rest`, where the rest is the text with the token removed. `None`
/// when `text` has no inline command.
pub(super) fn inline_line(text: &str) -> Option<String> {
    let token = inline_token(text)?;
    let rest = joined(
        slice_or_empty(text, ..token.range.start),
        slice_or_empty(text, token.range.end..),
    );
    let name = token.command.name;
    Some(if rest.is_empty() {
        format!("/{name}")
    } else {
        format!("/{name} {rest}")
    })
}

/// `head` and `tail` joined where the token was: one space, or a newline when either side had one. No gap before
/// punctuation or at either end, and the whitespace at the outer ends is dropped.
fn joined(head: &str, tail: &str) -> String {
    let head_trimmed = head.trim_end();
    let tail_trimmed = tail.trim_start();
    let breaks = slice_or_empty(head, head_trimmed.len()..).contains('\n')
        || slice_or_empty(tail, ..tail.len() - tail_trimmed.len()).contains('\n');
    let before_punctuation = tail_trimmed.starts_with(|c| PUNCTUATION.contains(c));
    let gap = if head_trimmed.is_empty() || tail_trimmed.is_empty() || before_punctuation {
        ""
    } else if breaks {
        "\n"
    } else {
        " "
    };
    format!("{head_trimmed}{gap}{tail_trimmed}")
}

/// The byte range of the command a prompt runs, for the editor's highlight: the leading `/rename` when the line starts
/// with a command, else its inline command token. `None` when the line runs no command.
pub fn runnable_range(text: &str) -> Option<Range<usize>> {
    if let Some((command, _)) = super::parse(text) {
        return Some(0..1 + command.name.len());
    }
    inline_token(text).map(|token| token.range)
}

/// `text` with each escaped command token (`\/rename`, the backslash after the start or whitespace) made a plain `/rename`, and
/// a `\!` it starts with made a plain `!`. Other backslashes stay.
pub fn unescape(text: &str) -> String {
    let text = if text.starts_with("\\!") {
        slice_or_empty(text, 1..)
    } else {
        text
    };
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (at, _) in text.match_indices("\\/") {
        if preceded_by_space(text, at) && command_at(text, at + 1).is_some() {
            out.push_str(slice_or_empty(text, copied..at));
            copied = at + 1;
        }
    }
    out.push_str(slice_or_empty(text, copied..));
    out
}

#[cfg(test)]
mod tests {
    use super::super::{CommandData, CommandOutcome, dispatch};
    use super::*;
    use crate::app::AppCommand;

    fn sent(line: &str) -> Option<CommandOutcome> {
        dispatch(line, &CommandData::default())
    }

    #[test]
    fn an_inline_loop_runs_with_the_rest_as_its_argument() {
        let inline = sent("use /loop until you are done");
        assert_eq!(
            inline,
            Some(CommandOutcome::Send(AppCommand::Loop("use until you are done".into())))
        );
        assert_eq!(inline, sent("/loop use until you are done"));
    }

    #[test]
    fn the_rest_is_tidied_around_the_token() {
        assert_eq!(
            sent("fix it\n/loop\nthe tests"),
            Some(CommandOutcome::Send(AppCommand::Loop("fix it\nthe tests".into())))
        );
        assert_eq!(
            sent("fix /loop, then stop"),
            Some(CommandOutcome::Send(AppCommand::Loop("fix, then stop".into())))
        );
        for line in ["fix it\n/loop the tests", "fix it /loop\nthe tests"] {
            assert_eq!(
                sent(line),
                Some(CommandOutcome::Send(AppCommand::Loop("fix it\nthe tests".into()))),
                "{line:?}: a line break on one side stays one"
            );
        }
        assert_eq!(
            sent("use /loop"),
            Some(CommandOutcome::Send(AppCommand::Loop("use".into())))
        );
    }

    #[test]
    fn a_name_followed_by_punctuation_or_a_space_is_a_token() {
        for line in ["x /loop.", "x /loop)", "x /loop, y", "x /loop!"] {
            assert!(inline_token(line).is_some(), "{line:?} is a token");
        }
    }

    #[test]
    fn paths_urls_longer_names_and_joined_words_are_not_tokens() {
        for line in [
            "see /home/x",
            "open src/loop/x",
            "https://example.com/loop",
            "a/loop",
            "/loopy now",
            "use /loopy",
            "x /loop/x",
            "x /loop/",
            "x /loop/ y",
            "x /loop_ y",
            "x /loop-x",
            "x /loop.md",
            "x /loop..",
            "x /model/x",
            "x//loop",
        ] {
            assert!(inline_token(line).is_none(), "{line:?} is not a token");
            assert_eq!(sent(line), None, "{line:?} runs nothing");
        }
    }

    #[test]
    fn start_only_commands_stay_text_mid_line() {
        for line in ["hi /new", "hi /quit", "hi /tree now", "hi /swarm leads"] {
            assert_eq!(sent(line), None, "{line:?} runs nothing");
        }
    }

    #[test]
    fn one_inline_command_runs_the_first_one_and_a_leading_command_wins() {
        assert_eq!(
            sent("a /afk b /loop c"),
            Some(CommandOutcome::Send(AppCommand::AfkInline("a b /loop c".into())))
        );
        assert_eq!(
            sent("/afk x /loop y"),
            Some(CommandOutcome::Send(AppCommand::Afk("x /loop y".into())))
        );
    }

    #[test]
    fn an_inline_afk_runs_only_for_a_typed_single_line_prompt() {
        use super::super::dispatch_submitted;
        let data = CommandData::default();
        // A pasted log or a multi-line submission that holds `/afk` is a prompt, not a command.
        assert_eq!(dispatch_submitted("see the log /afk now", &data, false), None);
        assert_eq!(dispatch_submitted("note\nsee /afk later", &data, false), None);
        assert_eq!(
            dispatch_submitted("see /afk later", &data, true),
            Some(CommandOutcome::Send(AppCommand::AfkInline("see later".into())))
        );
        // A leading `/afk` is the command line; it runs whatever the submission was.
        assert_eq!(
            dispatch_submitted("/afk back soon\nmore text", &data, false),
            Some(CommandOutcome::Send(AppCommand::Afk("back soon\nmore text".into())))
        );
    }

    #[test]
    fn an_escaped_token_stays_text_and_the_backslash_goes_when_sent() {
        assert_eq!(sent("\\/loop x"), None);
        assert_eq!(sent("use \\/loop x"), None);
        assert_eq!(unescape("use \\/loop x"), "use /loop x");
        assert_eq!(unescape("\\/new"), "/new");
        assert_eq!(unescape("\\/home/x and a\\/loop"), "\\/home/x and a\\/loop");
    }

    #[test]
    fn the_highlight_is_the_command_that_runs() {
        assert_eq!(runnable_range("use /loop x"), Some(4..9));
        assert_eq!(runnable_range("/afk"), Some(0..4));
        assert_eq!(
            runnable_range("/new x"),
            None,
            "a sentence that starts with a name is a prompt"
        );
        assert_eq!(runnable_range("hi /new"), None);
        assert_eq!(runnable_range("\\/loop x"), None);
        assert_eq!(runnable_range("/nope /loop x"), Some(6..11));
    }
}
