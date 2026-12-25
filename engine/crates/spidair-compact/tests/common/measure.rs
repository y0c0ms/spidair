//! Text measures applied the same way to our summaries and to pi-vcc's (VCC-COMPACTION.md, section 2).
//!
//! Everything is measured by content: content-word overlap, path and command mentions, section headings. Exact
//! summary formats only matter for the working-set card and the decision count, which look for a section by its
//! title in either `[Title]` or markdown `# Title` form.

use std::collections::HashSet;
use std::sync::LazyLock;

/// Overlap a retained item needs (strict / loose), as in the study.
pub(crate) const STRICT: f64 = 0.6;
pub(crate) const LOOSE: f64 = 0.4;

const STOPWORDS: &str = "about above after again all also and any are because been before being below between both \
    but can could did does doing down during each few for from further had has have having her here hers him his \
    how into its itself just let more most myself nor not now off once only other our ours out over own same she \
    should some such than that the their them then there these they this those through too under until very was \
    were what when where which while who whom why will with would you your yours yourself yes okay please";
static STOP: LazyLock<HashSet<&str>> = LazyLock::new(|| STOPWORDS.split_whitespace().collect());

/// Imperative markers of a standing instruction (the study's list).
const MARKERS: [&str; 12] = [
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

/// Lookup commands (first word, optional allowed second words).
const LOOKUPS: [(&str, &[&str]); 15] = [
    ("git", &["status", "log", "diff", "show", "branch", "remote", "stash"]),
    ("ls", &[]),
    ("grep", &[]),
    ("rg", &[]),
    ("find", &[]),
    ("fd", &[]),
    ("tree", &[]),
    ("kubectl", &["get", "describe", "logs", "top"]),
    ("docker", &["ps", "images", "logs", "inspect"]),
    ("ps", &[]),
    ("pgrep", &[]),
    ("which", &[]),
    ("du", &[]),
    ("df", &[]),
    ("gh", &["pr", "issue", "run", "api"]),
];

/// Lowercase content words (3+ chars, letters/digits/`_`, no stopwords), in order.
pub(crate) fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| w.chars().count() >= 3 && w.chars().count() <= 40)
        .map(str::to_lowercase)
        .filter(|w| !STOP.contains(w.as_str()))
}

/// The content words of `text` as a set.
pub(crate) fn word_set(text: &str) -> HashSet<String> {
    words(text).collect()
}

/// Share of `item`'s content words found in `summary` (`None` when `item` has none).
#[expect(clippy::cast_precision_loss, reason = "word counts are small")]
pub(crate) fn overlap(item: &str, summary: &HashSet<String>) -> Option<f64> {
    let own = word_set(item);
    let hit = own.iter().filter(|w| summary.contains(*w)).count();
    (!own.is_empty()).then(|| hit as f64 / own.len() as f64)
}

/// True when a user message carries an imperative marker.
pub(crate) fn is_instruction(text: &str) -> bool {
    let lower = text.to_lowercase();
    MARKERS.iter().any(|m| {
        lower.match_indices(m).any(|(i, _)| {
            let before = lower[..i].chars().next_back();
            let after = lower[i + m.len()..].chars().next();
            !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
        })
    })
}

/// Verbs that open a directive ("Use rg, not grep", "Commit the fix"). Nouns that are also verbs (test, build,
/// lint, report, change, open, call, sort) are left out: they open descriptive messages as often.
const IMPERATIVE_VERBS: &[&str] = &[
    "add",
    "allow",
    "answer",
    "apply",
    "ask",
    "assume",
    "avoid",
    "be",
    "begin",
    "bring",
    "check",
    "choose",
    "clean",
    "commit",
    "compare",
    "compile",
    "confirm",
    "consider",
    "continue",
    "create",
    "debug",
    "delete",
    "deploy",
    "describe",
    "disable",
    "document",
    "download",
    "drop",
    "enable",
    "ensure",
    "exclude",
    "explain",
    "explore",
    "fetch",
    "find",
    "finish",
    "fix",
    "focus",
    "follow",
    "forget",
    "format",
    "get",
    "give",
    "go",
    "grep",
    "hold",
    "ignore",
    "implement",
    "include",
    "install",
    "investigate",
    "keep",
    "leave",
    "list",
    "look",
    "make",
    "mark",
    "mention",
    "merge",
    "move",
    "paste",
    "pause",
    "pick",
    "proceed",
    "pull",
    "push",
    "put",
    "read",
    "rebase",
    "rebuild",
    "redo",
    "refactor",
    "remember",
    "refresh",
    "remove",
    "rename",
    "replace",
    "reply",
    "reset",
    "restart",
    "retry",
    "revert",
    "review",
    "rerun",
    "rewrite",
    "run",
    "save",
    "say",
    "search",
    "see",
    "select",
    "send",
    "set",
    "show",
    "skip",
    "split",
    "start",
    "stay",
    "stop",
    "summarize",
    "summarise",
    "switch",
    "sync",
    "tell",
    "think",
    "track",
    "try",
    "turn",
    "undo",
    "update",
    "upload",
    "use",
    "verify",
    "wait",
    "watch",
    "write",
];

