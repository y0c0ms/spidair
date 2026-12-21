//! The `spidair.log` line of a request the API refused with a 400: the error text, the role of each message (a shape rule
//! reads off it), and the start of the body. The host sets where the line goes ([`set_refusal_log_hook`]) and redacts it
//! there; a provider without a host logs nothing.

use std::sync::OnceLock;

use spidair_types::Refusal;

/// How much of the body the line carries (the start: the messages the rule is about are the first ones).
const BODY_CHARS: usize = 8000;
/// How much of the API's error text the line carries.
const ERROR_CHARS: usize = 500;

type LogHook = Box<dyn Fn(&str) + Send + Sync>;

static LOG_HOOK: OnceLock<LogHook> = OnceLock::new();

/// The lines the tests' hook has been given (the hook is set once per process, so every test reads through this).
#[cfg(test)]
pub(crate) static RECORDED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The hook the tests set: records each line in [`RECORDED`].
#[cfg(test)]
pub(crate) fn record(line: &str) {
    RECORDED.lock().expect("recorded lines").push(line.to_owned());
}

/// Sets where the refusal lines go (the host's `spidair.log`, redacted). The first call wins.
pub fn set_refusal_log_hook(hook: impl Fn(&str) + Send + Sync + 'static) {
    LOG_HOOK.set(Box::new(hook)).ok();
}

/// Where an element of a body message came from: a block of a request message, or a tool result (whose output is the
/// result itself; `nested` maps the elements of its content to the result's blocks, `None` for a placeholder the body adds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Origin {
    /// A block (`block`) of the request message `message`.
    Block { message: usize, block: usize },
    /// The output of the tool result `message`.
    Result { message: usize, nested: Vec<Option<usize>> },
}

/// The location of the content a body element was made from, for each body message (see [`Origin`]); `None` for an element
/// the request did not make (a tool change, an effort marker, a synthetic result).
pub(crate) type Origins = Vec<Vec<Option<Origin>>>;

/// The request message and block a refusal names, when the API's error text names a body element that has an origin:
/// `messages.N.content.M` names the element M of body message N, `messages.N.content.M.content.K` the K-th element of a
/// tool result's output. `None` when the text names no such element (a turn-order or a body-level refusal).
pub(crate) fn locate(origins: &Origins, error: &str) -> Option<Refusal> {
    let (message, content, nested) = error_path(error)?;
    let origin = origins.get(message)?.get(content)?.as_ref()?;
    match (origin, nested) {
        (Origin::Block { message, block }, _) => Some(Refusal {
            message: *message,
            block: Some(*block),
        }),
        (Origin::Result { message, .. }, None) => Some(Refusal {
            message: *message,
            block: None,
        }),
        (Origin::Result { message, nested }, Some(k)) => Some(Refusal {
            message: *message,
            block: Some((*nested.get(k)?)?),
        }),
    }
}

/// The path the API's error text names first: `(message, content element, nested element)`, from `messages.N.content.M`
/// and an optional `.content.K` after it. `None` when the text names no content element.
fn error_path(error: &str) -> Option<(usize, usize, Option<usize>)> {
    let rest = &error[error.find("messages.")? + "messages.".len()..];
    let path: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '.')
        .collect();
    let parts: Vec<&str> = path.split('.').collect();
    if parts.get(1) != Some(&"content") {
        return None;
    }
    let message = parts.first()?.parse().ok()?;
    let content = parts.get(2)?.parse().ok()?;
    let nested = (parts.get(3) == Some(&"content"))
        .then(|| parts.get(4).and_then(|k| k.parse().ok()))
        .flatten();
    Some((message, content, nested))
}

/// Logs a request the API refused with `status` and `error` (the response's body text), sent as `body`.
pub(crate) fn log_refused(body: &[u8], status: u16, error: &str) {
    if let Some(hook) = LOG_HOOK.get() {
        hook(&refusal_line(body, status, error));
    }
}

