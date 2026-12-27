//! Extracts the summary sections (instructions, todo, decisions, working set, commands, commits, user messages,
//! brief transcript) from normalized items. Items are `- ` entries; continuation lines are separated by `\n`.

use std::collections::HashMap;

use serde_json::Value;

use crate::normalize::{Args, Item, clip, is_exit_status, snippet, str_of};
use crate::{ASK_RECEIPT, estimate_tokens};

/// Token cap of one standing instruction entry, and of the answer of an ask/answer entry. A message that fits is
/// kept whole; a longer one keeps only its rule sentences, and its entry names the full message by ref.
const INSTRUCTION_ENTRY_TOKENS: usize = 40;
/// Token cap of one rule sentence inside an instruction entry.
const RULE_CLAUSE_TOKENS: usize = 40;
/// Token cap of one user message.
const USER_ITEM_TOKENS: usize = 500;
/// Token budget of the brief transcript.
pub(crate) const BRIEF_TOKENS: usize = 1000;
/// Rule phrases anywhere in a sentence.
const RULES: [&str; 12] = [
    "always",
    "never",
    "only use",
    "prefer",
    "don't",
    "dont",
    "don’t",
    "do not",
    "must",
    "from now on",
    "make sure",
    "avoid",
];
/// Imperative verbs that make a rule when they start a sentence.
const IMPERATIVE_STARTS: [&str; 5] = ["use", "keep", "stop", "remember", "instead"];
const PROBES: [&str; 26] = [
    "git", "cargo", "npm", "pnpm", "yarn", "bun", "npx", "pytest", "go", "make", "kubectl", "ls", "grep", "rg", "find",
    "fd", "tree", "wc", "docker", "gh", "tsc", "node", "uv", "just", "jq", "curl",
];
const WRAPPERS: [&str; 7] = ["sudo", "eb", "ebw", "env", "time", "nice", "timeout"];
const READERS: [&str; 7] = ["cat", "sed", "head", "tail", "bat", "less", "nl"];

/// All sections of a summary. Lists marked "newest first" render in that order; the others oldest first.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct Sections {
    /// Rule lines of foreign summaries (constraints, preferences): a budget of their own, never evicted by
    /// user instructions.
    pub(crate) pinned: Vec<String>,
    pub(crate) instructions: Vec<String>,
    pub(crate) todo: Vec<String>,
    /// Newest first.
    pub(crate) decisions: Vec<String>,
    /// Newest first.
    pub(crate) working: Vec<String>,
    pub(crate) commands: Vec<String>,
    /// Background jobs that have ended, as [`running`] writes them, and what to say of them now. Not rendered: a command of
    /// the summary before can wait for one.
    pub(crate) ended: Vec<(String, String)>,
    pub(crate) commits: Vec<String>,
    /// Newest first.
    pub(crate) user: Vec<String>,
    /// Carried sections of earlier summaries: heading line (empty for none) and raw lines.
    pub(crate) earlier: Vec<(String, Vec<String>)>,
    pub(crate) brief: Vec<String>,
}

/// `text` cut to about `tokens` tokens, with a marker naming the full entry.
fn cut(text: &str, tokens: usize, n: u64) -> String {
    if estimate_tokens(text) <= tokens {
        return text.to_owned();
    }
    marked(&clip(text, tokens * 4), n)
}

/// `kept` followed by the marker that names the full message `#n` (recall expands it).
fn marked(kept: &str, n: u64) -> String {
    format!("{kept} [cut; recall expand #{n}]")
}