/// Words that may open a sentence before its real opener: "please", "ok, ...", "and ...", "let's ...", and the
/// `[TRANSCRIBED]` tag of voice input.
const LEAD_INS: &[&str] = &[
    "please",
    "also",
    "ok",
    "okay",
    "and",
    "so",
    "then",
    "just",
    "now",
    "but",
    "hey",
    "yes",
    "no",
    ",",
    "well",
    "transcribed",
    "let's",
    "lets",
];

/// Request openers that may precede an imperative ("can you check", "could we fix").
const REQUEST_LEADS: &[&[&str]] = &[
    &["can", "you"],
    &["could", "you"],
    &["will", "you"],
    &["would", "you"],
    &["can", "we"],
    &["could", "we"],
];

/// Words after which an opener (always, never, must, don't, ...) is an instruction to the agent. Any other word
/// before it ("they don't", "it never", "I prefer") makes it descriptive.
const INSTRUCTION_BEFORE: &[&str] = &[
    "please", "just", "you", "to", "and", "but", "so", "or", "then", "also", "should", "always", "never", "must", "ok",
    "okay", ",",
];

/// Subject-verb phrases that address the agent directly.
const PHRASES: &[&[&str]] = &[
    &["you", "should"],
    &["you", "need", "to"],
    &["you", "have", "to"],
    &["you", "ought", "to"],
    &["you're", "supposed", "to"],
    &["you", "are", "supposed", "to"],
    &["we", "should"],
    &["we", "need", "to"],
    &["we", "have", "to"],
    &["i", "want", "you", "to"],
    &["i", "need", "you", "to"],
    &["i'd", "like", "you", "to"],
    &["i", "expect", "you", "to"],
];

/// True when a user message is a directive to the agent, not only a message that contains a marker word.
///
/// The message is split into sentences at `.` `!` `?` `;` and at newlines. Voice-transcribed text (`[TRANSCRIBED]`)
/// is hard-wrapped at the line width of the input, so there only a bullet line starts a sentence. A sentence is a
/// directive when either:
/// (a) it starts, after lead-ins (please, also, ok, and, so, just, `,`, `[TRANSCRIBED]`, let's, ...), with an
///     imperative verb (`IMPERATIVE_VERBS`), or has a request opener (can you, could we, ...) before one; or
/// (b) it has an opener (always, never, must, prefer, avoid, don't, do not, make sure, from now on, only use) right
///     at its start or right after a word in `INSTRUCTION_BEFORE`; or
/// (c) it has a PHRASES subject-verb phrase ("you should", "we need to", "I want you to").
/// So "they don't mount on top of the dino", "it never fails" and "I don't know" are not directives, while
/// "please don't change the tests", "Always use rg", "dont forget the logs" and "can you check it" are.
pub(crate) fn is_directive(text: &str) -> bool {
    let lower = text.to_lowercase().replace('\u{2019}', "'");
    let wrapped = lower.contains("[transcribed]");
    let mut joined = String::with_capacity(lower.len());
    for line in lower.lines() {
        joined.push_str(if is_bullet(line) || !wrapped { "\n" } else { " " });
        joined.push_str(line);
    }
    joined.split(['.', '!', '?', ';', '\n']).any(sentence_is_directive)
}

