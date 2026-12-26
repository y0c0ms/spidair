//! The voice log lines (VM-113, design section 14): timings, counts, rule ids and outcomes, never transcript or answer
//! text. The event types carry no free text: a field is a number, a fixed rule id or a fixed outcome, so a transcript
//! cannot reach the log by construction.

/// A voice outcome written to the log (VM-113).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The turn finished.
    Completed,
    /// Speech was stopped by barge-in or by the user.
    Interrupted,
    /// A service or device failed.
    Failed,
}

impl Outcome {
    /// The word written to the log.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
        }
    }
}

/// One log event of voice mode. Every field is a number, a rule id (`VM-nn`) or an outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A turn ended: its duration in milliseconds, the sentences spoken, and how it ended.
    TurnEnded {
        /// Milliseconds from the speech end decision to the turn end.
        ms: u64,
        /// The sentences spoken.
        sentences: u32,
        /// How the turn ended.
        outcome: Outcome,
    },
    /// A rule decided something; only its id is written (for example `VM-155`).
    RuleFired {
        /// The requirement id of the rule.
        rule: &'static str,
    },
}

/// The log line for `event`: `voice <kind> key=value ...`, with no word of the user's or the agent's.
#[must_use]
pub fn render(event: Event) -> String {
    match event {
        Event::TurnEnded { ms, sentences, outcome } => format!(
            "voice turn_ended ms={ms} sentences={sentences} outcome={}",
            outcome.as_str()
        ),
        Event::RuleFired { rule } => format!("voice rule rule={rule}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm113_log_lines_hold_numbers_and_ids_only() {
        let lines = [
            render(Event::TurnEnded {
                ms: 1234,
                sentences: 2,
                outcome: Outcome::Completed,
            }),
            render(Event::RuleFired { rule: "VM-155" }),
        ];
        for line in lines {
            assert!(line.starts_with("voice "), "{line}");
            assert!(
                line.split(' ')
                    .skip(1)
                    .all(|token| token.contains('=') || token == "turn_ended" || token == "rule"),
                "every token is a key=value pair or a fixed kind: {line}"
            );
        }
    }

    #[test]
    fn vm113_outcomes_are_fixed_words() {
        assert_eq!(Outcome::Interrupted.as_str(), "interrupted");
        assert_eq!(Outcome::Failed.as_str(), "failed");
    }
}
