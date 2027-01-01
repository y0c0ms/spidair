//! Reads a Pi, spidair or omp session JSONL (read-only) into its entries, the facts the measures need, and the
//! lineage (`id` / `parentId`). Messages themselves are parsed again on demand from their line, so a 600 MB session
//! does not stay in memory.
//!
//! `n` is the 0-based line number (`#N`). omp starts with a `title` line and Pi with a `session` header; neither has
//! a `parentId`, so they are not part of any lineage.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use spidair_types::{COMPACTION_SUMMARY_PREFIX, Message};

use super::measure::{norm_command, norm_path, words};

/// What a tool call did, as far as the measures care.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Act {
    Read(String),
    Edit(String),
    /// A shell command, normalised (see [`norm_command`]).
    Bash(String),
    /// A shell call whose `command` is not a string.
    BadBash,
    /// A todo call: the task texts it names.
    Todo(Vec<String>),
    /// Any other tool call (it still counts toward the window).
    Other,
}

#[derive(Debug)]
pub(crate) enum Kind {
    /// A message (or a `custom_message`): the user text of a user message, the acts of an assistant message.
    Message {
        user: Option<String>,
        acts: Vec<Act>,
    },
    Compaction {
        first_kept: Option<usize>,
        summary: String,
    },
    Other,
}

#[derive(Debug)]
pub(crate) struct Entry {
    /// Byte offset and length of the line.
    pub(crate) at: (u64, usize),
    /// The entry's `#N` ref, `None` when it takes no number (see `spidair_compact::counted_entry`).
    pub(crate) refn: Option<u64>,
    pub(crate) parent: Option<usize>,
    pub(crate) kind: Kind,
}

/// A session file: entries by line number, document frequencies of content words.
#[derive(Debug)]
pub(crate) struct Session {
    pub(crate) path: PathBuf,
    pub(crate) bytes: u64,
    pub(crate) entries: Vec<Entry>,
    /// Content word -> number of entries containing it.
    pub(crate) df: HashMap<String, u32>,
}

impl Session {
    pub(crate) fn load(path: &Path) -> io::Result<Self> {
        let mut reader = BufReader::with_capacity(1 << 20, File::open(path)?);
        let (mut line, mut at) = (Vec::new(), 0u64);
        let (mut raw, mut ids, mut cwd) = (Vec::new(), HashMap::new(), String::new());
        let mut df = HashMap::new();
        let mut counted = 0u64;
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            if read == 0 {
                break;
            }
            let v: Value = serde_json::from_slice(&line).unwrap_or(Value::Null);
            if let Some(id) = v["id"].as_str() {
                ids.insert(id.to_owned(), raw.len());
            }
            if v["type"] == "session" {
                v["cwd"].as_str().unwrap_or("").clone_into(&mut cwd);
            }
            count_words(&mut df, &v);
            let refn = spidair_compact::counted_entry(&v).then(|| {
                counted += 1;
                counted - 1
            });
            raw.push((
                (at, read),
                v["parentId"].as_str().map(str::to_owned),
                refn,
                facts(&v, &cwd),
            ));
            at += read as u64;
        }
        let entries = raw
            .into_iter()
            .map(|(at, parent, refn, kind)| Entry {
                at,
                refn,
                parent: parent.and_then(|p| ids.get(&p).copied()),
                kind: kind.resolve(&ids),
            })
            .collect();
        Ok(Self {
            path: path.to_owned(),
            bytes: at,
            entries,
            df,
        })
    }

    /// Lines from the root to `i` (inclusive).
    pub(crate) fn lineage(&self, i: usize) -> Vec<usize> {
        let mut out = vec![i];
        while let Some(p) = self.entries[*out.last().unwrap_or(&i)].parent {
            if out.len() > self.entries.len() {
                break;
            }
            out.push(p);
        }
        out.reverse();
        out
    }

    /// Entries after `i` on its newest branch (the child with the highest line number, repeatedly).
    pub(crate) fn continuation(&self, i: usize) -> Vec<usize> {
        let mut newest_child: HashMap<usize, usize> = HashMap::new();
        for (c, e) in self.entries.iter().enumerate().skip(i + 1) {
            if let Some(p) = e.parent {
                newest_child.insert(p, c);
            }
        }
        let mut out = Vec::new();
        let mut at = i;
        while let Some(&c) = newest_child.get(&at) {
            out.push(c);
            at = c;
        }
        out
    }

    /// The messages of the given lines, parsed from the file (other lines skipped), with their `#N` refs (`None` for
    /// an entry outside the ref space). The count of messages that only parse as [`Message::Other`] goes to `unparsed`.
    pub(crate) fn messages(&self, lines: &[usize], unparsed: &mut usize) -> io::Result<Vec<(Option<u64>, Message)>> {
        let mut file = BufReader::new(File::open(&self.path)?);
        let mut out = Vec::new();
        for &i in lines
            .iter()
            .filter(|&&i| matches!(self.entries[i].kind, Kind::Message { .. }))
        {
            let (at, len) = self.entries[i].at;
            file.seek(SeekFrom::Start(at))?;
            let mut buf = vec![0; len];
            file.read_exact(&mut buf)?;
            let v: Value = serde_json::from_slice(&buf).unwrap_or(Value::Null);
            let Some(m) = message_of(&v) else { continue };
            let known = ["user", "assistant", "toolResult"]
                .iter()
                .any(|r| v["message"]["role"] == *r);
            *unparsed += usize::from(matches!(m, Message::Other(_)) && known);
            out.push((self.entries[i].refn, m));
        }
        Ok(out)
    }
}