fn is_bullet(line: &str) -> bool {
    let l = line.trim_start();
    l.starts_with(['-', '*', '\u{2022}'])
        || l.split_once(['.', ')'])
            .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// The words of a sentence in order. A comma is a word of its own; apostrophes and hyphens stay inside a word, so a
/// bullet's leading `-` is not one.
fn sentence_words(sentence: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in sentence.char_indices() {
        if c.is_alphanumeric() || c == '\'' || c == '_' || (c == '-' && start.is_some()) {
            start.get_or_insert(i);
        } else {
            out.extend(start.take().map(|a| &sentence[a..i]));
            if c == ',' {
                out.push(&sentence[i..=i]);
            }
        }
    }
    out.extend(start.map(|a| &sentence[a..]));
    out
}

fn sentence_is_directive(sentence: &str) -> bool {
    let t = sentence_words(sentence);
    let imperative = |at: usize| {
        t.get(skip_lead_ins(&t, at))
            .is_some_and(|w| IMPERATIVE_VERBS.contains(w))
    };
    if imperative(0) {
        return true;
    }
    let request = |lead: &&[&str]| (0..t.len()).any(|i| t[i..].starts_with(lead) && imperative(i + lead.len()));
    if REQUEST_LEADS.iter().any(request) {
        return true;
    }
    if PHRASES.iter().any(|p| t.windows(p.len()).any(|w| w == *p)) {
        return true;
    }
    let start = skip_lead_ins(&t, 0);
    (start..t.len()).any(|i| opens_directive(&t, i) && (i == start || INSTRUCTION_BEFORE.contains(&t[i - 1])))
}

/// The index of the first word after the lead-ins at `at`.
fn skip_lead_ins(t: &[&str], mut at: usize) -> usize {
    while t.get(at).is_some_and(|w| LEAD_INS.contains(w)) {
        at += 1;
    }
    at
}

/// True when the words from `i` open a directive ("don't", "do not", "make sure", ...).
fn opens_directive(t: &[&str], i: usize) -> bool {
    let at = |k: usize| t.get(i + k).copied().unwrap_or("");
    match at(0) {
        "always" | "must" | "prefer" | "avoid" | "don't" | "dont" => true,
        "never" => at(1) != "mind",
        "do" => at(1) == "not",
        "make" => at(1) == "sure",
        "from" => at(1) == "now" && at(2) == "on",
        "only" => at(1) == "use",
        _ => false,
    }
}

/// `path` relative to `cwd`, without `./`, a trailing `/` or a `:12-40` range.
pub(crate) fn norm_path(path: &str, cwd: &str) -> String {
    let p = path.trim();
    let p = match p.rsplit_once(':') {
        Some((a, r)) if !r.is_empty() && r.chars().all(|c| c.is_ascii_digit() || c == '-') => a,
        _ => p,
    };
    let cwd = cwd.trim_end_matches('/');
    let p = p
        .strip_prefix(cwd)
        .filter(|r| !cwd.is_empty() && r.starts_with('/'))
        .map_or(p, |r| &r[1..]);
    p.trim_start_matches("./").trim_end_matches('/').to_owned()
}

/// The name a summary must contain for `path` to count as named: its last two components (or the file name).
pub(crate) fn path_key(path: &str) -> &str {
    let mut cuts = path.rmatch_indices('/').map(|(i, _)| i);
    match (cuts.next(), cuts.next()) {
        (Some(_), Some(i)) => &path[i + 1..],
        _ => path,
    }
}

/// The first line of a command without leading `cd X &&` / `cd X;` parts and `VAR=value` / `env` prefixes, digits
/// as `0`, spaces collapsed.
pub(crate) fn norm_command(command: &str) -> String {
    let line = command.lines().next().unwrap_or("").trim();
    let mut rest = line;
    while let Some(r) = rest.strip_prefix("cd ") {
        let next = r.find("&&").map(|i| i + 2).or_else(|| r.find(';').map(|i| i + 1));
        let Some(at) = next else { break };
        rest = r[at..].trim_start();
    }
    let mut parts: Vec<&str> = rest.split_whitespace().collect();
    while parts.first().is_some_and(|w| is_assignment(w) || *w == "env") {
        parts.remove(0);
    }
    digits_to_zero(&parts.join(" "))
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(k, _)| {
        !k.is_empty()
            && k.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    })
}

/// Runs of digits as one `0`, whitespace collapsed.
pub(crate) fn digits_to_zero(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = ' ';
    for c in text.chars() {
        let c = if c.is_ascii_digit() { '0' } else { c };
        let c = if c.is_whitespace() { ' ' } else { c };
        if !(c == last && (c == '0' || c == ' ')) {
            out.push(c);
        }
        last = c;
    }
    out
}

/// The key under which a lookup command (git status/log, ls, grep, kubectl get, ...) counts as run again: the
/// first three words of its normalised form (command, subcommand, first argument). `None` for other commands.
pub(crate) fn lookup_key(normalised: &str) -> Option<String> {
    let w: Vec<&str> = normalised.split_whitespace().take(3).collect();
    let (first, second) = (*w.first()?, w.get(1));
    let lookup = LOOKUPS
        .iter()
        .any(|(cmd, subs)| *cmd == first && (subs.is_empty() || second.is_some_and(|s| subs.contains(s))));
    lookup.then(|| w.join(" "))
}

