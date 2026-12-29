//! Closed-set answers by voice (design 10.2 and 10.3): which phrases allow and deny each kind of question, and how one
//! utterance is judged against them. An utterance that is not an exact phrase of the set is never an answer: it is a
//! re-ask, which names what was heard when it is within edit distance 2 of a phrase (VM-75).

use crate::speech::{self, Cutter};

/// The destructive guard classes that have a class phrase (design 10.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destructive {
    /// `rm.*`, `find.*`, `shred.*` (a folder or files): "confirm delete".
    Delete,
    /// `rm.recursive-force-root-or-home` (home or root): "confirm delete everything".
    DeleteEverything,
    /// `git.reset-hard`, `git.clean*`: "confirm reset".
    Reset,
    /// `git.push*` with force (or mirror): "confirm force push".
    ForcePush,
    /// Other `git.*` destructive rules: "confirm git".
    Git,
    /// `xargs.*`, `parallel.*`, `dd.*`, `mkfs.*`, `redirect.*`: "confirm command".
    Command,
}

impl Destructive {
    /// The phrase the user says to allow a question of this class.
    #[must_use]
    pub fn phrase(self) -> &'static str {
        match self {
            Self::Delete => "confirm delete",
            Self::DeleteEverything => "confirm delete everything",
            Self::Reset => "confirm reset",
            Self::ForcePush => "confirm force push",
            Self::Git => "confirm git",
            Self::Command => "confirm command",
        }
    }
}

/// The destructive class of a guard rule id, `None` for a rule that is not destructive. Every rule of a destructive
/// family has a class, so a destructive question never falls back to the approval phrases.
#[must_use]
pub fn destructive_class(rule: &str) -> Option<Destructive> {
    if ["rm.recursive-force-root-or-home", "rm.remote-home-root-or-system"].contains(&rule) {
        Some(Destructive::DeleteEverything)
    } else if ["rm.", "find.", "shred."].iter().any(|p| rule.starts_with(p)) {
        Some(Destructive::Delete)
    } else if rule == "git.reset-hard" || rule.starts_with("git.clean") {
        Some(Destructive::Reset)
    } else if rule.starts_with("git.push") && (rule.contains("force") || rule.contains("mirror")) {
        Some(Destructive::ForcePush)
    } else if rule.starts_with("git.") {
        Some(Destructive::Git)
    } else if ["xargs.", "parallel.", "dd.", "mkfs.", "redirect."]
        .iter()
        .any(|p| rule.starts_with(p))
    {
        Some(Destructive::Command)
    } else {
        None
    }
}

/// Which closed set a question uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// A non-destructive approval; `session` is true where the screen offers "allow for this session".
    Approval {
        /// Whether "allow for this session" is offered and accepted.
        session: bool,
    },
    /// A destructive guard question of this class.
    Destructive(Destructive),
    /// The secret rule's third try: "allow once" or "no", no session grant (VM-80).
    SecretThirdTry,
    /// The thinking-level question (switch now, compact then switch, keep the level) (VM-81).
    Thinking,
    /// The cache-bust question (go ahead, compact first, not yet) (VM-81, F18).
    Bust,
}

/// The question a rule id is asked under: a secret rule's third try, a destructive class, or `None` for anything else
/// (the approval questions). A dotted id that no enumerated family knows is a guard rule this build does not classify:
/// it is asked as a destructive command (its class phrase only, VM-74), never as an approval (`yes` never allows it).
#[must_use]
pub fn ask_for_rule(rule: &str) -> Option<Ask> {
    if rule.starts_with("secret.") {
        Some(Ask::SecretThirdTry)
    } else if let Some(class) = destructive_class(rule) {
        Some(Ask::Destructive(class))
    } else if rule.contains('.') {
        Some(Ask::Destructive(Destructive::Command))
    } else {
        None
    }
}

/// What an accepted phrase picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// Allow this call once.
    Once,
    /// Allow this call and its key for the session.
    Session,
    /// Thinking: switch the level now.
    SwitchNow,
    /// Thinking: compact, then switch the level.
    CompactThenSwitch,
    /// Thinking: keep the level.
    KeepLevel,
    /// Bust: go ahead with the change.
    GoAhead,
    /// Bust: compact first, then the change.
    CompactFirst,
    /// Bust: not yet.
    NotYet,
}

/// The closed set of one question: the exact phrases that allow (with what they pick), the exact phrases that deny,
/// and the phrases the question names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedSet {
    /// The exact allow phrases (normalised) and their picks.
    pub allow: Vec<(&'static str, Pick)>,
    /// The exact deny phrases (normalised).
    pub deny: Vec<&'static str>,
    /// The phrases the question names when it is read (and in a re-ask).
    pub say: Vec<&'static str>,
}

