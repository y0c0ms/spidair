//! The spoken line of an answer to a spoken message (`[voice] ...`), while the agent still writes it. The phone's voice
//! mode reads that line aloud. The session file has a message only when it is finished, and the screen does not say who
//! wrote a text, so the engine, which knows both, writes the line to a file of its own beside the pane files.
//!
//! Only what stands behind a `SPOKEN:` marker at the start of a line of the assistant's own text gets there: no other
//! text of the answer, no thinking, no tool call and nothing the user wrote.

use serde::Serialize;
use serde_json::Value;
use spidair_types::is_spoken;

/// What an answer's spoken line starts with. The phone's voice note asks for it.
const MARKER: &str = "SPOKEN:";
/// A growing line is written this often at most. A finished one is written at once.
const WRITE_EVERY_MS: u64 = 80;
/// One to three sentences are asked for; what runs on beyond this is not a spoken line.
const LONGEST_LINE: usize = 4_000;

/// One spoken line of the turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Line {
    /// The words so far, without the marker, on one line.
    pub(crate) text: String,
    /// Nothing more comes.
    pub(crate) complete: bool,
    /// The answer was cut off in the middle of this line.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) aborted: bool,
}

/// The spoken message that is being answered.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Turn {
    /// The message's timestamp, as the session file has it: a reader finds the message by it.
    at: Value,
    /// Counts the user's messages of this process.
    n: u64,
}

/// What the pane's file holds.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Record<'a> {
    pub(crate) v: u32,
    pub(crate) pane: &'a str,
    pub(crate) pid: u32,
    pub(crate) session_id: &'a str,
    pub(crate) turn: &'a Turn,
    pub(crate) lines: &'a [Line],
    pub(crate) updated_at: u64,
}

/// What has to happen to the file now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Todo {
    Nothing,
    Write,
    Remove,
}

/// Where the message being streamed is.
#[derive(Debug, Default)]
enum Message {
    /// No answer to a spoken message is streaming, or its spoken line is over.
    #[default]
    Past,
    /// The current text line so far, and whether it is inside a code block. `None`: the rest of the line does not matter.
    Looking { start: Option<String>, fenced: bool },
    /// What came behind the marker.
    Line(String),
}

/// The lines of the turn under way.
#[derive(Debug, Default)]
pub(crate) struct Spoken {
    turn: Option<Turn>,
    count: u64,
    lines: Vec<Line>,
    message: Message,
    /// Whether the message's text came in pieces. One that comes whole is read at its end.
    streamed: bool,
    unwritten: bool,
    written_at: u64,
    /// The user typed something that is not in the conversation yet.
    typed: bool,
}

impl Spoken {
    pub(crate) fn turn(&self) -> Option<(&Turn, &[Line])> {
        self.turn.as_ref().map(|turn| (turn, self.lines.as_slice()))
    }

    /// Another conversation, or the end of this one.
    pub(crate) fn forget(&mut self) -> Todo {
        self.lines.clear();
        self.message = Message::Past;
        self.unwritten = false;
        self.turn.take().map_or(Todo::Nothing, |_| Todo::Remove)
    }

    /// The user sent `text` from the prompt.
    pub(crate) fn input(&mut self, text: &str) {
        self.typed = !is_spoken(text.trim_start());
    }

    pub(crate) fn message_start(&mut self, message: &Value, now: u64) -> Todo {
        match message["role"].as_str() {
            Some("user") => {
                self.count += 1;
                let spoken = is_spoken(text_of(message).trim_start());
                if !spoken && !std::mem::take(&mut self.typed) {
                    // spidair's own word to the agent (the loop guard): it is still busy with what the user said.
                    return Todo::Nothing;
                }
                let forgotten = self.forget();
                if !spoken {
                    return forgotten;
                }
                self.turn = Some(Turn {
                    at: message["timestamp"].clone(),
                    n: self.count,
                });
                self.written(now)
            }
            Some("assistant") => {
                if self.turn.is_none() {
                    return Todo::Nothing;
                }
                self.streamed = false;
                self.message = Message::Looking {
                    start: Some(String::new()),
                    fenced: false,
                };
                Todo::Nothing
            }
            _ => Todo::Nothing,
        }
    }

    pub(crate) fn message_update(&mut self, event: &Value, now: u64) -> Todo {
        if matches!(self.message, Message::Past) {
            return Todo::Nothing;
        }
        match event["type"].as_str() {
            // A text block is a paragraph of its own.
            Some("text_start") => self.text("\n\n", now),
            Some("text_delta") => {
                self.streamed = true;
                self.text(event["delta"].as_str().unwrap_or_default(), now)
            }
            _ => Todo::Nothing,
        }
    }