/// A summary prepared for the measures.
pub(crate) struct Summary<'a> {
    pub(crate) text: &'a str,
    pub(crate) words: HashSet<String>,
    /// Lowercased text with digits as `0` and collapsed whitespace, one entry per line.
    lines: Vec<String>,
}

impl<'a> Summary<'a> {
    pub(crate) fn new(text: &'a str) -> Self {
        Self {
            text,
            words: word_set(text),
            lines: text.lines().map(digits_to_zero).collect(),
        }
    }

    /// Retained at the strict and loose threshold (`None` when the item has no content words).
    pub(crate) fn retains(&self, item: &str) -> Option<(bool, bool)> {
        overlap(item, &self.words).map(|o| (o >= STRICT, o >= LOOSE))
    }

    /// True when the summary names `path` (see [`path_key`]).
    pub(crate) fn names(&self, path: &str) -> bool {
        self.text.contains(path_key(path))
    }

    /// True when a line of the `Working Set` section names `path`.
    pub(crate) fn has_card(&self, path: &str) -> bool {
        section(self.text, "working set").any(|l| l.contains(path_key(path)))
    }

    /// (mentioned, mentioned on a line that also shows a result) for a normalised command.
    pub(crate) fn command(&self, normalised: &str) -> (bool, bool) {
        let mut hits = self.lines.iter().filter(|l| l.contains(normalised)).peekable();
        let named = hits.peek().is_some();
        (
            named,
            hits.any(|l| l.contains("->") || l.contains('→') || l.contains("exit")),
        )
    }

    /// `- ` lines of sections whose title contains "decision".
    pub(crate) fn decisions(&self) -> usize {
        section(self.text, "decision")
            .filter(|l| l.trim_start().starts_with(['-', '*']))
            .count()
    }
}

/// The title of a `[Title]` or `# Title` heading line, lowercased.
pub(crate) fn heading(line: &str) -> Option<String> {
    let t = line.trim_end();
    if let Some(inner) = t.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        return inner
            .starts_with(|c: char| c.is_ascii_uppercase())
            .then(|| inner.to_lowercase());
    }
    let hashes = t.chars().take_while(|c| *c == '#').count();
    ((1..=4).contains(&hashes) && t[hashes..].starts_with(' ')).then(|| t[hashes..].trim().to_lowercase())
}

/// Lines of every section whose title contains `title` (lowercase), headings excluded.
pub(crate) fn section<'t>(text: &'t str, title: &'t str) -> impl Iterator<Item = &'t str> + 't {
    let mut inside = false;
    text.lines().filter(move |l| {
        if let Some(h) = heading(l) {
            inside = h.contains(title);
            return false;
        }
        if l.trim() == "---" {
            inside = false;
        }
        inside
    })
}

/// Markdown headings of a model-written summary (titles, lowercased).
pub(crate) fn markdown_headings(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| l.starts_with('#'))
        .filter_map(heading)
        .collect()
}

/// Content lines of the constraint sections of a model-written summary.
pub(crate) fn constraint_lines(text: &str) -> Vec<String> {
    let mut inside = false;
    let mut out = Vec::new();
    for l in text.lines() {
        if l.starts_with('#') {
            inside = heading(l).is_some_and(|h| h.contains("constraint"));
        } else if inside && word_set(l).len() >= 2 {
            out.push(l.trim().to_owned());
        }
    }
    out
}

/// True when a heading title survives in `summary` (as any heading or line naming it).
pub(crate) fn carries_heading(summary: &str, title: &str) -> bool {
    summary
        .lines()
        .any(|l| heading(l).is_some_and(|h| h == title) || l.trim().to_lowercase().trim_matches('#').trim() == title)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_directive_tells_instructions_from_descriptive_dont() {
        for directive in [
            "Always use rg, not grep.",
            "please don't change the tests",
            "dont forget to push the logs",
            "Commit the fix and push.",
            "make sure the harness is updated",
            "you must pass --force",
            "we need to fix that so the queue doesn't stall",
            "can you check those transcripts",
            "[TRANSCRIBED] Don't forget to document it.",
            "lets try again",
        ] {
            assert!(is_directive(directive), "{directive}");
        }
        for descriptive in [
            "they don't mount on top of the dino",
            "it never fails on the second run",
            "I don't know why it does that",
            "that doesn't work",
            "the bare skeletons dont show",
            "when i do /resume i dont see it",
        ] {
            assert!(!is_directive(descriptive), "{descriptive}");
        }
    }

    #[test]
    fn is_directive_reads_bullets_and_wrapped_transcripts() {
        assert!(is_directive("Notes:\n- use the cache\n"));
        assert!(!is_directive("[TRANSCRIBED] I only see\n a horrible clip"));
    }
}
