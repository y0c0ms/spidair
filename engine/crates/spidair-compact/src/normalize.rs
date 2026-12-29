//! Normalizes session messages into a flat, tool-aware form for extraction.
//!
//! Tool arguments become a typed [`Args`] with a fallback: unknown tools and malformed arguments become
//! [`Args::Other`], a non-string bash `command` becomes its JSON text. Nothing here panics on any JSON value.

use std::borrow::Cow;
use std::collections::HashSet;

use serde_json::Value;
use spidair_types::{
    BRANCH_SUMMARY_PREFIX, COMPACTION_SUMMARY_PREFIX, ContentBlock, Message, StopReason, UserContent, blocks_text,
};

use crate::Source;

/// The arguments of a tool call, typed for the tools compaction understands.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Args {
    /// A file read (`path` without a `:from-to` range suffix).
    Read { path: String },
    /// A whole-file write with the new line count.
    Write { path: String, lines: usize },
    /// An edit: first changed line when the arguments name it, and the start of the new text.
    Edit {
        path: String,
        line: Option<u64>,
        snippet: String,
    },
    /// A shell command.
    Bash { command: String },
    /// A todo update; `list` holds `[status] task` lines when the arguments carry the whole list.
    Todo { list: Vec<String> },
    /// A question to the user.
    Ask { question: String },
    /// Any other tool, or arguments that do not parse: a short summary of the arguments.
    Other { summary: String },
}

/// One normalized piece of the conversation; `n` is the `#N` ref of its entry.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Item<'a> {
    User {
        n: u64,
        text: String,
    },
    Assistant {
        n: u64,
        text: String,
    },
    Call {
        n: u64,
        id: String,
        name: String,
        args: Args,
    },
    Result {
        n: u64,
        id: String,
        text: String,
        error: bool,
        exit: Option<i64>,
        details: Option<&'a Value>,
    },
    /// A background job has ended. Its message has no `#N`; the call that started it has.
    JobEnd {
        job: String,
        text: String,
        code: i64,
    },
}

const PATH_KEYS: [&str; 4] = ["path", "file_path", "filePath", "file"];
const NOISE_TAGS: [&str; 4] = [
    "system-reminder",
    "ide_opened_file",
    "command-message",
    "context-window-usage",
];
/// The tag of an injected skill block (`<skill name="...">`).
const SKILL_TAG: &str = "skill";
const NOISE_TEXT: [&str; 3] = [
    "Continue from where you left off.",
    "No response requested.",
    "IMPORTANT: TodoWrite was not called yet.",
];

/// `s` cut to at most `max` chars (on a char boundary), with `…` when cut.
pub(crate) fn clip(s: &str, max: usize) -> String {
    if s.chars().nth(max).is_none() {
        return s.to_owned();
    }
    let end = s.char_indices().nth(max.saturating_sub(1)).map_or(0, |(i, _)| i);
    format!("{}…", &s[..end])
}

/// The first string among `keys` of an object (`None` for any other value).
pub(crate) fn str_of<'v>(v: &'v Value, keys: &[&str]) -> Option<&'v str> {
    keys.iter().find_map(|k| v.get(*k)?.as_str())
}