/// Kind with the `firstKeptEntryId` still unresolved.
enum RawKind {
    Message { user: Option<String>, acts: Vec<Act> },
    Compaction { first_kept: String, summary: String },
    Other,
}

impl RawKind {
    fn resolve(self, ids: &HashMap<String, usize>) -> Kind {
        match self {
            Self::Message { user, acts } => Kind::Message { user, acts },
            Self::Compaction { first_kept, summary } => Kind::Compaction {
                first_kept: ids.get(&first_kept).copied(),
                summary,
            },
            Self::Other => Kind::Other,
        }
    }
}

/// The message of a `message` or `custom_message` entry. Assistant messages that lack fields the contract needs
/// (older Pi, omp) get neutral defaults instead of becoming [`Message::Other`].
pub(crate) fn message_of(v: &Value) -> Option<Message> {
    let raw = match v["type"].as_str()? {
        "message" => v.get("message")?.clone(),
        "custom_message" => json!({"role": "custom", "customType": v["customType"], "content": v["content"],
            "display": v["display"].as_bool().unwrap_or(false), "timestamp": 0}),
        _ => return None,
    };
    let parsed: Message = serde_json::from_value(raw.clone()).ok()?;
    if !matches!(parsed, Message::Other(_)) {
        return Some(parsed);
    }
    let mut patched = raw;
    let obj = patched.as_object_mut()?;
    for (k, d) in [
        ("api", json!("")),
        ("provider", json!("")),
        ("model", json!("")),
        ("timestamp", json!(0)),
    ] {
        obj.entry(k).or_insert(d);
    }
    if !obj.get("timestamp").is_some_and(Value::is_u64) {
        obj.insert("timestamp".into(), json!(0));
    }
    obj.entry("stopReason").or_insert(json!("stop"));
    obj.remove("usage");
    Some(serde_json::from_value(patched.clone()).unwrap_or(Message::Other(patched)))
}

/// The facts of one line.
fn facts(v: &Value, cwd: &str) -> RawKind {
    match v["type"].as_str() {
        Some("compaction") => RawKind::Compaction {
            first_kept: v["firstKeptEntryId"].as_str().unwrap_or("").to_owned(),
            summary: v["summary"].as_str().unwrap_or("").to_owned(),
        },
        Some("message" | "custom_message") => {
            let m = &v["message"];
            let user = (m["role"] == "user").then(|| user_text(&m["content"])).flatten();
            let acts = blocks(&m["content"]).filter_map(|b| act(b, cwd)).collect();
            RawKind::Message { user, acts }
        }
        _ => RawKind::Other,
    }
}

fn blocks(content: &Value) -> impl Iterator<Item = &Value> {
    content.as_array().into_iter().flatten()
}

