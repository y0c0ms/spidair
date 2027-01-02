//! The `spidair.log` line of a voice answer (VM-79): the rule id, the outcome, the time, and the first eight bytes of a
//! hash of the command. Never the words of the command or of the answer.

use std::fmt::Write as _;
use std::sync::Arc;

use sha2::{Digest, Sha256};
use spidair_approve::voice::{HeardAs, LogSink, VoiceLog, VoiceOutcome};

/// The log line of one voice answer: `voice <rule> call <hash>: <outcome> (at <ms> ms)`.
#[must_use]
pub fn line(log: &VoiceLog) -> String {
    let hash = Sha256::digest(log.command.as_bytes());
    let short = hash.iter().take(8).fold(String::with_capacity(16), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    });
    let outcome = match log.outcome {
        VoiceOutcome::Allow => "allow",
        VoiceOutcome::Deny => "deny",
        VoiceOutcome::ReAsk => "re-ask",
        VoiceOutcome::Confirm => "accept, asked again",
        VoiceOutcome::Timeout => "timeout",
        VoiceOutcome::NotTaken(HeardAs::NotListening) => "not taken, said before listening",
        VoiceOutcome::NotTaken(HeardAs::Echo) => "not taken, echo of the question",
        VoiceOutcome::NotTaken(HeardAs::NotAnAnswer) => "not taken, no answer word",
        VoiceOutcome::NotTaken(HeardAs::Unclear) => "not taken, not clear",
        VoiceOutcome::NotTaken(HeardAs::FirstAccept) => "not taken",
    };
    format!("voice {} call {short}: {outcome} (at {} ms)", log.rule, log.at_ms)
}

/// The sink of voice answers: each one is a line of `spidair.log`.
#[must_use]
pub fn sink() -> LogSink {
    Arc::new(|log: VoiceLog| crate::ext_host::log_line(&line(&log)))
}

#[cfg(test)]
mod tests {
    use spidair_approve::voice::{VoiceLog, VoiceOutcome};

    #[test]
    fn vm79_log_line_has_no_words() {
        let log = VoiceLog {
            rule: "rm.recursive-force-cwd-self".into(),
            command: "bash rm -rf secret-folder".into(),
            outcome: VoiceOutcome::Allow,
            at_ms: 4_200,
        };
        let text = super::line(&log);
        assert!(text.contains("rm.recursive-force-cwd-self"), "{text}");
        assert!(text.contains("allow"), "{text}");
        assert!(text.contains("4200 ms"), "{text}");
        assert!(!text.contains("secret-folder"), "no words of the command: {text}");
        assert!(!text.contains("confirm"), "no words of the answer: {text}");
        // the hash is the first eight bytes, sixteen hex digits
        let hash = text
            .split("call ")
            .nth(1)
            .and_then(|rest| rest.split(':').next())
            .expect("a call hash");
        assert_eq!(hash.len(), 16, "{text}");
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()), "{text}");
    }
}