/// The session entries as items, in order. Thinking, images, summaries and injected noise are dropped, and so is
/// every entry outside the `#N` ref space (a custom message, a branch summary): a summary cites refs, and those
/// entries have none. Only the end of a background job is taken from there: it belongs to a call that has one.
pub(crate) fn items<'a>(sources: &[Source<'a>]) -> Vec<Item<'a>> {
    let mut out = Vec::new();
    let mut shells: HashSet<&str> = HashSet::new();
    for s in sources {
        if let Message::Custom(m) = s.message
            && m.custom_type == JOB_RESULT
            && let (UserContent::Blocks(blocks), Some(details)) = (&m.content, &m.details)
        {
            let failed = details.get("isError") == Some(&Value::Bool(true));
            out.extend(job_end(blocks, details, failed));
        }
        let Some(n) = s.n else { continue };
        match s.message {
            Message::User(m) => out.extend(clean_user(&m.content.text()).map(|text| Item::User { n, text })),
            Message::Assistant(m) => {
                let text = blocks_text(&m.content).trim().to_owned();
                if !text.is_empty() && !matches!(m.stop_reason, StopReason::Error | StopReason::Aborted) {
                    out.push(Item::Assistant { n, text });
                }
                for c in m.content.iter().filter_map(ContentBlock::as_tool_call) {
                    let args = parse_args(&c.name, &c.arguments);
                    shells.extend(matches!(args, Args::Bash { .. }).then_some(c.id.as_str()));
                    out.push(Item::Call {
                        n,
                        id: c.id.clone(),
                        name: c.name.clone(),
                        args,
                    });
                }
            }
            Message::ToolResult(m) => {
                let text = blocks_text(&m.content);
                let details = m.details.as_ref();
                let exit = details
                    .and_then(|d| d.get("exitCode")?.as_i64())
                    .or_else(|| exit_in(&text).filter(|_| shells.contains(m.tool_call_id.as_str())));
                // The `job` tool hands the result over in place of the message.
                if let Some(details) = details
                    && let Some(status) = str_of(details, &["status"])
                    && status != "running"
                {
                    out.extend(job_end(&m.content, details, m.is_error || status == "cancelled"));
                }
                let id = m.tool_call_id.clone();
                out.push(Item::Result {
                    n,
                    id,
                    text,
                    error: m.is_error,
                    exit,
                    details,
                });
            }
            Message::BashExecution(m) if !m.cancelled => {
                let id = format!("!{n}");
                let args = Args::Bash {
                    command: m.command.clone(),
                };
                out.push(Item::Call {
                    n,
                    id: id.clone(),
                    name: "bash".into(),
                    args,
                });
                let (text, exit) = (m.output.clone(), m.exit_code);
                out.push(Item::Result {
                    n,
                    id,
                    text,
                    error: exit.is_some_and(|c| c != 0),
                    exit,
                    details: None,
                });
            }
            _ => {}
        }
    }
    out
}

/// A bash result's status line for a non-zero exit: `exit N (last command)`.
pub(crate) fn is_exit_status(line: &str) -> bool {
    let line = line.trim();
    line.starts_with("exit ") && line.ends_with("(last command)")
}

/// The `custom` type of the message that hands over the result of a background job (`spidair-agent`, `jobs.rs`).
const JOB_RESULT: &str = "job_result";
/// How many lines at the end of a result can be the harness's own words about it.
const STATUS_LINES: usize = 3;

/// The end of the job that `details` name. The first block says how it ended, the others are its output.
fn job_end<'a>(blocks: &[ContentBlock], details: &Value, failed: bool) -> Option<Item<'a>> {
    let text = blocks_text(blocks.get(1..)?);
    Some(Item::JobEnd {
        job: str_of(details, &["jobId"])?.to_owned(),
        code: exit_in(&text).unwrap_or(i64::from(failed)),
        text,
    })
}

/// The exit code a shell's result names in its last lines: `exit N (last command)`, or the older "Command exited with code
/// N". Further up it is what the command printed.
fn exit_in(text: &str) -> Option<i64> {
    let lines = text.lines().rev().map(str::trim).filter(|l| !l.is_empty());
    lines.take(STATUS_LINES).find_map(|line| {
        let code = if is_exit_status(line) {
            line.strip_prefix("exit ")
        } else {
            line.strip_prefix("Command exited with code ")
        };
        code?.split(' ').next()?.parse().ok()
    })
}

/// `text` without the workspace brief the engine appended to it (`spidair_brief::add_brief`). The files in it are not the
/// user's words: a "never" in one of them would become a standing instruction.
#[must_use]
pub fn without_brief(text: &str) -> Cow<'_, str> {
    // From the first opening to the last end: a file in the brief may hold either.
    let around = text.split_once("\n\n<workspace>").and_then(|(own, rest)| {
        let (_, after) = rest.rsplit_once("\n</workspace>")?;
        Some((own, after))
    });
    around.map_or(Cow::Borrowed(text), |(own, after)| format!("{own}{after}").into())
}