    pub(crate) fn message_end(&mut self, message: &Value, now: u64) -> Todo {
        if self.turn.is_none() {
            return Todo::Nothing;
        }
        if !self.streamed {
            self.unwritten |= self.text(&text_of(message), now) == Todo::Write;
        }
        if let Message::Line(_) = self.message
            && let Some(line) = self.lines.last_mut()
        {
            let cut = matches!(message["stopReason"].as_str(), Some("aborted" | "error"));
            line.complete = !cut;
            line.aborted = cut;
            self.unwritten = true;
        }
        self.message = Message::Past;
        if self.unwritten {
            self.written(now)
        } else {
            Todo::Nothing
        }
    }

    /// Writes what the pause between two writes held back.
    pub(crate) fn tick(&mut self, now: u64) -> Todo {
        if self.unwritten && self.turn.is_some() {
            self.written(now)
        } else {
            Todo::Nothing
        }
    }

    fn written(&mut self, now: u64) -> Todo {
        self.unwritten = false;
        self.written_at = now;
        Todo::Write
    }

    /// More of the assistant's text.
    fn text(&mut self, delta: &str, now: u64) -> Todo {
        let mut rest = delta;
        while let Message::Looking { start, fenced } = &mut self.message {
            let (piece, after) = match rest.split_once('\n') {
                Some((piece, after)) => (piece, Some(after)),
                None => (rest, None),
            };
            match start.as_mut().map(|so_far| look(so_far, piece, *fenced)) {
                Some(Sight::Marker(mut raw)) => {
                    raw.extend(after.into_iter().flat_map(|after| ["\n", after]));
                    self.message = Message::Line(raw);
                    self.lines.push(Line::default());
                    return self.line_grew(now);
                }
                Some(Sight::Fence) => {
                    *fenced = !*fenced;
                    *start = None;
                }
                Some(Sight::Unsure) | None => {}
            }
            let Some(after) = after else {
                return Todo::Nothing;
            };
            *start = Some(String::new());
            rest = after;
        }
        if let Message::Line(raw) = &mut self.message {
            raw.push_str(rest);
            return self.line_grew(now);
        }
        Todo::Nothing
    }

    fn line_grew(&mut self, now: u64) -> Todo {
        let Message::Line(raw) = &self.message else {
            return Todo::Nothing;
        };
        let (text, complete) = said(raw);
        let Some(line) = self.lines.last_mut() else {
            return Todo::Nothing;
        };
        self.unwritten |= line.text != text || complete;
        line.text = text;
        line.complete = complete;
        if complete {
            self.message = Message::Past;
        }
        if self.unwritten && (complete || now.saturating_sub(self.written_at) >= WRITE_EVERY_MS) {
            self.written(now)
        } else {
            Todo::Nothing
        }
    }
}

/// What the start of a text line is.
enum Sight {
    /// The spoken line, with what came behind its marker.
    Marker(String),
    /// Where a code block begins or ends.
    Fence,
    /// Neither, or not yet.
    Unsure,
}

/// Adds `piece` to the start of a line, `so_far`, and looks at it. In a code block the marker is only an example.
fn look(so_far: &mut String, piece: &str, fenced: bool) -> Sight {
    const FENCE: &str = "```";
    so_far.push_str(piece);
    let head = so_far.trim_start().trim_start_matches('*');
    if head.starts_with(FENCE) {
        return Sight::Fence;
    }
    match head.strip_prefix(MARKER) {
        Some(said) if !fenced => Sight::Marker(said.to_owned()),
        _ => Sight::Unsure,
    }
}

/// The words of a spoken line whose text behind the marker is `raw`, and whether its end is there: an empty line, a rule
/// or ` --- `.
fn said(raw: &str) -> (String, bool) {
    let mut words: Vec<&str> = Vec::new();
    // A bold marker ends in `**`.
    let mut lines = raw.trim_start_matches('*').split('\n').peekable();
    while let Some(line) = lines.next() {
        let finished = lines.peek().is_some();
        let line = line.trim();
        if let Some((before, _)) = line.split_once(" --- ") {
            words.extend(before.split_whitespace());
            return (words.join(" "), true);
        }
        let marks = !line.is_empty() && line.chars().all(|c| matches!(c, '-' | '*' | '_' | '─' | '—' | '━'));
        if marks {
            if finished && line.chars().count() >= 3 {
                return (words.join(" "), true);
            }
            if !finished {
                // Perhaps the start of a rule, which is not said.
                break;
            }
        }
        if line.is_empty() && finished && !words.is_empty() {
            return (words.join(" "), true);
        }
        words.extend(line.split_whitespace());
    }
    (words.join(" "), raw.len() > LONGEST_LINE)
}

/// The text of a message: a string, or its text blocks, each on a line of its own.
fn text_of(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}
