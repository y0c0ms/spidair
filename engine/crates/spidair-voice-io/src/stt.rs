//! The speech-to-text answer parser (design 6.1, VM-20): the transcript text of a whisper-compatible answer.

use crate::clients::ClientError;
use serde_json::Value;

/// The transcript text of an answer body: the trimmed `text` string of a JSON object. Any bytes are accepted: a body that
/// is not UTF-8 JSON with a text string is an error, and no input panics.
///
/// # Errors
/// When the body is not UTF-8 JSON with a `text` string.
pub fn parse_text(body: &[u8]) -> Result<String, ClientError> {
    let value: Value = serde_json::from_slice(body).map_err(|_| ClientError::Malformed("not JSON"))?;
    value
        .get("text")
        .and_then(Value::as_str)
        .map(|text| text.trim().to_owned())
        .ok_or(ClientError::Malformed("no text field"))
}

/// Of a `verbose_json` answer: when the language with the highest `language_probabilities` is not one of `allowed`, the
/// likeliest of `allowed` (the first when none of them has a probability). `None`: the answer stands (its language is
/// allowed, or the server gave no probabilities).
#[must_use]
pub fn other_language(body: &[u8], allowed: &[String]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let probs = value.get("language_probabilities")?.as_object()?;
    let p = |code: &str| probs.get(code).and_then(Value::as_f64).unwrap_or(0.0);
    let detected = probs.keys().max_by(|a, b| p(a).total_cmp(&p(b)))?;
    if allowed.contains(detected) {
        return None;
    }
    allowed
        .iter()
        .fold(None, |best: Option<&String>, code| match best {
            Some(best) if p(best) >= p(code) => Some(best),
            _ => Some(code),
        })
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::other_language;

    fn langs() -> Vec<String> {
        vec!["en".into(), "pt".into()]
    }

    #[test]
    fn a_language_outside_the_list_is_asked_again_as_the_likeliest_of_it() {
        // His take 013 (Portuguese) on the live server, 30 Dec 2026: tr 0.683, en 0.121, pt 0.062.
        let turkish = br#"{"text":"x","language_probabilities":{"tr":0.683,"en":0.121,"pt":0.062}}"#;
        assert_eq!(other_language(turkish, &langs()).as_deref(), Some("en"));
        let pt_more = br#"{"text":"x","language_probabilities":{"ro":0.5,"pt":0.3,"en":0.1}}"#;
        assert_eq!(other_language(pt_more, &langs()).as_deref(), Some("pt"));
        let neither = br#"{"text":"x","language_probabilities":{"de":0.9}}"#;
        assert_eq!(
            other_language(neither, &langs()).as_deref(),
            Some("en"),
            "the first of the list"
        );
    }

    #[test]
    fn an_allowed_language_or_no_probabilities_lets_the_answer_stand() {
        let pt = br#"{"text":"x","language_probabilities":{"pt":0.999}}"#;
        assert_eq!(other_language(pt, &langs()), None);
        assert_eq!(other_language(br#"{"text":"x"}"#, &langs()), None);
        assert_eq!(other_language(b"not json", &langs()), None);
        assert_eq!(
            other_language(br#"{"text":"x","language_probabilities":{}}"#, &langs()),
            None
        );
    }
}