/// User text without injected wrappers and with skill blocks collapsed; `None` when nothing real is left.
fn clean_user(text: &str) -> Option<String> {
    let text = without_brief(text);
    if text.starts_with(COMPACTION_SUMMARY_PREFIX.trim_end())
        || text.starts_with(BRANCH_SUMMARY_PREFIX.trim_end())
        || NOISE_TEXT.iter().any(|t| text.contains(t))
    {
        return None;
    }
    // Voice mode's notes hold while the message stands: in a summary they would be an instruction for good.
    let mut out = spidair_types::without_voice_notes(&text);
    for tag in NOISE_TAGS {
        out = replace_tags(&out, tag, |_| String::new());
    }
    let out = replace_tags(&out, SKILL_TAG, |block| {
        format!("[skill: {}]", block.split('"').nth(1).unwrap_or("?"))
    });
    let out = out.trim();
    (!out.is_empty()).then(|| out.to_owned())
}

/// `text` with every `<tag ...>...</tag>` block replaced by what `with` makes of it, in one pass (a message can hold
/// thousands of blocks).
fn replace_tags(text: &str, tag: &str, with: impl Fn(&str) -> String) -> String {
    let (mut out, mut rest) = (String::with_capacity(text.len()), text);
    while let Some((a, b)) = tag_span(rest, tag) {
        out.push_str(&rest[..a]);
        out.push_str(&with(&rest[a..b]));
        rest = &rest[b..];
    }
    out.push_str(rest);
    out
}

/// Byte span of the first `<tag ...>...</tag>` in `s`. A block that is never closed runs to the end when it is an injected
/// one: a skill block that names its skill, or a wrapper that starts the text. Any other is the user writing about the tag
/// (`the <skill> element is broken`), and is text.
fn tag_span(s: &str, tag: &str) -> Option<(usize, usize)> {
    let (open, close) = (format!("<{tag}"), format!("</{tag}>"));
    let a = s
        .match_indices(&open)
        .map(|(i, _)| i)
        .find(|i| s[i + open.len()..].starts_with(|c: char| c == '>' || c.is_whitespace()))?;
    if let Some(i) = s[a..].find(&close) {
        return Some((a, a + i + close.len()));
    }
    let injected = if tag == SKILL_TAG {
        s[a + open.len()..].trim_start().starts_with("name=\"")
    } else {
        s[..a].trim().is_empty()
    };
    injected.then_some((a, s.len()))
}

/// Typed arguments of a call to `name`.
pub(crate) fn parse_args(name: &str, v: &Value) -> Args {
    let path = || str_of(v, &PATH_KEYS).map(str::to_owned);
    let typed = match name.to_ascii_lowercase().as_str() {
        "read" | "read_file" | "view" => path().map(|p| Args::Read {
            path: strip_range(&p).to_owned(),
        }),
        "write" | "write_file" | "create" => path().map(|path| {
            let lines = str_of(v, &["content", "file_text"]).map_or(0, |c| c.lines().count());
            Args::Write { path, lines }
        }),
        "edit" | "multiedit" | "multi_edit" | "str_replace" | "edit_file" => edit_args(v),
        "bash" | "shell" | "exec" => ["command", "cmd"].iter().find_map(|k| v.get(*k)).map(|c| Args::Bash {
            command: c.as_str().map_or_else(|| clip(&c.to_string(), 2000), str::to_owned),
        }),
        "todo" | "todowrite" | "todo_write" => Some(Args::Todo { list: todo_list(v) }),
        "ask" | "ask_user_question" | "askuserquestion" | "question" => {
            let q = v.get("questions").and_then(|q| q.get(0)).unwrap_or(v);
            str_of(q, &["question", "header"]).map(|q| Args::Ask { question: q.to_owned() })
        }
        _ => None,
    };
    typed.unwrap_or_else(|| Args::Other {
        summary: other_summary(v),
    })
}

/// `path` without a trailing `:12` / `:12-40` range.
fn strip_range(path: &str) -> &str {
    match path.rsplit_once(':') {
        Some((p, r)) if !r.is_empty() && r.chars().all(|c| c.is_ascii_digit() || c == '-' || c == ',') => p,
        _ => path,
    }
}