/// The set of a question (design 10.2).
#[must_use]
pub fn set_for(ask: Ask) -> ClosedSet {
    match ask {
        Ask::Approval { session } => {
            let mut allow = vec![("yes", Pick::Once), ("allow", Pick::Once), ("allow once", Pick::Once)];
            let mut say = vec!["yes", "allow once"];
            if session {
                allow.push(("allow for this session", Pick::Session));
                say.push("allow for this session");
            }
            ClosedSet {
                allow,
                deny: vec!["no", "deny", "dont", "stop", "cancel", "cancel that"],
                say,
            }
        }
        Ask::Destructive(class) => ClosedSet {
            allow: vec![(class.phrase(), Pick::Once)],
            deny: vec!["no", "deny", "stop", "cancel", "cancel that"],
            say: vec![class.phrase()],
        },
        Ask::SecretThirdTry => ClosedSet {
            allow: vec![("allow once", Pick::Once)],
            deny: vec!["no", "deny", "stop", "cancel"],
            say: vec!["allow once"],
        },
        Ask::Thinking => ClosedSet {
            allow: vec![
                ("switch now", Pick::SwitchNow),
                ("compact then switch", Pick::CompactThenSwitch),
                ("keep the level", Pick::KeepLevel),
            ],
            deny: vec!["keep", "no"],
            say: vec!["switch now", "compact then switch", "keep the level"],
        },
        Ask::Bust => ClosedSet {
            allow: vec![
                ("go ahead", Pick::GoAhead),
                ("compact first", Pick::CompactFirst),
                ("not yet", Pick::NotYet),
            ],
            deny: vec!["no", "keep"],
            say: vec!["go ahead", "compact first", "not yet"],
        },
    }
}

/// The result of judging one utterance against a closed set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing to judge (empty, punctuation only): not counted as an answer.
    Ignored,
    /// An exact allow phrase.
    Allow(Pick),
    /// An exact deny phrase.
    Deny,
    /// Not an answer. `heard` is the utterance (trimmed) when it is within edit distance 2 of a phrase of the set.
    ReAsk {
        /// The utterance, when it is a near miss.
        heard: Option<String>,
    },
}

/// Whether an utterance holds a character the STT should not have produced (a replacement character, a control
/// character, a symbol). Such an utterance is a re-ask, never an answer.
fn is_garbled(text: &str) -> bool {
    text.chars().any(|c| {
        c == '\u{FFFD}'
            || (c.is_control() && !c.is_whitespace())
            || !(c.is_alphanumeric() || c.is_whitespace() || c.is_ascii_punctuation() || c == '’' || c == '…')
    })
}