/// One line, whitespace collapsed, at most `max` chars.
fn flat(text: &str, max: usize) -> String {
    clip(&text.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// Whether `word` occurs in `lower` with no letter on either side.
fn has_word(lower: &str, word: &str) -> bool {
    lower.match_indices(word).any(|(i, _)| {
        let before = lower[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
        let after = lower[i + word.len()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        before && after
    })
}

/// The sentences of a text: split after `.`/`!`/`?` and at line breaks before a capital or a list item.
fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    // Where the text goes on after the newest blank run: a run is scanned once, not once for each of its characters.
    let mut resumes = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let next = chars.peek().map_or(' ', |(_, n)| *n);
        let ends = matches!(c, '.' | '!' | '?') && next.is_whitespace()
            || c == '\n' && {
                if resumes <= i {
                    resumes = text.len() - text[i..].trim_start().len();
                }
                let line = text[resumes..].lines().next().unwrap_or("");
                line.starts_with(char::is_uppercase) || list_item(line).is_some()
            };
        if ends {
            out.push(text[start..=i].trim());
            start = i + c.len_utf8();
        }
    }
    out.push(text[start..].trim());
    out.retain(|s| !s.is_empty());
    out
}

/// Whether a sentence states a rule: a rule phrase, or an imperative verb first.
fn is_rule(sentence: &str) -> bool {
    let lower = sentence.to_lowercase();
    let first = lower
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .trim_start_matches("please ")
        .trim_start_matches("also ");
    let verb = first.split(|c: char| !c.is_alphanumeric()).next().unwrap_or("");
    RULES.iter().any(|w| has_word(&lower, w)) || IMPERATIVE_STARTS.contains(&verb)
}

/// Whether a user message states a standing instruction.
fn is_instruction(text: &str) -> bool {
    sentences(text).into_iter().any(is_rule)
}

/// A standing instruction: the message verbatim when it fits [`INSTRUCTION_ENTRY_TOKENS`], else its rule
/// sentences, each capped at [`RULE_CLAUSE_TOKENS`], the entry capped at [`INSTRUCTION_ENTRY_TOKENS`].
fn rule_text(text: &str, n: u64) -> String {
    if estimate_tokens(text) <= INSTRUCTION_ENTRY_TOKENS {
        return text.to_owned();
    }
    let rules: Vec<String> = sentences(text)
        .into_iter()
        .filter(|s| is_rule(s))
        .map(|s| clip(s, RULE_CLAUSE_TOKENS * 4))
        .collect();
    marked(&clip(&rules.join(" … "), INSTRUCTION_ENTRY_TOKENS * 4), n)
}

/// The fresh sections of `items` (uncapped lists; merge caps them).
pub(crate) fn sections(items: &[Item<'_>]) -> Sections {
    let mut w = Walk::default();
    for (i, item) in items.iter().enumerate() {
        // The end of a job between a question and its answer does not part them.
        let prev = items[..i].iter().rfind(|i| !matches!(i, Item::JobEnd { .. }));
        w.item(item, prev);
    }
    w.close_turn();
    let mut cards: Vec<(String, Card)> = w.cards.into_iter().collect();
    cards.sort_by_key(|(_, c)| std::cmp::Reverse(c.last));
    let mut decisions = w.decisions;
    decisions.reverse();
    Sections {
        pinned: Vec::new(),
        instructions: w.instructions,
        todo: w.todo.into_iter().collect(),
        decisions,
        working: cards.iter().map(|(p, c)| c.render(p)).collect(),
        commands: w.commands,
        ended: w.ended,
        commits: w.commits,
        user: w.user.into_iter().rev().collect(),
        earlier: Vec::new(),
        brief: brief(items, &w.exits),
    }
}

/// What the walk knows about one file.
#[derive(Debug, Default)]
struct Card {
    read: bool,
    write: bool,
    lines: Option<u64>,
    edit: Option<(Option<u64>, String)>,
    read_n: Option<u64>,
    last: u64,
}

impl Card {
    fn render(&self, path: &str) -> String {
        let chars = path.chars().count();
        let path = match path.char_indices().nth(chars.saturating_sub(59)) {
            Some((at, _)) if chars > 60 => format!("…{}", &path[at..]),
            _ => path.to_owned(),
        };
        let flags = format!(
            "{}{}",
            if self.read { "R" } else { "" },
            if self.write { "W" } else { "" }
        );
        let mut parts = vec![path, flags];
        parts.extend(self.lines.map(|l| format!("{l}L")));
        match &self.edit {
            Some((Some(l), s)) => parts.push(format!("edit@L{l} {s:?}")),
            Some((None, s)) if !s.is_empty() => parts.push(format!("edit {s:?}")),
            _ => {}
        }
        parts.extend(self.read_n.map(|n| format!("read#{n}")));
        parts.join(" ")
    }
}

/// A call waiting for its result.
enum Pending {
    Read(String),
    Edit(String),
    Bash { n: u64, command: String },
    Todo,
    Ask(String),
}

/// What a command line says while its job runs.
fn running(job: &str) -> String {
    format!("still running as {job} ")
}

/// Puts what became of the jobs in `ended` into the lines of their commands.
pub(crate) fn settle(commands: &mut [String], ended: &[(String, String)]) {
    for command in commands {
        for (running, outcome) in ended {
            *command = command.replace(running, outcome);
        }
    }
}

/// State of the single pass over the items.
#[derive(Default)]
struct Walk {
    instructions: Vec<String>,
    todo: Option<String>,
    decisions: Vec<String>,
    turn: Vec<(u64, String)>,
    cards: HashMap<String, Card>,
    commands: Vec<String>,
    /// The call and the command of each background job.
    jobs: HashMap<String, (String, String)>,
    ended: Vec<(String, String)>,
    commits: Vec<String>,
    user: Vec<String>,
    pending: HashMap<String, Pending>,
    exits: HashMap<String, i64>,
}

impl Walk {
    fn item(&mut self, item: &Item<'_>, prev: Option<&Item<'_>>) {
        match item {
            Item::User { n, text } => {
                self.close_turn();
                self.user.push(format!("{} (#{n})", cut(text, USER_ITEM_TOKENS, *n)));
                let asked = match prev {
                    Some(Item::Assistant { text: q, .. }) if q.trim_end().ends_with('?') => Some(question(q)),
                    _ => None,
                };
                let mut cut_answer = false;
                if let Some(q) = &asked {
                    let body = cut(text, INSTRUCTION_ENTRY_TOKENS, *n);
                    cut_answer = body != *text;
                    self.instructions.push(format!("(Q: {q}) A: {body} (#{n})"));
                }
                // A long answer is cut to its start: a rule further on is kept as any other message's would be.
                if (asked.is_none() || cut_answer) && is_instruction(text) {
                    self.instructions.push(format!("{} (#{n})", rule_text(text, *n)));
                }
            }
            Item::Assistant { n, text } => self.turn.push((*n, text.clone())),
            Item::Call { n, id, args, .. } => self.call(*n, id, args),
            Item::Result {
                n,
                id,
                text,
                error,
                exit,
                details,
            } => {
                let code = exit.unwrap_or(i64::from(*error));
                self.exits.insert(id.clone(), code);
                let job = details.and_then(|d| str_of(d, &["jobId"]));
                match (self.pending.remove(id), job) {
                    (Some(Pending::Bash { command, .. }), Some(job)) => self.job_begins(id, *n, command, job),
                    (Some(p), _) => self.result(p, *n, text, code, *details),
                    (None, _) => {}
                }
            }
            Item::JobEnd { job, text, code } => self.job_ends(job, text, *code),
        }
    }

    fn job_begins(&mut self, call: &str, n: u64, command: String, job: &str) {
        if let Some(cmd) = probe(&command) {
            self.commands.push(format!("{cmd} -> {}(#{n})", running(job)));
        }
        self.jobs.insert(job.to_owned(), (call.to_owned(), command));
    }

    fn job_ends(&mut self, job: &str, text: &str, code: i64) {
        if let Some((call, command)) = self.jobs.remove(job) {
            self.exits.insert(call, code);
            self.commits.extend(commit(&command, text).filter(|_| code == 0));
        }
        let ended = (running(job), format!("exit {code}: {} ", last_line(text)));
        settle(&mut self.commands, std::slice::from_ref(&ended));
        self.ended.push(ended);
    }

    fn card(&mut self, path: &str, n: u64) -> &mut Card {
        let card = self.cards.entry(path.to_owned()).or_default();
        card.last = n;
        card
    }

    fn call(&mut self, n: u64, id: &str, args: &Args) {
        let pending = match args {
            Args::Read { path } => {
                self.card(path, n).read = true;
                Pending::Read(path.clone())
            }
            Args::Write { path, lines } => {
                let card = self.card(path, n);
                (card.write, card.lines) = (true, Some(*lines as u64));
                return;
            }
            Args::Edit { path, line, snippet } => {
                let card = self.card(path, n);
                (card.write, card.edit) = (true, Some((*line, snippet.clone())));
                Pending::Edit(path.clone())
            }
            Args::Bash { command } => {
                for path in read_paths(command) {
                    self.card(&path, n).read = true;
                }
                Pending::Bash {
                    n,
                    command: command.clone(),
                }
            }
            Args::Todo { list } if !list.is_empty() => {
                self.todo = Some(clip(&list.join("\n"), 2400));
                return;
            }
            Args::Todo { .. } => Pending::Todo,
            Args::Ask { question } => Pending::Ask(flat(question, 120)),
            Args::Other { .. } => return,
        };
        self.pending.insert(id.to_owned(), pending);
    }

    fn result(&mut self, p: Pending, n: u64, text: &str, exit: i64, details: Option<&Value>) {
        let error = exit != 0;
        match p {
            Pending::Read(path) if !error => {
                let lines = total_lines(details, text);
                let card = self.card(&path, n);
                card.read_n = Some(n);
                card.lines = lines.or(card.lines);
            }
            Pending::Edit(path) if !error => {
                if let Some(edit) = changed_line(details) {
                    self.card(&path, n).edit = Some(edit);
                }
            }
            Pending::Bash { n: call_n, command } => {
                for path in read_paths(&command) {
                    self.card(&path, call_n).read_n = Some(n);
                }
                if let Some(cmd) = probe(&command) {
                    self.commands
                        .push(format!("{cmd} -> exit {exit}: {} (#{n})", last_line(text)));
                }
                if exit == 0 {
                    self.commits.extend(commit(&command, text));
                }
            }
            Pending::Todo if !error && !text.trim().is_empty() => self.todo = Some(clip(text.trim(), 2400)),
            Pending::Ask(q) if !error && !unanswered(details, text) => {
                let a = answer(details, text);
                self.instructions
                    .push(format!("(Q: {q}) A: {} (#{n})", cut(&a, INSTRUCTION_ENTRY_TOKENS, n)));
            }
            _ => {}
        }
    }

    /// Ends a turn: its final assistant text's head plus the list items of the turn become one decision
    /// (port of compaction-guard `notes.ts`).
    fn close_turn(&mut self) {
        let Some((n, last)) = self.turn.last() else { return };
        let head = head_line(last);
        let mut items: Vec<String> = Vec::new();
        for (_, text) in self.turn.iter().rev() {
            items.extend(list_items(text).take(8 - items.len().min(8)));
        }
        if !head.is_empty() || !items.is_empty() {
            let mut lines = vec![format!("{head} (#{n})")];
            lines.extend(items.into_iter().map(|i| format!("- {i}")));
            self.decisions.push(lines.join("\n"));
        }
        self.turn.clear();
    }
}

/// The question of an assistant text: its last sentence, short.
fn question(text: &str) -> String {
    let t = text.trim_end();
    let start = t[..t.len() - 1].rfind(['.', '\n', '!', '?', ':']).map_or(0, |i| i + 1);
    flat(&t[start..], 120)
}

/// Whether nobody answered: the engine's `ask` only records the question, and a dialog can be closed.
fn unanswered(details: Option<&Value>, text: &str) -> bool {
    text.starts_with(ASK_RECEIPT) || details.is_some_and(|d| d.get("cancelled") == Some(&Value::Bool(true)))
}

/// The user's answer in an ask tool result.
fn answer(details: Option<&Value>, text: &str) -> String {
    let field = |key: &str, sub: &str| -> Option<String> {
        let arr = details?.get(key)?.as_array()?;
        let parts: Vec<&str> = arr
            .iter()
            .filter_map(|a| if sub.is_empty() { a.as_str() } else { str_of(a, &[sub]) })
            .collect();
        (!parts.is_empty()).then(|| parts.join("; "))
    };
    field("answers", "answer")
        .or_else(|| field("selectedOptions", ""))
        .unwrap_or_else(|| text.trim().trim_start_matches("User selected:").trim().to_owned())
}

/// Lines of a read result's file: `totalLines`, a `[Showing lines a-b of Z` or `[K more lines in file. Use
/// offset=O` marker, else the lines shown.
fn total_lines(details: Option<&Value>, text: &str) -> Option<u64> {
    if let Some(t) = details.and_then(|d| d.get("totalLines")?.as_u64()) {
        return Some(t);
    }
    let num = |s: &str| {
        s.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse::<u64>()
            .ok()
    };
    let tail = text.trim_end().rsplit('\n').next().unwrap_or("");
    if let Some(rest) = tail.strip_prefix("[Showing lines ") {
        return rest.split(" of ").nth(1).and_then(num);
    }
    if let Some((more, rest)) = tail.strip_prefix('[').and_then(|t| t.split_once(" more lines in file")) {
        let offset = rest.split("offset=").nth(1).and_then(num)?;
        return offset.saturating_sub(1).checked_add(num(more)?);
    }
    (!text.is_empty()).then_some(text.lines().count() as u64)
}

/// First changed line and its text from an edit result (`firstChangedLine`, or the first `+`/`-` line of `diff`).
fn changed_line(details: Option<&Value>) -> Option<(Option<u64>, String)> {
    let d = details?;
    let diff = str_of(d, &["diff"]).unwrap_or("");
    let line = diff
        .lines()
        .find(|l| l.starts_with(['+', '-']) && !l.starts_with("+++") && !l.starts_with("---"));
    let (num, text) = line.map_or((None, ""), |l| {
        let l = l[1..].trim_start();
        let digits = l.find(|c: char| !c.is_ascii_digit()).unwrap_or(l.len());
        (
            l[..digits].parse().ok(),
            l[digits..].strip_prefix(['|', ' ']).unwrap_or(&l[digits..]),
        )
    });
    let first = d.get("firstChangedLine").and_then(Value::as_u64).or(num)?;
    Some((Some(first), snippet(text)))
}

/// The command words of `command`'s first line, without `cd x &&`, `VAR=1` and wrapper prefixes.
fn words(segment: &str) -> Vec<&str> {
    let mut w: Vec<&str> = segment.split_whitespace().collect();
    loop {
        match w.first() {
            Some(f) if f.contains('=') || WRAPPERS.contains(f) || f.parse::<f64>().is_ok() || f.starts_with('-') => {
                w.remove(0);
            }
            _ => return w,
        }
    }
}

/// The segments of a command line split at `&&`, `||`, `;` and `|`.
fn segments(line: &str) -> impl Iterator<Item = &str> {
    line.split(['&', ';', '|']).map(str::trim).filter(|s| !s.is_empty())
}

/// Files a shell command reads with cat/sed/head/tail and friends.
fn read_paths(command: &str) -> Vec<String> {
    const NOT_PATH: [char; 16] = [
        '\'', '"', '<', '>', '$', '*', '(', ')', '[', ']', '#', ',', '=', '`', '{', '\\',
    ];
    let line = command.lines().next().unwrap_or("");
    let mut out = Vec::new();
    for s in segments(line).filter(|s| !s.contains('>')) {
        let w = words(s);
        let Some(reader) = w.first().filter(|f| READERS.contains(f)) else {
            continue;
        };
        let args = w[1..]
            .iter()
            .filter(|t| !t.starts_with('-'))
            .skip(usize::from(*reader == "sed"));
        let paths = args.filter(|t| t.contains(['/', '.']) && !t.contains(NOT_PATH) && !t.contains(".."));
        out.extend(paths.map(|t| (*t).to_owned()));
    }
    out
}

/// The display form of a probe, test, build or lookup command; `None` for other commands.
fn probe(command: &str) -> Option<String> {
    let line = command.lines().next()?;
    let mut parts: Vec<&str> = line.split("&&").map(str::trim).collect();
    while parts.len() > 1 && parts[0].starts_with("cd ") {
        parts.remove(0);
    }
    let shown = parts.join(" && ");
    let w = words(parts.first()?);
    let first = *w.first()?;
    let git_action = first == "git" && matches!(w.get(1), Some(&("add" | "commit" | "push")));
    (PROBES.contains(&first) && !git_action || line.contains(" test")).then(|| flat(&shown, 100))
}

/// The last meaningful output line (harness footers skipped).
fn last_line(text: &str) -> String {
    const FOOTERS: [&str; 5] = [
        "Wall time:",
        "Command exited with code",
        "[Some lines truncated",
        "[shaken",
        "```",
    ];
    let line = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && !is_exit_status(l) && !FOOTERS.iter().any(|f| l.starts_with(f)));
    flat(line.unwrap_or("(no output)"), 80)
}

/// `hash: subject` of a successful `git commit` (port of pi-vcc `extract/commits.ts`, simplified): git's
/// `[branch hash] subject` output line, else the `-m` message or the first line of its heredoc.
fn commit(command: &str, output: &str) -> Option<String> {
    if !command.contains("git commit") {
        return None;
    }
    let from_output = output.lines().find_map(|l| {
        let (head, subject) = l.trim().strip_prefix('[')?.split_once("] ")?;
        let hash = head.split_whitespace().last()?;
        (hash.len() >= 7 && hash.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| format!("{hash}: {}", flat(subject, 120)))
    });
    from_output.or_else(|| {
        let rest = command
            .split_once(" -m ")
            .or_else(|| command.split_once(" -am "))?
            .1
            .trim_start();
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let body = &rest[1..];
        let msg = if body.starts_with("$(cat <<") {
            body.lines().skip(1).map(str::trim).find(|l| !l.is_empty())?
        } else {
            body.split(quote).next()?.lines().next()?
        };
        Some(flat(msg, 120))
    })
}

/// The first prose of a text (list lines and code dropped), one line of at most 240 chars.
fn head_line(text: &str) -> String {
    let mut fenced = false;
    let prose: Vec<&str> = text
        .lines()
        .filter(|l| {
            let fence = l.trim_start().starts_with("```");
            fenced ^= fence;
            !fence && !fenced && list_item(l).is_none()
        })
        .collect();
    flat(&prose.join(" ").replace("**", ""), 240)
}

/// The list items (bullets, numbered steps) of a text outside code fences, at most 200 chars each.
fn list_items(text: &str) -> impl Iterator<Item = String> + '_ {
    let mut fenced = false;
    text.lines().filter_map(move |l| {
        if l.trim_start().starts_with("```") {
            fenced = !fenced;
            return None;
        }
        if fenced {
            None
        } else {
            list_item(l).map(|i| flat(&i.replace("**", ""), 200))
        }
    })
}

/// The text of a list line (`- x`, `* x`, `1. x`, `2) x`), indented at most 6 spaces.
fn list_item(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if line.len() - t.len() > 6 {
        return None;
    }
    let rest = t.strip_prefix(['-', '*', '•', '+']).or_else(|| {
        let digits = t.find(|c: char| !c.is_ascii_digit()).filter(|d| (1..=3).contains(d))?;
        t[digits..].strip_prefix(['.', ')'])
    })?;
    let item = rest.strip_prefix(' ')?.trim();
    (!item.is_empty()).then_some(item)
}

/// The ranked brief transcript (port of pi-vcc `rank.ts`, simplified): one line per user message, assistant
/// text and tool call, best first within [`BRIEF_TOKENS`], rendered oldest first.
fn brief(items: &[Item<'_>], exits: &HashMap<String, i64>) -> Vec<String> {
    let shown: Vec<(usize, &Item<'_>)> = items
        .iter()
        .enumerate()
        .filter(|(_, i)| !matches!(i, Item::Result { .. } | Item::JobEnd { .. }))
        .collect();
    let last = shown.len().saturating_sub(1).max(1);
    let mut ranked: Vec<(i64, usize, String)> = shown
        .iter()
        .enumerate()
        .filter_map(|(k, (_, item))| {
            let next_is_user = matches!(shown.get(k + 1), None | Some((_, Item::User { .. })));
            let (score, line) = brief_line(item, next_is_user, exits)?;
            Some((score + i64::try_from(k * 12 / last).unwrap_or(12), k, line))
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    let mut budget = BRIEF_TOKENS;
    let mut kept: Vec<(usize, String)> = Vec::new();
    for (_, k, line) in ranked {
        let cost = estimate_tokens(&line) + 1;
        if cost <= budget {
            budget -= cost;
            kept.push((k, line));
        }
    }
    kept.sort_by_key(|(k, _)| *k);
    kept.into_iter().map(|(_, l)| l).collect()
}

/// Score and line of one brief item.
fn brief_line(item: &Item<'_>, closes_turn: bool, exits: &HashMap<String, i64>) -> Option<(i64, String)> {
    Some(match item {
        Item::User { n, text } => (18, format!("[user] {} (#{n})", flat(text, 200))),
        Item::Assistant { n, text } => {
            let closing = if closes_turn && text.len() >= 120 { 14 } else { 0 };
            (10 + closing, format!("[assistant] {} (#{n})", flat(text, 200)))
        }
        Item::Call { n, id, name, args } => {
            let failed = exits.get(id).is_some_and(|e| *e != 0);
            let (score, arg) = match args {
                Args::Edit { path, .. } | Args::Write { path, .. } => (34, path.clone()),
                Args::Read { path } => (6, path.clone()),
                Args::Bash { command } if command.contains("test") || command.contains("build") => {
                    (26, flat(command, 100))
                }
                Args::Bash { command } => (12 - i64::from(probe(command).is_none()) * 6, flat(command, 100)),
                Args::Ask { question } => (12, flat(question, 100)),
                Args::Todo { .. } => (4, String::new()),
                Args::Other { summary } => (12, summary.clone()),
            };
            (score + i64::from(failed) * 24, format!("* {name} {arg:?} (#{n})"))
        }
        Item::Result { .. } | Item::JobEnd { .. } => return None,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::json;
    use spidair_types::{
        AssistantMessage, ContentBlock, CustomMessage, Message, ToolCall, ToolResultMessage, UserContent, UserMessage,
    };

    use super::*;
    use crate::Source;
    use crate::normalize::items;

    pub(crate) fn user(text: &str) -> Message {
        Message::User(UserMessage::new(text))
    }

    pub(crate) fn said(text: &str) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::text(text)],
            ..Default::default()
        })
    }

    pub(crate) fn call(id: &str, name: &str, args: Value) -> Message {
        let c = ContentBlock::ToolCall(ToolCall::new(id, name, args));
        Message::Assistant(AssistantMessage {
            content: vec![c],
            ..Default::default()
        })
    }

    pub(crate) fn result(id: &str, text: &str, details: Option<Value>) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            content: vec![ContentBlock::text(text)],
            details,
            ..Default::default()
        })
    }

    pub(crate) fn sources(msgs: &[Message], first: u64) -> Vec<Source<'_>> {
        msgs.iter()
            .zip(first..)
            .map(|(message, n)| Source { n: Some(n), message })
            .collect()
    }

    fn fresh(msgs: &[Message]) -> Sections {
        sections(&items(&sources(msgs, 0)))
    }

    #[test]
    fn a_long_blank_run_is_scanned_once() {
        // A pasted table or log can hold a long run of spaces or blank lines. Each character looked ahead over the rest of
        // the run, so 300 KB took minutes, with the session locked.
        let start = std::time::Instant::now();
        for blank in [" ", "\n", "\t\n", "\n- "] {
            let text = format!("Never push to main.{}Always run the tests", blank.repeat(300_000));
            assert!(is_instruction(&text));
            assert_eq!(sentences(&text).first(), Some(&"Never push to main."));
        }
        let blocks = "<system-reminder>x</system-reminder>\n".repeat(30_000);
        assert_eq!(fresh(&[user(&format!("{blocks}hello"))]).user, ["hello (#0)"]);
        let took = start.elapsed();
        assert!(took.as_secs() < 20, "{took:?}");
    }

    #[test]
    fn a_huge_number_or_subject_in_a_result_is_no_overflow() {
        let max = u64::MAX;
        let s = fresh(&[
            call("1", "read", json!({"path": "a.rs"})),
            result(
                "1",
                &format!("x\n[{max} more lines in file. Use offset={max} to continue.]"),
                None,
            ),
            call("2", "bash", json!({"command": "git commit -m x"})),
            result("2", &format!("[main 1234567] {}", "z".repeat(100_000)), None),
        ]);
        assert_eq!(s.working, ["a.rs R read#1"]);
        assert_eq!(s.commits.len(), 1);
        assert!(
            s.commits[0].starts_with("1234567: zzz") && s.commits[0].len() < 150,
            "{}",
            s.commits[0].len()
        );
    }

    #[test]
    fn working_set_cards_carry_lines_edit_and_read_ref() {
        let s = fresh(&[
            user("look"),
            call("1", "read", json!({"path": "src/a.rs"})),
            result("1", "fn a() {}\n[Showing lines 1-80 of 412. Use :81 to continue]", None),
            call("2", "edit", json!({"path": "src/a.rs", "edits": [{"newText": "x"}]})),
            result(
                "2",
                "ok",
                Some(json!({"diff": "  118 a\n+120|fn foo(x: u8) {\n", "firstChangedLine": 120})),
            ),
            call(
                "3",
                "bash",
                json!({"command": "cd /r && sed -n '1,20p' lib/b.py | head"}),
            ),
            result("3", "x", None),
            call("4", "write", json!({"path": "new.md", "content": "a\nb"})),
            call("5", "read", json!({"path": "c.rs"})),
            result("5", "x\n[10 more lines in file. Use offset=41 to continue.]", None),
            call("6", "read", json!({"path": "d.rs"})),
            result("6", "x", Some(json!({"totalLines": 7}))),
        ]);
        assert_eq!(
            s.working,
            [
                "d.rs R 7L read#11",
                "c.rs R 50L read#9",
                "new.md W 2L",
                "lib/b.py R read#6",
                r#"src/a.rs RW 412L edit@L120 "fn foo(x: u8) {" read#2"#,
            ]
        );
    }

    #[test]
    fn commands_keep_exit_code_and_last_line() {
        let s = fresh(&[
            call("1", "bash", json!({"command": "cd /x && eb cargo test -p x"})),
            result(
                "1",
                "running\ntest result: ok. 212 passed\n\nWall time: 3 seconds",
                None,
            ),
            call("2", "bash", json!({"command": "git status --short"})),
            result("2", "M a\nCommand exited with code 128", Some(json!({"exitCode": 128}))),
            call("3", "bash", json!({"command": "echo hi"})),
            result("3", "hi", None),
            call("4", "bash", json!({"command": "git commit -qm 'skip'"})),
            result("4", "", None),
        ]);
        assert_eq!(
            s.commands,
            [
                "eb cargo test -p x -> exit 0: test result: ok. 212 passed (#1)",
                "git status --short -> exit 128: M a (#3)",
            ]
        );
    }

    /// The message that hands over the result of the job `job`, as the engine writes it. It has no `#N`.
    fn job_result(job: &str, error: bool, output: &str) -> Message {
        Message::Custom(CustomMessage {
            custom_type: "job_result".into(),
            content: UserContent::Blocks(vec![
                ContentBlock::text(format!("Background job {job} (bash) done:\n")),
                ContentBlock::text(output),
            ]),
            details: Some(json!({"jobId": job, "toolCallId": "1", "toolName": "bash", "isError": error})),
            ..Default::default()
        })
    }

    fn receipt(id: &str, job: &str) -> Message {
        result(id, &format!("[background job {job}: ...]"), Some(json!({"jobId": job})))
    }

    /// Numbers the messages as the host does: the custom ones have none.
    fn with_customs(msgs: &[Message]) -> Sections {
        let mut n = 0;
        let sources: Vec<Source<'_>> = msgs
            .iter()
            .map(|message| {
                let custom = matches!(message, Message::Custom(_));
                n += u64::from(!custom);
                Source {
                    n: (!custom).then_some(n),
                    message,
                }
            })
            .collect();
        sections(&items(&sources))
    }

    #[test]
    fn a_command_in_the_background_says_how_it_ended() {
        let start = [
            call("1", "bash", json!({"command": "cargo test -p a"})),
            receipt("1", "job-1"),
            call("2", "bash", json!({"command": "cargo test -p b"})),
            receipt("2", "job-11"),
        ];
        let running = [
            "cargo test -p a -> still running as job-1 (#2)",
            "cargo test -p b -> still running as job-11 (#4)",
        ];
        let s = with_customs(&start);
        assert_eq!(s.commands, running);
        assert!(!s.commands.iter().any(|c| c.contains("exit")));
        let calls = |s: &Sections| s.brief.iter().filter(|line| line.starts_with("* bash")).count();
        assert_eq!(calls(&s), 2);

        let end = [
            job_result("job-1", true, "2 tests failed\n\nexit 101 (last command)"),
            said("One is red."),
            call("3", "job", json!({"action": "wait", "id": "job-11"})),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "3".into(),
                content: vec![ContentBlock::text("Job job-11 done"), ContentBlock::text("12 passed")],
                details: Some(json!({"jobId": "job-11", "status": "done"})),
                ..Default::default()
            }),
        ];
        let ended = [
            "cargo test -p a -> exit 101: 2 tests failed (#2)",
            "cargo test -p b -> exit 0: 12 passed (#4)",
        ];
        assert_eq!(with_customs(&[start.as_slice(), &end].concat()).commands, ended);

        // The jobs end after a compaction: the lines of its summary are settled.
        let first = crate::merge::summary(Sections::default(), s);
        let second = crate::merge::summary(crate::merge::parse(&first), with_customs(&end));
        for line in ended {
            assert!(second.contains(line), "{line}:\n{second}");
        }
        assert!(!second.contains("still running"), "{second}");
    }

    #[test]
    fn a_job_that_only_reports_or_was_cancelled_did_not_succeed() {
        let of = |status: &str, output: Option<&str>, is_error: bool| {
            let mut content = vec![ContentBlock::text(format!("Job job-1 {status}"))];
            content.extend(output.map(ContentBlock::text));
            let asked = Message::ToolResult(ToolResultMessage {
                tool_call_id: "2".into(),
                content,
                details: Some(json!({"jobId": "job-1", "status": status})),
                is_error,
                ..Default::default()
            });
            let start = [
                call("1", "bash", json!({"command": "make test"})),
                receipt("1", "job-1"),
            ];
            with_customs(&[start.as_slice(), &[call("2", "job", json!({"id": "job-1"})), asked]].concat())
        };
        let line = |status, output, is_error| of(status, output, is_error).commands.concat();
        assert_eq!(line("running", None, false), "make test -> still running as job-1 (#2)");
        assert_eq!(line("cancelled", None, false), "make test -> exit 1: (no output) (#2)");
        assert_eq!(
            line("failed", Some("no rule"), true),
            "make test -> exit 1: no rule (#2)"
        );
        assert_eq!(line("done", Some("ok"), false), "make test -> exit 0: ok (#2)");
        // Another extension's message with the same details is no result of a job.
        let mut other = job_result("job-1", false, "x");
        if let Message::Custom(m) = &mut other {
            m.custom_type = "note".into();
        }
        let start = [
            call("1", "bash", json!({"command": "make test"})),
            receipt("1", "job-1"),
            other,
        ];
        assert_eq!(
            with_customs(&start).commands,
            ["make test -> still running as job-1 (#2)"]
        );
    }

    #[test]
    fn a_failed_job_ranks_as_a_failed_call_and_a_commit_in_a_job_counts() {
        let commit = |error: bool| {
            with_customs(&[
                call("1", "bash", json!({"command": "git commit -m 'feat: slow hook'"})),
                receipt("1", "job-1"),
                job_result("job-1", error, "[main abc1234] feat: slow hook"),
            ])
        };
        assert_eq!(commit(false).commits, ["abc1234: feat: slow hook"]);
        assert_eq!(commit(true).commits, [""; 0]);
        // More calls than fit: the failed one stays, the others are the newest.
        let mut msgs = vec![
            call("1", "bash", json!({"command": "first-of-all"})),
            receipt("1", "job-1"),
            job_result("job-1", true, "no"),
        ];
        for i in 0..400 {
            msgs.push(call(
                &format!("c{i}"),
                "bash",
                json!({"command": format!("other command number {i}")}),
            ));
        }
        let brief = with_customs(&msgs).brief;
        assert!(
            brief[0].contains("first-of-all") && brief.len() < 300,
            "{} {:?}",
            brief.len(),
            brief[0]
        );
    }

    #[test]
    fn only_a_shell_fails_by_the_words_in_its_output() {
        let log = "a\nCommand exited with code 1";
        let s = fresh(&[
            call("1", "read", json!({"path": "ci.log"})),
            result("1", log, None),
            call("2", "bash", json!({"command": "make test"})),
            result("2", log, None),
        ]);
        assert_eq!(s.working, ["ci.log R 2L read#1"]);
        assert_eq!(s.commands, ["make test -> exit 1: a (#3)"]);
    }

    #[test]
    fn a_question_nobody_answered_is_no_instruction() {
        let ask = |id: &str| call(id, "ask", json!({"question": "Push now?"}));
        let receipt = format!("{ASK_RECEIPT} without waiting for an answer.");
        let mut failed = result("3", "Error: UI not available", None);
        if let Message::ToolResult(m) = &mut failed {
            m.is_error = true;
        }
        let closed = |cancelled: bool| Some(json!({"cancelled": cancelled}));
        let s = with_customs(&[
            ask("1"),
            result("1", &receipt, None),
            ask("2"),
            result("2", "closed", closed(true)),
            ask("3"),
            failed,
            ask("4"),
            result("4", "Yes", closed(false)),
            said("Shall I tag it?"),
            job_result("job-1", false, "x"),
            user("Later"),
        ]);
        assert_eq!(
            s.instructions,
            ["(Q: Push now?) A: Yes (#8)", "(Q: Shall I tag it?) A: Later (#10)"]
        );
    }

    #[test]
    fn commits_come_from_output_or_message() {
        assert_eq!(
            commit("git commit -m \"fix: a\"", "[main abc1234] fix: a\n 1 file").as_deref(),
            Some("abc1234: fix: a")
        );
        assert_eq!(
            commit("git add . && git commit -m 'feat: b\n\nbody'", "").as_deref(),
            Some("feat: b")
        );
        let heredoc = "git commit -m \"$(cat <<'EOF'\n  docs: c\n\nmore\nEOF\n)\"";
        assert_eq!(commit(heredoc, "").as_deref(), Some("docs: c"));
        assert_eq!(commit("git log", "[x abc1234] y"), None);
        assert_eq!(commit("git commit -F msg.txt", "nothing"), None);
    }

    /// An answer longer than its cap is cut to its start. A rule further on is kept, as it would be in any message.
    #[test]
    fn a_long_answer_keeps_its_rules() {
        let long = format!("{}Never push to main.", "The design is fine as it stands. ".repeat(10));
        let s = fresh(&[said("Shall I continue?"), user(&long)]);
        assert_eq!(s.instructions.len(), 2, "{:?}", s.instructions);
        assert!(s.instructions[0].starts_with("(Q: Shall I continue?) A: The design"));
        assert!(
            s.instructions[1].contains("Never push to main."),
            "{:?}",
            s.instructions
        );
        let plain = fresh(&[said("Shall I continue?"), user(&"It is fine. ".repeat(30))]);
        assert_eq!(plain.instructions.len(), 1, "{:?}", plain.instructions);
        let short = fresh(&[said("Shall I?"), user("Yes, never push to main.")]);
        assert_eq!(short.instructions.len(), 1, "{:?}", short.instructions);
    }

    #[test]
    fn questions_pair_with_answers() {
        let s = fresh(&[
            said("Done. Which model should subagents use?"),
            user("Haiku 5.5"),
            call("q", "ask_user_question", json!({"questions": [{"question": "Tint?"}]})),
            result("q", "ignored", Some(json!({"answers": [{"answer": "Faint (D)"}]}))),
            call("r", "ask", json!({"question": "Push?"})),
            result("r", "User selected: Yes", None),
        ]);
        assert_eq!(
            s.instructions,
            [
                "(Q: Which model should subagents use?) A: Haiku 5.5 (#1)",
                "(Q: Tint?) A: Faint (D) (#3)",
                "(Q: Push?) A: Yes (#5)",
            ]
        );
    }

    #[test]
    fn instructions_need_a_marker_and_long_ones_are_cut() {
        assert!(is_instruction("Never push to main"));
        assert!(is_instruction("ok. please use rg not grep"));
        assert!(!is_instruction("the rest is unknown"));
        assert!(!is_instruction("nevertheless fine"));
        assert!(!is_instruction("we should only look at it; we use it"));
        let long = format!("always {}", "word ".repeat(1000));
        let s = fresh(&[user(&long)]);
        assert!(s.instructions[0].ends_with("[cut; recall expand #0] (#0)"));
        assert!(estimate_tokens(&s.instructions[0]) <= INSTRUCTION_ENTRY_TOKENS + 12);
        let chatty = format!(
            "{} Keep the old idle clip.\n Then render it. Never spend money\n on paid APIs! {}",
            "We looked at the wings. ".repeat(20),
            "It was fine. ".repeat(20)
        );
        assert_eq!(
            fresh(&[user(&chatty)]).instructions,
            ["Keep the old idle clip. … Never spend money\n on paid APIs! [cut; recall expand #0] (#0)"]
        );
        let short = "Never push to main. Also say hi.";
        assert_eq!(fresh(&[user(short)]).instructions, [format!("{short} (#0)")]);
        assert_eq!(sentences("a. b\nC d\n- e\nf"), ["a.", "b", "C d", "- e\nf"]);
    }

    #[test]
    fn decisions_todo_and_brief() {
        let s = fresh(&[
            user("go"),
            said("Plan:\n1. first step\n```\n- not an item\n```"),
            said("**Chose** sqlite over files.\n- keeps it simple\n  * indexed"),
            call("t", "todo", json!({"op": "view"})),
            result("t", "Remaining items (1):\n  - x [pending]", None),
            user("ok"),
            call("u", "TodoWrite", json!({"todos": [{"content": "y", "status": "done"}]})),
        ]);
        assert_eq!(
            s.decisions,
            ["Chose sqlite over files. (#2)\n- keeps it simple\n- indexed\n- first step"]
        );
        assert_eq!(s.todo, ["[done] y"]);
        assert_eq!(s.brief.first().map(String::as_str), Some("[user] go (#0)"));
        assert!(s.brief.iter().any(|l| l == "* TodoWrite \"\" (#6)"));
    }

    #[test]
    fn small_helpers() {
        assert_eq!(question("Ok. Shall I?"), "Shall I?");
        assert_eq!(total_lines(None, ""), None);
        assert_eq!(total_lines(None, "a\nb"), Some(2));
        assert_eq!(
            changed_line(Some(&json!({"diff": "-17|import x"}))),
            Some((Some(17), "import x".into()))
        );
        assert_eq!(changed_line(Some(&json!({}))), None);
        assert_eq!(read_paths("cat a.txt b && tail -f /var/log/x"), ["a.txt", "/var/log/x"]);
        assert_eq!(
            read_paths("sed s/a.b//) x.rs; cat > out.md; cat origin/main..HEAD"),
            ["x.rs"]
        );
        assert_eq!(
            probe("timeout 5 kubectl get pods"),
            Some("timeout 5 kubectl get pods".into())
        );
        assert_eq!(probe("vim x"), None);
        assert_eq!(list_item("10) ten"), Some("ten"));
        assert_eq!(list_item("-nope"), None);
        let long = Card {
            read: true,
            ..Default::default()
        }
        .render(&"d/".repeat(40));
        assert!(long.starts_with('…') && long.ends_with(" R"));
    }

    fn failed(id: &str, text: &str) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            content: vec![ContentBlock::text(text)],
            is_error: true,
            ..Default::default()
        })
    }

    #[test]
    fn a_failed_read_leaves_the_working_set_as_the_call_alone_leaves_it() {
        let call_only = [call("r1", "read", json!({"path": "src/a.rs"}))];
        let failed_read = [
            call("r1", "read", json!({"path": "src/a.rs"})),
            failed("r1", "no such file"),
        ];
        assert_eq!(
            fresh(&call_only).working,
            fresh(&failed_read).working,
            "a failed read is no read"
        );
    }

    #[test]
    fn a_blank_todo_result_is_no_todo_list() {
        let blank = [call("t", "todo", json!({"todos": []})), result("t", "   ", None)];
        assert_eq!(fresh(&blank).todo, Vec::<String>::new());
        let filled = [
            call("t", "todo", json!({"todos": []})),
            result("t", "1. write tests", None),
        ];
        assert_ne!(fresh(&filled).todo, Vec::<String>::new());
    }

    #[test]
    fn a_cut_entry_keeps_forty_tokens_then_names_the_message() {
        let long = "x".repeat(400);
        assert_eq!(
            cut(&long, 40, 3),
            format!("{} [cut; recall expand #3]", clip(&long, 160))
        );
        assert_eq!(cut("short", 40, 3), "short");
    }

    #[test]
    fn a_turn_keeps_its_head_and_at_most_eight_list_items() {
        use std::fmt::Write as _;

        let mut items = String::new();
        for i in 1..=10 {
            writeln!(items, "- item {i}").unwrap();
        }
        let msgs = [said(&format!("Plan\n{items}")), user("ok")];
        let decisions = fresh(&msgs).decisions;
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0].lines().count(), 9, "the head, then eight items");
    }
    #[test]
    fn a_multibyte_char_before_a_line_break_splits_the_sentences_at_the_char_boundary() {
        assert_eq!(sentences("aé\nB"), ["aé", "B"]);
    }

    #[test]
    fn a_long_rule_sentence_is_clipped_to_one_rule_clause() {
        let text = format!("Never {}", "word ".repeat(60));
        assert_eq!(
            rule_text(&text, 7),
            format!("{} [cut; recall expand #7]", clip(text.trim(), RULE_CLAUSE_TOKENS * 4))
        );
    }

    #[test]
    fn a_path_of_sixty_chars_is_shown_whole_and_a_longer_one_keeps_its_last_fifty_nine() {
        let sixty = format!("d/{}", "x".repeat(58));
        assert_eq!(
            Card {
                read: true,
                ..Default::default()
            }
            .render(&sixty),
            format!("{sixty} R")
        );
        let sixty_one = format!("d/{}", "x".repeat(59));
        assert_eq!(
            Card {
                read: true,
                ..Default::default()
            }
            .render(&sixty_one),
            format!("…{} R", "x".repeat(59))
        );
    }

    #[test]
    fn an_edit_without_a_line_is_shown_only_with_a_snippet() {
        let card = |snippet: &str| Card {
            read: true,
            edit: Some((None, snippet.to_owned())),
            ..Default::default()
        };
        assert_eq!(card("").render("a"), "a R");
        assert_eq!(card("x").render("a"), r#"a R edit "x""#);
    }

    #[test]
    fn a_message_after_a_statement_is_not_an_answer() {
        assert_eq!(
            fresh(&[said("Done."), user("Never push to main")]).instructions,
            ["Never push to main (#1)"]
        );
    }

    #[test]
    fn a_failed_edit_does_not_change_the_working_set() {
        let failed_edit = Message::ToolResult(ToolResultMessage {
            tool_call_id: "2".into(),
            content: vec![ContentBlock::text("boom")],
            details: Some(json!({"firstChangedLine": 9})),
            is_error: true,
            ..Default::default()
        });
        let s = fresh(&[
            call("2", "edit", json!({"path": "src/a.rs", "edits": [{"newText": "x"}]})),
            failed_edit,
        ]);
        assert_eq!(s.working, [r#"src/a.rs W edit "x""#]);
    }

    #[test]
    fn a_failed_commit_is_no_commit() {
        let s = fresh(&[
            call("c", "bash", json!({"command": "git commit -m \"fix: y\""})),
            failed("c", "[main abc1234] fix: y"),
        ]);
        assert_eq!(s.commits, Vec::<String>::new());
    }

    #[test]
    fn a_turn_keeps_eight_list_items_from_its_last_text_first() {
        let a = "A\n- a1\n- a2\n- a3\n- a4\n- a5";
        let b = format!(
            "B\n{}",
            (1..=10).map(|i| format!("- b{i}")).collect::<Vec<_>>().join("\n")
        );
        let decisions = fresh(&[said(a), said(&b)]).decisions;
        let expected = format!(
            "B (#1)\n{}",
            (1..=8).map(|i| format!("- b{i}")).collect::<Vec<_>>().join("\n")
        );
        assert_eq!(decisions, [expected]);
    }

    #[test]
    fn a_turn_with_a_head_and_no_items_or_only_items_is_a_decision() {
        assert_eq!(fresh(&[said("Done.")]).decisions, ["Done. (#0)"]);
        let items_only = fresh(&[said("- only item")]).decisions;
        assert_eq!(items_only.len(), 1);
        assert!(items_only[0].ends_with("- only item"), "{items_only:?}");
    }

    #[test]
    fn a_cd_before_a_test_command_is_kept_in_the_probe_line() {
        assert_eq!(probe("cd /r"), None);
        assert_eq!(probe("cd a && cd b test"), Some("cd b test".into()));
    }

    #[test]
    fn a_hash_needs_seven_hex_digits_to_be_a_commit_hash() {
        assert_eq!(
            commit("git commit -m \"fix: y\"", "[main abc123] other").as_deref(),
            Some("fix: y")
        );
        assert_eq!(
            commit("git commit -m \"fix: y\"", "[main abc1234] other").as_deref(),
            Some("abc1234: other")
        );
    }

    #[test]
    fn a_fenced_block_in_the_middle_of_a_head_is_skipped_and_the_text_after_it_is_kept() {
        assert_eq!(head_line("Intro\n```\ncode\n```\nAfter"), "Intro After");
    }

    #[test]
    fn a_list_item_is_indented_at_most_six_spaces() {
        assert_eq!(list_item("      - x"), Some("x"));
        assert_eq!(list_item("       - x"), None);
    }

    /// The `#N` refs of brief lines.
    fn brief_refs(brief: &[String]) -> Vec<u64> {
        let reference = |l: &String| l.rsplit_once("(#")?.1.strip_suffix(')')?.parse().ok();
        brief.iter().filter_map(reference).collect()
    }

    /// A text that makes the brief line of message `#n` exactly `width` characters after a `prefix`.
    fn brief_text(prefix: &str, n: u64, width: usize) -> String {
        "x".repeat(width - prefix.len() - format!(" (#{n})").len())
    }

    #[test]
    fn the_brief_keeps_the_newest_lines_that_fit_a_thousand_tokens_newlines_included() {
        // 100 characters are 25 tokens, 26 with the newline: 38 lines fit in 1,000 tokens and a 39th does not.
        let msgs: Vec<Message> = (0..50).map(|n| user(&brief_text("[user] ", n, 100))).collect();
        assert_eq!(brief_refs(&fresh(&msgs).brief), (12..50).collect::<Vec<_>>());
    }

    /// One old request, then `replies` assistant messages whose brief lines are 200 characters (19 lines fit).
    fn request_then_narration(replies: u64) -> Vec<u64> {
        let mut msgs = vec![user(&brief_text("[user] ", 0, 200))];
        msgs.extend((1..=replies).map(|n| said(&brief_text("[assistant] ", n, 200))));
        brief_refs(&fresh(&msgs).brief)
    }

    #[test]
    fn an_old_request_outlives_older_narration_but_not_a_long_run_of_newer_narration() {
        let kept: Vec<u64> = std::iter::once(0).chain(31..=48).collect();
        assert_eq!(request_then_narration(48), kept);
        assert_eq!(request_then_narration(60), (42..=60).collect::<Vec<_>>());
    }

    /// Where the brief ranks `item` before recency is added.
    fn rank(item: &Item<'_>, closes_turn: bool, failed: bool) -> i64 {
        let exits = HashMap::from([("c".to_owned(), i64::from(failed))]);
        brief_line(item, closes_turn, &exits).unwrap().0
    }

    fn a_call(args: Args) -> Item<'static> {
        Item::Call {
            n: 0,
            id: "c".into(),
            name: "tool".into(),
            args,
        }
    }

    #[test]
    fn the_brief_ranks_answers_edits_builds_and_failures_above_the_request_and_noise_below() {
        let request = Item::User {
            n: 0,
            text: "do it".into(),
        };
        let reply = |len: usize| Item::Assistant {
            n: 0,
            text: "x".repeat(len),
        };
        let bash = |command: &str| {
            a_call(Args::Bash {
                command: command.into(),
            })
        };
        let read = a_call(Args::Read { path: "a.rs".into() });
        let write = a_call(Args::Write {
            path: "a.rs".into(),
            lines: 1,
        });
        let user = rank(&request, false, false);

        assert!(rank(&reply(120), true, false) > user, "the answer that closes a turn");
        assert!(rank(&reply(119), true, false) < user, "too short to be an answer");
        assert!(rank(&reply(500), false, false) < user, "narration before more work");
        assert!(rank(&reply(500), false, false) > rank(&read, false, false));

        assert!(rank(&write, false, false) > user);
        assert!(rank(&read, false, false) < user);
        assert!(rank(&read, false, true) > user, "a failed call");

        assert!(rank(&bash("cargo test"), false, false) > user);
        assert!(rank(&bash("npm run build"), false, false) > user);
        assert!(rank(&bash("git status"), false, false) < user);
        assert!(rank(&bash("git status"), false, false) > rank(&bash("vim x"), false, false));
        assert!(rank(&bash("git status"), false, false) > rank(&read, false, false));
    }
}