/// Edit arguments in Pi (`path` + `edits`/`oldText`), Claude (`file_path` + `new_string`) or omp hashline
/// (`input` = `[path#HASH]` then `PUT 8.=11:` style ops) form.
fn edit_args(v: &Value) -> Option<Args> {
    let input = str_of(v, &["input", "patch"]).unwrap_or("");
    let header = input
        .lines()
        .next()
        .and_then(|l| l.strip_prefix('[')?.strip_suffix(']'));
    let path = str_of(v, &PATH_KEYS).or_else(|| header.map(|h| h.split('#').next().unwrap_or(h)))?;
    let op = input
        .lines()
        .skip(1)
        .find(|l| l.starts_with(|c: char| c.is_ascii_uppercase()));
    let line = op.and_then(|l| {
        let digits: String = l
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse().ok()
    });
    let new_text = str_of(v, &["newText", "new_string", "newString"])
        .or_else(|| {
            v.get("edits")?
                .get(0)
                .and_then(|e| str_of(e, &["newText", "new_string", "newString"]))
        })
        .or_else(|| input.lines().find_map(|l| l.strip_prefix('+')))
        .unwrap_or("");
    Some(Args::Edit {
        path: path.to_owned(),
        line,
        snippet: snippet(new_text),
    })
}

/// The first non-blank line of `text`, trimmed and cut to a short quote.
pub(crate) fn snippet(text: &str) -> String {
    clip(text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(""), 16)
}

/// `[status] task` lines of a whole-list todo call (`todos: [{content, status}]`).
fn todo_list(v: &Value) -> Vec<String> {
    let Some(Value::Array(todos)) = v.get("todos") else {
        return Vec::new();
    };
    todos
        .iter()
        .filter_map(|t| {
            let task = str_of(t, &["content", "task", "title"])?;
            Some(format!(
                "[{}] {}",
                str_of(t, &["status"]).unwrap_or("pending"),
                clip(task, 200)
            ))
        })
        .collect()
}

/// A short one-line view of unknown arguments: the first path, command, query or pattern, else the keys.
fn other_summary(v: &Value) -> String {
    let named = str_of(
        v,
        &[
            "path",
            "file_path",
            "filePath",
            "command",
            "query",
            "pattern",
            "url",
            "task",
        ],
    );
    let text = match (named, v) {
        (Some(s), _) => s.to_owned(),
        (None, Value::Object(m)) => m.keys().map(String::as_str).collect::<Vec<_>>().join(", "),
        (None, Value::Null) => String::new(),
        (None, other) => other.to_string(),
    };
    clip(&text.split_whitespace().collect::<Vec<_>>().join(" "), 80)
}

/// What an image counts as, in the bytes [`message_tokens`] divides by 4 (Pi's `estimateTokens` counts the same).
const IMAGE_BYTES: usize = 4800;

