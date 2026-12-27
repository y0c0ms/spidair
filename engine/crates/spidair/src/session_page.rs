//! The conversation of a session as a page to give to somebody else: `/export` writes it to a file, `/share` uploads it.
//!
//! It holds what the transcript shows, by the transcript's rules: the active path only (a branch left with `/tree` or `/revert`
//! stays in the session file and out of the page), a prompt without the voice note and the workspace brief the engine added, no
//! system message, and an extension's message only when it is one to show. [`Page::lines`] is the same content as text, so what
//! goes out can be read before it goes.

use spidair_session::{Entry, Session};
use spidair_types::{ContentBlock, Message, without_voice_note};

use crate::cmd_session::prompt_text;

/// A page: the session's facts and one card for each message.
pub(crate) struct Page {
    facts: Vec<(&'static str, String)>,
    cards: Vec<Card>,
    /// The entries of the session file that are on another branch than the one shown.
    pub(crate) left_out: usize,
}

struct Card {
    class: &'static str,
    label: String,
    error: bool,
    parts: Vec<Part>,
}

enum Part {
    Text(String),
    Thinking(String),
    /// A tool call: its name and its arguments.
    Call(String, String),
    Image,
}

impl Page {
    /// The page of `session` as it is now.
    pub(crate) fn of(session: &Session) -> Self {
        let header = session.header();
        let facts = [
            ("Session", &header.id),
            ("Started", &header.timestamp),
            ("Folder", &header.cwd),
        ];
        Self {
            facts: facts
                .into_iter()
                .filter(|(_, value)| !value.is_empty())
                .map(|(name, value)| (name, value.clone()))
                .collect(),
            cards: session.path_reader().filter_map(card).collect(),
            left_out: session.entries_off_path(),
        }
    }

    /// The page as standalone HTML.
    pub(crate) fn html(&self) -> String {
        let facts: String = self.facts.iter().map(|(name, value)| fact(name, value)).collect();
        let cards: String = self.cards.iter().map(Card::html).collect();
        document(&facts, &cards)
    }

    /// Everything the page says, as lines of text.
    pub(crate) fn lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .facts
            .iter()
            .map(|(name, value)| format!("{name}: {value}"))
            .collect();
        for card in &self.cards {
            lines.push(String::new());
            let failed = if card.error { " (failed)" } else { "" };
            lines.push(format!("── {}{failed} ──", card.label));
            for part in &card.parts {
                match part {
                    Part::Text(text) => add_text(&mut lines, "", text),
                    Part::Thinking(text) => add_text(&mut lines, "thinking: ", text),
                    Part::Call(name, args) => add_text(&mut lines, &format!("{name} "), args),
                    Part::Image => lines.push("[image]".to_owned()),
                }
            }
        }
        lines
    }

    /// What the page holds, counted: `2 prompts, 3 answers with the agent's thinking, 1 tool result`.
    pub(crate) fn contents(&self) -> String {
        let count = |class: &str| self.cards.iter().filter(|card| card.class == class).count();
        let thinking = self
            .cards
            .iter()
            .any(|card| card.parts.iter().any(|part| matches!(part, Part::Thinking(_))));
        let answers = plural(count("assistant"), "answer");
        let answers = if thinking {
            format!("{answers} with the agent's thinking")
        } else {
            answers
        };
        let mut parts = vec![plural(count("user"), "prompt"), answers];
        let (tools, other) = (count("tool"), count("other"));
        if tools > 0 {
            parts.push(format!(
                "{} (what the agent read in files and what commands printed)",
                plural(tools, "tool result")
            ));
        }
        if other > 0 {
            parts.push(plural(other, "note"));
        }
        parts.join(", ")
    }
}

/// A fact as an entry of the page's definition list.
fn fact(name: &str, value: &str) -> String {
    format!("<dt>{name}</dt><dd>{}</dd>", escape(value))
}

/// `1 prompt`, `2 prompts`.
fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// Adds `text` to `lines`, the first of its lines after `head`. A tab has no width in the terminal's cells.
fn add_text(lines: &mut Vec<String>, head: &str, text: &str) {
    let mut head = head;
    for line in text.lines() {
        lines.push(format!("{head}{}", line.replace('\t', "    ")));
        head = "";
    }
}

