//! Normalisation and the phrase matchers of voice mode (design 9.1 and 9.2). A phrase matches only as the whole
//! normalised utterance (VM-60): "stop the server" is a prompt, not a stop.

use spidair_tui::app::view_names::VIEW_NAMES;

use crate::registry::PhraseRegistry;

/// The built-in control phrases of design 9.2 that P7 acts on, each with its normalised phrase and its description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// Stop the speech; with none playing, abort the run (VM-61).
    Stop,
    /// Stop the speech and nothing else: the run goes on.
    Quiet,
    /// Abort the run and deny a pending question (VM-62).
    CancelThat,
    /// Speak a status sentence from the run state, no model call (VM-63).
    WhatAreYouDoing,
    /// Spoken progress on, at the setting's interval (VM-64).
    UpdateMe,
    /// Spoken progress off (VM-64).
    WorkQuietly,
    /// The progress interval doubles (VM-64).
    UpdateLessOften,
    /// The progress interval is one minute (VM-64).
    EveryMinute,
    /// Speed up by 0.25 (VM-65).
    Faster,
    /// Speed down by 0.25 (VM-65).
    Slower,
}

/// The control phrases: normalised phrase, the control, and its description (for the keybind help, design 9.4).
const CONTROL_PHRASES: &[(&str, Control, &str)] = &[
    (
        "stop",
        Control::Stop,
        "stop the speech; with none playing, abort the run",
    ),
    (
        "be quiet",
        Control::Stop,
        "stop the speech; with none playing, abort the run",
    ),
    (
        "wait",
        Control::Stop,
        "stop the speech; with none playing, abort the run",
    ),
    (
        "hold on",
        Control::Stop,
        "stop the speech; with none playing, abort the run",
    ),
    ("im reading", Control::Quiet, "stop the speech while you read"),
    (
        "cancel that",
        Control::CancelThat,
        "abort the run and deny any pending question",
    ),
    (
        "never mind",
        Control::CancelThat,
        "abort the run and deny any pending question",
    ),
    (
        "what are you doing",
        Control::WhatAreYouDoing,
        "say what the run is doing now",
    ),
    ("which step", Control::WhatAreYouDoing, "say what the run is doing now"),
    ("update me", Control::UpdateMe, "speak progress every 30 seconds"),
    ("keep me posted", Control::UpdateMe, "speak progress every 30 seconds"),
    (
        "work quietly",
        Control::WorkQuietly,
        "stop spoken progress; tell me when it is done",
    ),
    (
        "just tell me when its done",
        Control::WorkQuietly,
        "stop spoken progress; tell me when it is done",
    ),
    (
        "update me less often",
        Control::UpdateLessOften,
        "speak progress half as often",
    ),
    ("every minute", Control::EveryMinute, "speak progress every minute"),
    ("faster", Control::Faster, "speak 0.25 faster, up to 2x"),
    ("slower", Control::Slower, "speak 0.25 slower, down to 0.75x"),
];

/// What a built-in phrase does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinKind {
    /// A control phrase.
    Control(Control),
    /// `"open <view>"` or `"show <view>"`: the side view with this name (as the side bar shows it).
    Navigate(&'static str),
}

/// A built-in phrase: its normalised text, what it does, and its description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Builtin {
    /// The normalised phrase.
    pub phrase: String,
    /// One line for the keybind help.
    pub description: String,
    /// What the phrase does.
    pub kind: BuiltinKind,
}

/// Normalises an utterance (design 9.1): lower case, apostrophes dropped (so "it's" is "its"), other punctuation read as
/// a space, and single spaces. Idempotent.
#[must_use]
pub fn normalise(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\'' | '\u{2019}') {
            continue;
        }
        if is_punctuation(ch) {
            out.push(' ');
        } else {
            out.extend(ch.to_lowercase());
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// ASCII punctuation and the common Unicode marks of speech (std has no general category to ask).
fn is_punctuation(ch: char) -> bool {
    ch.is_ascii_punctuation()
        || matches!(
            ch,
            '\u{a1}'
                | '\u{bf}'
                | '\u{2013}'
                | '\u{2014}'
                | '\u{2026}'
                | '\u{201c}'
                | '\u{201d}'
                | '\u{2018}'
                | '\u{ab}'
                | '\u{bb}'
        )
}

/// The control phrase `text` is, as the whole utterance (VM-60), or `None`.
#[must_use]
pub fn match_control(text: &str) -> Option<Control> {
    let normal = normalise(text);
    CONTROL_PHRASES
        .iter()
        .find(|(phrase, _, _)| *phrase == normal)
        .map(|(_, control, _)| *control)
}

/// The view name of an `"open <view>"` or `"show <view>"` utterance: at most four words in all, the verb first, an optional
/// leading "the" and a trailing "view" or "tab" dropped. The name is not checked here (an unknown name is answered with
/// the list of names, VM-67).
#[must_use]
pub fn open_phrase(text: &str) -> Option<String> {
    let normal = normalise(text);
    let words: Vec<&str> = normal.split(' ').collect();
    if words.len() < 2 || words.len() > 4 || !matches!(words[0], "open" | "show") {
        return None;
    }
    let mut rest = &words[1..];
    if rest.first() == Some(&"the") {
        rest = &rest[1..];
    }
    if rest.len() > 1 && matches!(rest.last(), Some(&"view" | &"tab")) {
        rest = &rest[..rest.len() - 1];
    }
    if rest.is_empty() {
        return None;
    }
    Some(rest.join(" "))
}

/// Where an utterance goes (design 9.1), in this order: a control phrase, an extension phrase, a navigation phrase, or a
/// prompt to the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// A built-in control phrase.
    Control(Control),
    /// A phrase an extension registered: its command runs with `args`, and the model is not called.
    Extension {
        /// The extension that registered the phrase.
        owner: String,
        /// The command name the extension registered.
        command: String,
        /// The arguments registered with the phrase.
        args: String,
    },
    /// An `"open <view>"` or `"show <view>"` phrase: the view name as spoken.
    Navigate(String),
    /// Anything else: a prompt, which steers the run when one is active. The text as spoken.
    Prompt(String),
}

/// Routes `text` (design 9.1).
#[must_use]
pub fn route(text: &str, phrases: &PhraseRegistry) -> Route {
    if let Some(control) = match_control(text) {
        return Route::Control(control);
    }
    if let Some(entry) = phrases.lookup(text) {
        return Route::Extension {
            owner: entry.owner,
            command: entry.command,
            args: entry.args,
        };
    }
    if let Some(name) = open_phrase(text) {
        return Route::Navigate(name);
    }
    Route::Prompt(text.to_owned())
}

/// Every built-in phrase: the control phrases, and `"open <view>"` and `"show <view>"` for each view of the side bar.
#[must_use]
pub fn builtins() -> Vec<Builtin> {
    let mut all: Vec<Builtin> = CONTROL_PHRASES
        .iter()
        .map(|(phrase, control, description)| Builtin {
            phrase: (*phrase).to_owned(),
            description: (*description).to_owned(),
            kind: BuiltinKind::Control(*control),
        })
        .collect();
    for (display, _) in VIEW_NAMES {
        for verb in ["open", "show"] {
            all.push(Builtin {
                phrase: format!("{verb} {}", display.to_lowercase()),
                description: format!("{} the {display} view", if verb == "open" { "open" } else { "show" }),
                kind: BuiltinKind::Navigate(display),
            });
        }
    }
    all
}