/// The normalised form of an utterance: lower case, apostrophes dropped (so "don't" is "dont"), every other
/// non-letter and non-digit a space, spaces collapsed.
#[must_use]
pub fn normalise(utterance: &str) -> String {
    let mut out = String::with_capacity(utterance.len());
    for c in utterance.chars() {
        if c == '\'' || c == '’' {
            continue;
        }
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else {
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The Levenshtein distance between two strings, in characters.
#[must_use]
pub fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.chars().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// A re-ask (not an answer): names the utterance when it is within edit distance 2 of a phrase of the set.
fn reask(set: &ClosedSet, utterance: &str, normal: &str) -> Verdict {
    let near = set
        .allow
        .iter()
        .map(|(phrase, _)| *phrase)
        .chain(set.deny.iter().copied())
        .any(|phrase| edit_distance(normal, phrase) <= 2);
    Verdict::ReAsk {
        heard: near.then(|| utterance.trim().to_owned()),
    }
}

/// Judges an utterance against a closed set (design 10.3): an exact phrase answers, anything else is a re-ask (VM-73,
/// VM-74, VM-75, VM-76). A garbled utterance is a re-ask; an empty one is nothing to judge.
#[must_use]
pub fn judge(set: &ClosedSet, utterance: &str) -> Verdict {
    if is_garbled(utterance) {
        return Verdict::ReAsk { heard: None };
    }
    let normal = normalise(utterance);
    if normal.is_empty() {
        return Verdict::Ignored;
    }
    if set.deny.contains(&normal.as_str()) {
        return Verdict::Deny;
    }
    if let Some((_, pick)) = set.allow.iter().find(|(phrase, _)| *phrase == normal) {
        return Verdict::Allow(*pick);
    }
    // VM-76: a negation word is never an allow; every other non-member is a re-ask too (the arm above is the only allow).
    reask(set, utterance, &normal)
}

/// The phrases a question names, as read out: "confirm delete, or no", "yes, allow once, or no".
#[must_use]
pub fn say_line(set: &ClosedSet) -> String {
    let mut items: Vec<&str> = set.say.clone();
    if set.deny.contains(&"no") {
        items.push("no");
    }
    match items.as_slice() {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [init @ .., last] => format!("{}, or {last}", init.join(", ")),
    }
}

/// What an utterance outside a question means for voice (VM-104).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// A prompt to the agent.
    Prompt,
    /// Nothing to act on.
    Nothing,
}

/// The route of an utterance outside a question. Voice never changes the thinking level: "more thinking" is a prompt
/// like any other sentence (VM-104).
#[must_use]
pub fn route_outside_question(utterance: &str) -> Route {
    if normalise(utterance).is_empty() {
        Route::Nothing
    } else {
        Route::Prompt
    }
}

/// What is said when the length cut leaves part of a reply unread.
pub const REST_ON_SCREEN: &str = "The rest is on screen.";
/// A label that earlier builds asked the model to write; a resumed conversation may still hold the habit, and the label
/// is not read out.
const OLD_LABEL: &str = "SPOKEN:";

/// Streams an assistant message and returns what to speak of it as it completes (operator, 2026-12-22: the model keeps no
/// format, the engine turns the reply into speech): the reply through the speech text pass, sentence by sentence, under
/// the length cut. The first sentence's first clause is spoken as soon as it is written, for a shorter wait.
#[derive(Debug, Default)]
pub struct ReplyParser {
    raw: String,
    /// Sentences handled.
    emitted: usize,
    /// The words of the first sentence's first clause, when it was spoken ahead of the sentence.
    head: usize,
    cutter: Cutter,
    done: bool,
}

impl ReplyParser {
    /// A parser for a new message.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one streamed text part; returns what is newly ready to speak.
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        self.raw.push_str(delta);
        self.step(false)
    }

    /// The end of the message: a trailing sentence is spoken.
    pub fn finish(&mut self) -> Vec<String> {
        self.step(true)
    }

    /// The whole message as it arrived (shown on screen whatever is spoken, VM-42).
    #[must_use]
    pub fn full_answer(&self) -> &str {
        &self.raw
    }

    fn step(&mut self, ended: bool) -> Vec<String> {
        let mut out = Vec::new();
        if self.done {
            return out;
        }
        let Some(body) = unlabelled(&self.raw, ended) else {
            return out;
        };
        let sentences = speech::sentences(&speech::pass(settled(body, ended)));
        let complete = complete_count(&sentences, ended);
        for (index, sentence) in sentences.iter().enumerate().take(complete).skip(self.emitted) {
            if !self.sentence(index, sentence, &mut out) {
                out.push(REST_ON_SCREEN.to_owned());
                self.done = true;
                return out;
            }
        }
        self.emitted = self.emitted.max(complete);
        if !ended && self.emitted == 0 && self.head == 0 {
            self.first_clause(sentences.first().map_or("", String::as_str), &mut out);
        }
        self.done = ended;
        out
    }

    /// Speaks one complete sentence (what of it was not spoken ahead); false when the length cut ends the speech here.
    fn sentence(&mut self, index: usize, sentence: &str, out: &mut Vec<String>) -> bool {
        if index == 0 && self.head > 0 {
            let rest: Vec<&str> = sentence.split_whitespace().skip(self.head).collect();
            let rest = rest.join(" ");
            if rest.is_empty() {
                return true;
            }
            let fits = self.cutter.more(&rest);
            if fits {
                out.push(rest);
            }
            return fits;
        }
        let Some(kept) = self.cutter.fit(sentence) else {
            return false;
        };
        if index == 0 {
            out.extend(speech::first_chunks(&kept));
        } else {
            out.push(kept);
        }
        true
    }

    /// The first clause of the first sentence, while the sentence is still being written.
    fn first_clause(&mut self, sentence: &str, out: &mut Vec<String>) {
        if let [head, _] = speech::first_chunks(sentence).as_slice()
            && let Some(kept) = self.cutter.fit(head)
        {
            self.head = kept.split_whitespace().count();
            out.push(kept);
        }
    }
}

/// The message without [`OLD_LABEL`] at its start; `None` while the start of a stream may still become the label.
fn unlabelled(raw: &str, ended: bool) -> Option<&str> {
    let text = raw.trim_start();
    if let Some(rest) = text.strip_prefix(OLD_LABEL) {
        return Some(rest);
    }
    (ended || !OLD_LABEL.starts_with(text)).then_some(text)
}

/// The part of a streamed text whose sentences are final. A closed text is final whole. An open text is final up to its
/// first construct that a later delta can still change: a link or a code span not yet closed, a call's parenthesis not
/// yet closed, a table or fence line still being typed (VM-32).
fn settled(text: &str, closed: bool) -> &str {
    if closed {
        return text;
    }
    text.get(..stable_len(text)).unwrap_or(text)
}

/// How many leading sentences are complete. An open text's sentence is complete when the next one starts with a letter:
/// the speech pass joins a mark to a following token that starts with a mark ("g. ." reads "g.."), so a sentence whose
/// successor is not yet known is held. A closed text's sentences are all complete.
fn complete_count(sentences: &[String], closed: bool) -> usize {
    if closed {
        return sentences.len();
    }
    let mut complete = 0;
    while sentences
        .get(complete + 1)
        .is_some_and(|next| next.starts_with(|c: char| c.is_ascii_alphabetic()))
    {
        complete += 1;
    }
    complete
}

/// The byte index up to which a later delta cannot change the speech: the end of the last whitespace (a token is final
/// once whitespace follows it), cut before the first construct that a later delta can still change (see `settled`).
fn stable_len(text: &str) -> usize {
    let whole_tokens = text
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(at, c)| at + c.len_utf8());
    // A table or fence line is only known once its line ends: its start is open (a partial fence mark too).
    let line_start = text.rfind('\n').map_or(0, |nl| nl + 1);
    let line = text.get(line_start..).unwrap_or("").trim_start();
    let opens_block = line.starts_with('|')
        || ["```", "~~~"]
            .iter()
            .any(|f| line.starts_with(f) || f.starts_with(line));
    let mut open = if opens_block {
        whole_tokens.min(line_start)
    } else {
        whole_tokens
    };
    // Cut before what a later delta can still change, then back to a space (a construct can sit inside a word, as in
    // `0.2!a.b(`, and the word is read as one). Going back can land inside another construct, so it is looked at again;
    // every round cuts further back.
    loop {
        let (chars, offsets) = masked(text.get(..open).unwrap_or(""));
        let Some(at) = first_open(&chars) else {
            return open;
        };
        let before = text.get(..offsets.get(at).copied().unwrap_or(0)).unwrap_or("");
        open = before
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(at, c)| at + c.len_utf8());
    }
}