/// The card of a message entry; `None` for one the transcript does not show.
fn card(entry: Entry) -> Option<Card> {
    let Entry::Message(entry) = entry else {
        return None;
    };
    let card = |class, label: &str, parts| Card {
        class,
        label: label.to_owned(),
        error: false,
        parts,
    };
    Some(match entry.message {
        Message::User(user) => card("user", "You", prompt_parts(user.content.to_blocks())),
        Message::Assistant(answer) => card("assistant", "Assistant", parts(answer.content)),
        Message::ToolResult(result) => Card {
            error: result.is_error,
            ..card("tool", "Tool result", parts(result.content))
        },
        Message::BashExecution(run) => Card {
            error: run.cancelled || run.exit_code.is_some_and(|code| code != 0),
            ..card(
                "tool",
                "Bash",
                vec![Part::Call("$".into(), run.command), Part::Text(run.output)],
            )
        },
        Message::Custom(note) if note.display => card("other", &note.custom_type, parts(note.content.to_blocks())),
        Message::BranchSummary(note) => card("other", "Branch summary", vec![Part::Text(note.summary)]),
        Message::Custom(_) | Message::System(_) | Message::CompactionSummary(_) | Message::Other(_) => return None,
    })
}

/// The parts of a prompt, without what the engine added to it for the model.
fn prompt_parts(mut blocks: Vec<ContentBlock>) -> Vec<Part> {
    if let Some(ContentBlock::Text(first)) = blocks.first_mut() {
        first.text = without_voice_note(&first.text).to_owned();
    }
    for block in &mut blocks {
        if let ContentBlock::Text(text) = block {
            let typed = prompt_text(&text.text);
            // A brief that is a block of its own has no blank line in front of it.
            let brief = typed.starts_with("<workspace>\n") && typed.trim_end().ends_with("</workspace>");
            text.text = if brief { String::new() } else { typed.to_owned() };
        }
    }
    parts(blocks)
}

/// The parts the transcript shows of `blocks`; a block of a kind it does not know is left out, as there.
fn parts(blocks: Vec<ContentBlock>) -> Vec<Part> {
    blocks
        .into_iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(Part::Text(text.text)),
            ContentBlock::Thinking(thinking) => Some(Part::Thinking(thinking.thinking)),
            ContentBlock::ToolCall(call) => Some(Part::Call(call.name, call.arguments.to_string())),
            ContentBlock::Image(_) => Some(Part::Image),
            ContentBlock::Other(_) => None,
        })
        .collect()
}

impl Card {
    fn html(&self) -> String {
        let error = if self.error { " error" } else { "" };
        let parts: String = self.parts.iter().map(Part::html).collect();
        format!(
            "<section class=\"msg {}{error}\"><h2>{}</h2>{parts}</section>",
            self.class,
            escape(&self.label)
        )
    }
}

impl Part {
    fn html(&self) -> String {
        match self {
            Self::Text(text) => pre("text", text),
            Self::Thinking(text) => format!(
                "<details class=\"thinking\"><summary>Thinking</summary>{}</details>",
                pre("text", text)
            ),
            Self::Call(name, args) => format!(
                "<div class=\"call\"><code>{}</code>{}</div>",
                escape(name),
                pre("args", args)
            ),
            Self::Image => "<p class=\"note\">[image]</p>".into(),
        }
    }
}

/// Escaped text in a `<pre>` with the given class.
fn pre(class: &str, text: &str) -> String {
    format!("<pre class=\"{class}\">{}</pre>", escape(text))
}