/// The line: `request refused (400): <error> | roles: role[0]=user role[1]=assistant ... | body (N bytes): <start>`.
/// One line: the error text's line breaks become spaces (the body is compact JSON already).
pub(crate) fn refusal_line(body: &[u8], status: u16, error: &str) -> String {
    let roles = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            let turns = value.get("messages")?.as_array()?;
            Some(
                turns
                    .iter()
                    .enumerate()
                    .map(|(i, turn)| format!("role[{i}]={}", turn["role"].as_str().unwrap_or("?")))
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        })
        .unwrap_or_else(|| "none (the body has no messages array)".to_owned());
    let error: String = error.replace(['\n', '\r'], " ").chars().take(ERROR_CHARS).collect();
    let start: String = String::from_utf8_lossy(body).chars().take(BODY_CHARS).collect();
    format!(
        "request refused ({status}): {error} | roles: {roles} | body ({} bytes): {start}",
        body.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_refusal_line_names_the_error_the_roles_and_a_bounded_body() {
        let body = json!({
            "model": "m",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "system", "content": [{"type": "tool_addition"}]},
                {"role": "assistant", "content": "x"},
            ],
            "filler": "f".repeat(20_000),
        });
        let raw = serde_json::to_vec(&body).unwrap();
        let line = refusal_line(&raw, 400, "400 {\"error\":\n\"role 'system' must follow\"}");
        assert!(!line.contains('\n'), "one line: {line}");
        assert!(
            line.starts_with("request refused (400): 400 {\"error\": \"role 'system' must follow\"}"),
            "{line}"
        );
        assert!(
            line.contains("| roles: role[0]=user role[1]=system role[2]=assistant |"),
            "the role sequence by index: {line}"
        );
        let start = line.split("| body (").nth(1).unwrap();
        let text = start.split_once("): ").unwrap().1;
        assert_eq!(
            text.chars().count(),
            BODY_CHARS,
            "the body is cut at {BODY_CHARS} characters"
        );
        assert!(String::from_utf8_lossy(&raw).starts_with(text), "{text}");
    }

    #[test]
    fn a_refused_request_is_logged_through_the_host_hook() {
        set_refusal_log_hook(record);
        log_refused(b"{\"messages\":[]}", 400, "bad request");
        let recorded = RECORDED.lock().expect("recorded lines");
        assert!(
            recorded
                .iter()
                .any(|l| l.starts_with("request refused (400): bad request | roles: ")),
            "{recorded:?}"
        );
    }

    #[test]
    fn the_error_path_names_a_body_element_and_its_origin() {
        let origins: Origins = vec![
            vec![None],
            vec![
                Some(Origin::Block { message: 4, block: 0 }),
                Some(Origin::Block { message: 4, block: 2 }),
            ],
            vec![Some(Origin::Result {
                message: 7,
                nested: vec![None, Some(1)],
            })],
        ];
        let at = |error: &str| locate(&origins, error);
        assert_eq!(
            at("messages.1.content.1.image.source.base64.data: too big"),
            Some(Refusal {
                message: 4,
                block: Some(2)
            })
        );
        assert_eq!(
            at("messages.2.content.0.content.1.source: refused"),
            Some(Refusal {
                message: 7,
                block: Some(1)
            })
        );
        assert_eq!(at("messages.2.content.0.content.0: a placeholder"), None);
        assert_eq!(
            at("messages.2.content.0: the whole result"),
            Some(Refusal {
                message: 7,
                block: None
            })
        );
        assert_eq!(at("messages.5.content.0: no origin"), None);
        assert_eq!(
            at("messages.1: role 'system' must follow"),
            None,
            "a turn-order refusal names no element"
        );
    }

    #[test]
    fn a_body_without_messages_says_so() {
        let line = refusal_line(b"not json", 400, "bad");
        assert!(line.contains("roles: none (the body has no messages array)"), "{line}");
    }
}
