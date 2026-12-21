//! Closed-set answers by voice (design 10.2 and 10.3): which phrases allow and deny each kind of question, and how one
//! utterance is judged against them. An utterance that is not an exact phrase of the set is never an answer: it is a
//! re-ask, which names what was heard when it is within edit distance 2 of a phrase (VM-75).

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
    if rule == "rm.recursive-force-root-or-home" {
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