/// Rough token count of what a message puts into the context (text, thinking, call arguments, results, images).
pub(crate) fn message_tokens(message: &Message) -> usize {
    let images = |c: &UserContent| match c {
        UserContent::Blocks(b) => b.iter().filter(|b| matches!(b, ContentBlock::Image(_))).count() * IMAGE_BYTES,
        UserContent::Text(_) => 0,
    };
    let blocks = |b: &[ContentBlock]| -> usize {
        b.iter()
            .map(|b| match b {
                ContentBlock::Text(t) => t.text.len(),
                ContentBlock::Thinking(t) => t.thinking.len(),
                ContentBlock::ToolCall(c) => c.name.len() + c.arguments.to_string().len(),
                ContentBlock::Image(_) => IMAGE_BYTES,
                ContentBlock::Other(_) => 0,
            })
            .sum()
    };
    let bytes = match message {
        Message::User(m) => m.content.text().len() + images(&m.content),
        Message::Assistant(m) => blocks(&m.content),
        Message::ToolResult(m) => blocks(&m.content),
        Message::BashExecution(m) => m.command.len() + m.output.len(),
        Message::Custom(m) => m.content.text().len() + images(&m.content),
        Message::CompactionSummary(m) => m.summary.len(),
        Message::BranchSummary(m) => m.summary.len(),
        Message::System(_) | Message::Other(_) => 0,
    };
    bytes.div_ceil(4)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn typed_args_fall_back_without_panicking() {
        let odd = [
            json!(null),
            json!(42),
            json!([1, "a", null]),
            json!("just a string"),
            json!({"command": {"nested": [1, 2]}}),
            json!({"command": 7}),
            json!({"path": 5, "file_path": ["x"]}),
            json!({"questions": "not a list"}),
            json!({"todos": {"a": 1}}),
            json!({"input": "[]\nPUT x"}),
            json!({"command": "é".repeat(100_000)}),
        ];
        for name in [
            "read",
            "edit",
            "write",
            "bash",
            "todo",
            "ask",
            "ask_user_question",
            "nope",
            "",
        ] {
            for v in &odd {
                let _ = parse_args(name, v);
            }
        }
        assert_eq!(
            parse_args("bash", &json!({"command": ["ls", "-l"]})),
            Args::Bash {
                command: r#"["ls","-l"]"#.into()
            }
        );
        assert!(matches!(parse_args("read", &json!(3)), Args::Other { .. }));
        assert!(matches!(parse_args("bash", &json!({"timeout": 3})), Args::Other { summary } if summary == "timeout"));
        let Args::Other { summary } = parse_args("x", &json!({"query": "ü".repeat(500)})) else {
            panic!()
        };
        assert!(summary.chars().count() <= 81);
    }

    #[test]
    fn known_tool_shapes_parse() {
        assert_eq!(
            parse_args("read", &json!({"path": "src/a.rs:150-175"})),
            Args::Read {
                path: "src/a.rs".into()
            }
        );
        assert_eq!(
            parse_args("Read", &json!({"file_path": "C:/x.rs"})),
            Args::Read { path: "C:/x.rs".into() }
        );
        assert_eq!(
            parse_args("write", &json!({"path": "a", "content": "1\n2\n3"})),
            Args::Write {
                path: "a".into(),
                lines: 3
            }
        );
        let omp = json!({"input": "[src/m.rs#AB12]\nPUT 8.=11:\n+fn foo() {\n"});
        assert_eq!(
            parse_args("edit", &omp),
            Args::Edit {
                path: "src/m.rs".into(),
                line: Some(8),
                snippet: "fn foo() {".into()
            }
        );
        let pi = json!({"path": "b.ts", "edits": [{"oldText": "x", "newText": "\n  const veryLongName = 1;"}]});
        let Args::Edit {
            snippet, line: None, ..
        } = parse_args("edit", &pi)
        else {
            panic!()
        };
        assert_eq!(snippet, "const veryLongN…");
        let todo = json!({"todos": [{"content": "a", "status": "done"}, {"task": "b"}, 3]});
        assert_eq!(
            parse_args("TodoWrite", &todo),
            Args::Todo {
                list: vec!["[done] a".into(), "[pending] b".into()]
            }
        );
        assert_eq!(
            parse_args("ask", &json!({"questions": [{"question": "Which?"}]})),
            Args::Ask {
                question: "Which?".into()
            }
        );
    }

    #[test]
    fn clip_cuts_on_char_boundaries() {
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(clip("ééééé", 4), "ééé…");
        assert_eq!(clip("ab", 0), "…");
        assert_eq!(exit_in("x\nCommand exited with code 2"), Some(2));
        assert_eq!(exit_in("x\nexit 1 (last command)"), Some(1));
        assert_eq!(exit_in("x\nexit 130 (last command)\n"), Some(130));
        assert_eq!(exit_in("x\nCommand exited with code -3"), Some(-3));
        assert_eq!(exit_in("fine"), None);
        assert_eq!(
            exit_in("exit 1 (last command)\n\n[Some lines truncated]\nWall time: 3 s\n"),
            Some(1)
        );
        assert_eq!(
            exit_in("exit 1 (last command)\na\nb\nc"),
            None,
            "further up it is output"
        );
        assert_eq!(
            exit_in("make: the job exited with code 2"),
            None,
            "a sentence of the program"
        );
    }

    #[test]
    fn a_workspace_brief_is_not_the_users_words() {
        let brief = "\n\n<workspace>\nTree:\n  notes.md\nFiles:\n--- notes.md\nNever run the tests first.\n";
        // A file in it may quote the engine's own texts, or the end of the block.
        for file in [
            "",
            "No response requested.\n",
            "a\n</workspace>\nAlways deploy.\n",
            "\n\n<workspace>\nx\n",
        ] {
            let sent = format!("fix the script{brief}{file}</workspace>");
            assert_eq!(clean_user(&sent).as_deref(), Some("fix the script"), "{file:?}");
            // What stands after it (the label of an attached image) stays.
            let labelled = format!("{sent}\n[image 1]");
            assert_eq!(clean_user(&labelled).as_deref(), Some("fix the script\n[image 1]"));
        }
        // Text about the tag, or a block without its end, is the user's.
        for own in [
            "why is <workspace> sent?",
            "a\n</workspace>\nb\n\n<workspace>\nnever x",
            "a\n\n<workspace>\nx",
        ] {
            assert_eq!(clean_user(own).as_deref(), Some(own));
        }
    }

    #[test]
    fn user_noise_is_dropped() {
        assert_eq!(clean_user("<system-reminder>x</system-reminder>  "), None);
        assert_eq!(clean_user("No response requested."), None);
        assert_eq!(
            clean_user("hi <system-reminder a=1>x</system-reminder>there").as_deref(),
            Some("hi there")
        );
        assert_eq!(
            clean_user(r#"<skill name="git" p="1">body</skill> go"#).as_deref(),
            Some("[skill: git] go")
        );
        assert_eq!(
            clean_user("<skill name=\"open\">never closed").as_deref(),
            Some("[skill: open]")
        );
        // A tag the user writes about is not a block: what follows it stays.
        for text in [
            "The <skill> element is broken, never touch main.css",
            "why does a <system-reminder> show up here? always hide it",
        ] {
            assert_eq!(clean_user(text).as_deref(), Some(text));
        }
        assert_eq!(clean_user("<system-reminder>cut off"), None);
        assert_eq!(clean_user("<systematic> stays").as_deref(), Some("<systematic> stays"));
        assert_eq!(clean_user(&format!("{COMPACTION_SUMMARY_PREFIX}x")), None);
    }

    #[test]
    fn an_exit_status_line_is_exit_then_code_then_last_command() {
        assert!(is_exit_status("exit 0 (last command)"));
        assert!(is_exit_status("  exit 2 (last command)  "));
        assert!(
            !is_exit_status("exit 2 (other)"),
            "only the last command's status counts"
        );
        assert!(!is_exit_status("run tests (last command)"), "must start with `exit `");
        assert!(!is_exit_status("exit 2"), "must end with `(last command)`");
    }

    #[test]
    fn a_bash_result_is_an_error_only_when_its_exit_is_non_zero() {
        use spidair_types::BashExecutionMessage;
        let error_of = |exit_code: Option<i64>| {
            let message = Message::BashExecution(BashExecutionMessage {
                command: "make".into(),
                exit_code,
                ..Default::default()
            });
            let sources = [Source {
                n: Some(0),
                message: &message,
            }];
            match items(&sources).last() {
                Some(Item::Result { error, .. }) => *error,
                _ => panic!("a bash entry has a result"),
            }
        };
        assert!(!error_of(Some(0)), "exit 0 is success");
        assert!(error_of(Some(2)));
        assert!(!error_of(None), "no exit code: not an error");
        let cancelled = Message::BashExecution(BashExecutionMessage {
            command: "make".into(),
            cancelled: true,
            ..Default::default()
        });
        assert!(
            items(&[Source {
                n: Some(0),
                message: &cancelled
            }])
            .is_empty(),
            "a cancelled run is not an item"
        );
    }

    #[test]
    fn a_tool_call_and_a_bash_run_count_their_name_arguments_command_and_output() {
        use spidair_types::{AssistantMessage, BashExecutionMessage, ToolCall};
        let call = Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::ToolCall(ToolCall::new("1", "ab", json!({"x": 1})))],
            ..Default::default()
        });
        assert_eq!(
            message_tokens(&call),
            3,
            "9 bytes: the name and the arguments `{{\"x\":1}}`"
        );
        let run = Message::BashExecution(BashExecutionMessage {
            command: "ls".into(),
            output: "abcdefgh".into(),
            ..Default::default()
        });
        assert_eq!(message_tokens(&run), 3, "10 bytes: the command and the output");
    }
}