/// Escapes the characters that matter in HTML text and attribute values.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The page around the header and the messages. Inline style only: the file needs no other file.
fn document(header: &str, body: &str) -> String {
    const STYLE: &str = "body{margin:0;background:#1e1e24;color:#e6e6e6;font:15px/1.5 system-ui,sans-serif}\
main{max-width:880px;margin:0 auto;padding:24px}\
dl{display:grid;grid-template-columns:max-content 1fr;gap:2px 12px;color:#9a9aa6;font-size:13px}\
dd{margin:0;overflow-wrap:anywhere}\
.msg{background:#2a2a33;border-radius:8px;padding:12px 16px;margin:14px 0}\
.msg.user{border-left:3px solid #6aa9ff}.msg.assistant{border-left:3px solid #7bd88f}\
.msg.tool{border-left:3px solid #d6b26a}.msg.error{border-left:3px solid #ff6b6b}\
h2{font-size:13px;margin:0 0 6px;color:#9a9aa6;text-transform:uppercase;letter-spacing:.04em}\
pre{white-space:pre-wrap;overflow-wrap:anywhere;margin:6px 0;font:13px/1.45 ui-monospace,monospace}\
pre.args{color:#b8b8c4}.call code{color:#d6b26a}.thinking summary{color:#9a9aa6;cursor:pointer}\
.note{color:#9a9aa6}";
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>spidair session</title><style>{STYLE}</style></head>\
<body><main><h1>spidair session</h1><dl>{header}</dl>{body}</main></body></html>\n"
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A session file of `messages`, each a child of the one before it unless it names its `parent`.
    fn session(dir: &std::path::Path, messages: &[(&str, Option<&str>, serde_json::Value)]) -> Session {
        let file = dir.join("s.jsonl");
        let mut lines = vec![
            json!({"type": "session", "version": 3, "id": "abc", "timestamp": "2026-01-01T00:00:00Z", "cwd": "/work/<x>"}),
        ];
        let mut last: Option<&str> = None;
        for (id, parent, message) in messages {
            lines.push(
                json!({"type": "message", "id": id, "parentId": parent.or(last), "timestamp": "2026-01-01T00:00:00Z",
                "message": message}),
            );
            last = Some(id);
        }
        let lines: Vec<String> = lines.iter().map(ToString::to_string).collect();
        std::fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();
        Session::open(&file).unwrap()
    }

    fn user(text: &str) -> serde_json::Value {
        json!({"role": "user", "content": text, "timestamp": 1})
    }

    fn answer(content: &serde_json::Value) -> serde_json::Value {
        json!({"role": "assistant", "content": content, "api": "a", "provider": "p", "model": "m", "stopReason": "stop", "timestamp": 2})
    }

    /// What `needle` has to do with a page: the HTML and the text say the same.
    fn says(page: &Page, needle: &str) -> bool {
        let (html, text) = (
            page.html().contains(&escape(needle)),
            page.lines().join("\n").contains(needle),
        );
        assert_eq!(html, text, "the page and what is shown of it differ on {needle:?}");
        html
    }

    #[test]
    fn a_branch_that_was_left_is_not_in_the_page() {
        let dir = tempfile::tempdir().unwrap();
        let session = session(
            dir.path(),
            &[
                ("1", None, user("the start")),
                ("2", None, user("taken-back-text")),
                (
                    "3",
                    None,
                    answer(&json!([{"type": "text", "text": "taken-back-answer"}])),
                ),
                ("4", Some("1"), user("what stays")),
            ],
        );
        let page = Page::of(&session);
        assert!(says(&page, "the start") && says(&page, "what stays"));
        assert!(!says(&page, "taken-back-text") && !says(&page, "taken-back-answer"));
        assert_eq!(page.left_out, 2);
        assert_eq!(page.contents(), "2 prompts, 0 answers");
    }

    #[test]
    fn what_the_transcript_hides_is_not_in_the_page() {
        let dir = tempfile::tempdir().unwrap();
        let note = |text: &str, display: bool| json!({"role": "custom", "customType": "ext", "content": text, "display": display, "timestamp": 3});
        let session = session(
            dir.path(),
            &[
                (
                    "1",
                    None,
                    json!({"role": "system", "content": "system-words", "timestamp": 1}),
                ),
                (
                    "2",
                    None,
                    user("look here\n\n<workspace>\n--- notes.md\nbrief-words\n</workspace>"),
                ),
                ("3", None, user("<workspace>\n--- notes.md\nonly-brief\n</workspace>")),
                ("4", None, note("hidden-note", false)),
                ("5", None, note("shown-note", true)),
                (
                    "6",
                    None,
                    answer(&json!([{"type": "later-kind", "data": "unknown-block"}, {"type": "text", "text": "fine"}])),
                ),
                ("7", None, json!({"role": "later-role", "content": "unknown-message"})),
            ],
        );
        let page = Page::of(&session);
        for kept in ["look here", "shown-note", "fine"] {
            assert!(says(&page, kept), "{kept}");
        }
        for hidden in [
            "system-words",
            "brief-words",
            "only-brief",
            "hidden-note",
            "unknown-block",
            "unknown-message",
        ] {
            assert!(!says(&page, hidden), "{hidden}");
        }
        assert_eq!(page.contents(), "2 prompts, 1 answer, 1 note");
    }

    #[test]
    fn the_page_holds_every_kind_of_message_escaped_and_needs_no_outside_file() {
        let dir = tempfile::tempdir().unwrap();
        let session = session(
            dir.path(),
            &[
                ("1", None, user("hello <b>there</b> & \"you\"")),
                (
                    "2",
                    None,
                    answer(
                        &json!([{"type": "thinking", "thinking": "hmm"}, {"type": "text", "text": "Hi back"},
                        {"type": "toolCall", "id": "t", "name": "read", "arguments": {"path": "a.rs"}}]),
                    ),
                ),
                (
                    "3",
                    None,
                    json!({"role": "toolResult", "toolCallId": "t", "toolName": "read", "isError": true, "timestamp": 3,
                        "content": [{"type": "text", "text": "fn main() {}\n\tend"}, {"type": "image", "data": "aGk=", "mimeType": "image/png"}]}),
                ),
                (
                    "4",
                    None,
                    json!({"role": "bashExecution", "command": "ls -l", "output": "total 0", "exitCode": 0, "cancelled": false,
                        "truncated": false, "timestamp": 4}),
                ),
            ],
        );
        let page = Page::of(&session);
        for part in [
            "Hi back",
            "hmm",
            "read",
            "a.rs",
            "[image]",
            "ls -l",
            "total 0",
            "/work/<x>",
            "abc",
        ] {
            assert!(says(&page, part), "{part}");
        }
        assert!(!says(&page, "aGk="), "an image is named, not sent");
        assert!(page.lines().contains(&"    end".to_owned()), "{:?}", page.lines());
        assert!(page.lines().contains(&"── Tool result (failed) ──".to_owned()));
        assert_eq!(
            page.contents(),
            "1 prompt, 1 answer with the agent's thinking, 2 tool results (what the agent read in files and what commands printed)"
        );
        let html = page.html();
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(
            html.contains("hello &lt;b&gt;there&lt;/b&gt; &amp; &quot;you&quot;"),
            "{html}"
        );
        assert!(html.contains("<summary>Thinking</summary>") && html.contains("<code>read</code>"));
        assert_eq!(html.matches("msg tool error").count(), 1, "an error result is marked");
        assert!(
            !html.contains("<script") && !html.contains("src="),
            "no outside file is referenced"
        );
    }

    #[test]
    fn a_command_that_failed_or_was_cancelled_is_marked() {
        let dir = tempfile::tempdir().unwrap();
        let ran = |code: Option<i32>, cancelled: bool| {
            json!({"role": "bashExecution", "command": "make", "output": "", "exitCode": code, "cancelled": cancelled,
                "truncated": false, "timestamp": 4})
        };
        let session = session(
            dir.path(),
            &[
                ("1", None, ran(Some(2), false)),
                ("2", None, ran(None, true)),
                ("3", None, ran(Some(0), false)),
            ],
        );
        let page = Page::of(&session);
        let marked = page.lines().iter().filter(|line| line.contains("(failed)")).count();
        assert_eq!((marked, page.html().matches("msg tool error").count()), (2, 2));
    }

    /// Only a whole brief is the engine's; a prompt that names its tags is the user's text.
    #[test]
    fn a_prompt_that_only_names_the_tags_of_the_brief_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let typed = ["<workspace>\nis this tag yours?", "and what is </workspace>"];
        let session = session(dir.path(), &[("1", None, user(typed[0])), ("2", None, user(typed[1]))]);
        let page = Page::of(&session);
        assert!(says(&page, "is this tag yours?") && says(&page, typed[1]));
    }
}