/// The characters of a text as the speech pass sees them before its inline rules, with the byte offset of each: the
/// lines of a fence or a table are blanked (`block_lines` removes them).
fn masked(text: &str) -> (Vec<char>, Vec<usize>) {
    let mut chars = Vec::new();
    let mut offsets = Vec::new();
    let mut fence = false;
    let mut line_start = 0;
    for line in text.split_inclusive('\n') {
        let t = line.trim_start();
        let mut blank = fence;
        if t.starts_with("```") || t.starts_with("~~~") {
            fence = !fence;
            blank = true;
        } else if t.starts_with('|') && t.matches('|').count() >= 2 {
            blank = true;
        }
        for (k, c) in line.char_indices() {
            offsets.push(line_start + k);
            chars.push(if blank { ' ' } else { c });
        }
        line_start += line.len();
    }
    (chars, offsets)
}

/// The index of the first construct of `chars` (as `inline` reads them) that a later delta can still change: a link, a
/// code span or a call's parenthesis that is not closed yet.
fn first_open(chars: &[char]) -> Option<usize> {
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        match c {
            '[' => match link_state(chars, i) {
                LinkState::Open => return Some(i),
                LinkState::Link(after) => {
                    i = after;
                    continue;
                }
                LinkState::Text => {}
            },
            '`' => match chars.get(i + 1..).and_then(|rest| rest.iter().position(|c| *c == '`')) {
                Some(close) => {
                    i += close + 2;
                    continue;
                }
                None => return Some(i),
            },
            '(' if i > 0 && chars.get(i - 1).is_some_and(|p| p.is_alphanumeric() || *p == '_') => {
                match paren_close(chars, i) {
                    Some(after) => {
                        i = after;
                        continue;
                    }
                    None => return Some(i),
                }
            }
            _ if speech::starts_url(chars, i) => {
                i = chars
                    .get(i..)
                    .and_then(|rest| rest.iter().position(|c| c.is_whitespace()))
                    .map_or(chars.len(), |p| i + p);
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// A markdown link at `chars[start]`: open (its target may still come), a link ending before the index, or plain text.
enum LinkState {
    Open,
    Link(usize),
    Text,
}

fn link_state(chars: &[char], start: usize) -> LinkState {
    let Some(close) = (start + 1..chars.len()).find(|&j| chars.get(j) == Some(&']')) else {
        return LinkState::Open;
    };
    match chars.get(close + 1) {
        None => LinkState::Open,
        Some('(') => match (close + 2..chars.len()).find(|&j| chars.get(j) == Some(&')')) {
            Some(paren) => LinkState::Link(paren + 1),
            None => LinkState::Open,
        },
        Some(_) => LinkState::Text,
    }
}

/// The index after the parenthesis that closes the one at `start`, if it is closed.
fn paren_close(chars: &[char], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (j, c) in chars.iter().enumerate().skip(start) {
        match c {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(j + 1);
                }
            }
            _ => {}
        }
    }
    None
}