/// The text a user typed (`None` for injected compaction / branch summaries and empty messages).
fn user_text(content: &Value) -> Option<String> {
    let text = match content {
        Value::String(s) => s.clone(),
        _ => blocks(content)
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    };
    let summary =
        text.starts_with(COMPACTION_SUMMARY_PREFIX.trim_end()) || text.starts_with("The following is a summary");
    (!summary && !text.trim().is_empty()).then_some(text)
}

const READERS: [&str; 7] = ["cat", "sed", "head", "tail", "bat", "less", "nl"];

/// What a tool call block did.
fn act(block: &Value, cwd: &str) -> Option<Act> {
    if block["type"] != "toolCall" {
        return None;
    }
    let args = &block["arguments"];
    let path = || {
        ["path", "file_path", "filePath", "file"]
            .iter()
            .find_map(|k| args[*k].as_str())
            .map(|p| norm_path(p, cwd))
    };
    let name = block["name"].as_str().unwrap_or("").to_ascii_lowercase();
    let act = match name.as_str() {
        "read" | "read_file" | "view" => path().map(Act::Read),
        "write" | "write_file" | "create" => path().map(Act::Edit),
        "edit" | "multiedit" | "multi_edit" | "str_replace" | "edit_file" => path()
            .or_else(|| hashline_path(args["input"].as_str()?).map(|p| norm_path(p, cwd)))
            .map(Act::Edit),
        "bash" | "shell" | "exec" => Some(match &args["command"] {
            Value::String(c) => shell_read(c, cwd).map_or_else(|| Act::Bash(norm_command(c)), Act::Read),
            _ => Act::BadBash,
        }),
        "todo" | "todowrite" | "todo_write" => Some(Act::Todo(todo_texts(args))),
        _ => None,
    };
    Some(act.unwrap_or(Act::Other))
}

/// The path of an omp hashline edit (`[path#HASH]` first line).
fn hashline_path(input: &str) -> Option<&str> {
    let head = input.lines().next()?.strip_prefix('[')?.strip_suffix(']')?;
    Some(head.split('#').next().unwrap_or(head))
}

/// The first file a `cat`/`sed`/`head`... command reads.
fn shell_read(command: &str, cwd: &str) -> Option<String> {
    let line = command.lines().next()?;
    let first = line.split("&&").map(str::trim).find(|s| !s.starts_with("cd "))?;
    let mut w = first.split_whitespace();
    let reader = w.next().filter(|r| READERS.contains(r))?;
    let args = w.filter(|t| !t.starts_with('-')).skip(usize::from(reader == "sed"));
    args.take_while(|t| !t.starts_with(['|', '>']))
        .find(|t| t.contains(['/', '.']) && !t.contains(['\'', '"', '$', '*', '<', '>', '|']))
        .map(|t| norm_path(t, cwd))
}

/// Task texts of a todo call (any `content`/`task`/`text`/`title` strings, nested lists included).
fn todo_texts(args: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![args];
    while let Some(v) = stack.pop() {
        match v {
            Value::Array(a) => stack.extend(a),
            Value::Object(o) => {
                let named = o
                    .iter()
                    .filter(|(k, _)| ["content", "task", "text", "title"].contains(&k.as_str()));
                out.extend(named.filter_map(|(_, x)| x.as_str().map(str::to_owned)));
                stack.extend(o.values().filter(|x| !x.is_string()));
            }
            _ => {}
        }
    }
    out
}

/// Adds the content words of a message line to the document frequencies.
fn count_words(df: &mut HashMap<String, u32>, v: &Value) {
    let m = &v["message"];
    let mut text = String::new();
    match &m["content"] {
        Value::String(s) => text.push_str(s),
        c => {
            for b in blocks(c) {
                for k in ["text", "thinking"] {
                    text.push_str(b[k].as_str().unwrap_or(""));
                    text.push('\n');
                }
                if b["type"] == "toolCall" {
                    text.push_str(&b["arguments"].to_string());
                }
            }
        }
    }
    if text.is_empty() {
        return;
    }
    let mut seen: Vec<String> = words(&text).collect();
    seen.sort_unstable();
    seen.dedup();
    for w in seen {
        *df.entry(w).or_insert(0) += 1;
    }
}
