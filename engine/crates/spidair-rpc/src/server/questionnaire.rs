//! Walks a questionnaire over RPC dialogs, as rpiv's `rpc-fallback.ts` (`runRpcQuestionnaire`) does: one `select` per
//! single-select question (the options, then a "Type something." row that opens an `input`), one `input` per
//! multi-select question (numbers, then `;` and custom text). The answers are the ones the native TUI path gives, so
//! `spidair_ask::format_answers` reads the same for both. Dismissing a dialog cancels the whole questionnaire.

use serde_json::json;
use spidair_ask::{Answer, AnswerKind, Answers, OptionItem, Question, Questionnaire, TYPE_SOMETHING};

use super::dialogs::{Dialogs, response_value};

/// rpiv's `rpc.custom_answer_title` (English).
const CUSTOM_ANSWER_TITLE: &str = "Type your answer:";
/// rpiv's `rpc.multi_instructions` (English).
const MULTI_SELECT_INSTRUCTIONS: &str = "Enter the numbers of all that apply, comma-separated (e.g. \"1,3\"). Add \"; \
     custom answer\" to include your own text, or type only custom text.";
/// The placeholder of the multi-select input.
const MULTI_SELECT_PLACEHOLDER: &str = "1,3; custom answer";
/// The longest preview slice folded into a select title, in UTF-16 units (as JavaScript's `slice` counts them).
const MAX_PREVIEW_UNITS: usize = 600;

/// The answers of every question, or `None` when the user cancelled a dialog.
pub(crate) async fn run(questionnaire: &Questionnaire, dialogs: &Dialogs) -> Option<Answers> {
    let mut answers = Vec::new();
    for (index, question) in questionnaire.questions().iter().enumerate() {
        let header = if question.header.is_empty() {
            String::new()
        } else {
            format!("[{}] ", question.header)
        };
        let answer = if question.multi_select {
            multi_select(dialogs, question, index, &header).await?
        } else {
            single_select(dialogs, question, index, &header).await?
        };
        answers.push(answer);
    }
    Some(answers)
}

/// `None` means the user dismissed the select (cancel the questionnaire). A reply is read as in rpiv: an offered
/// line, a bare number, or a label picks that option; any other text is the user's own answer. The "Type something."
/// row opens a free-text input, and cancelling that input goes back to the options.
async fn single_select(dialogs: &Dialogs, q: &Question, index: usize, header: &str) -> Option<Answer> {
    let mut lines: Vec<String> = q.options.iter().enumerate().map(|(i, o)| option_line(o, i)).collect();
    lines.push(format!("{}. {TYPE_SOMETHING}", q.options.len() + 1));
    let title = format!("{header}{}{}", q.question, preview_block(q));
    loop {
        let chosen = select(dialogs, &title, &lines).await?;
        let reply = chosen.trim();
        if reply.is_empty() {
            return None;
        }
        let Some(choice) = resolve_reply(&chosen, reply, &lines, q) else {
            return Some(custom(index, q, reply.to_owned()));
        };
        if let Some(option) = q.options.get(choice) {
            return Some(Answer {
                question_index: index,
                question: q.question.clone(),
                kind: AnswerKind::Option,
                answer: Some(option.label.clone()),
                selected: Vec::new(),
                notes: None,
                preview: non_empty(option.preview.as_deref()),
            });
        }
        let title = format!(
            "{header}{}\n\n{}\n\n{CUSTOM_ANSWER_TITLE}",
            q.question,
            option_lines(q).join("\n")
        );
        if let Some(typed) = input(dialogs, &title, "").await
            && !typed.trim().is_empty()
        {
            return Some(custom(index, q, typed));
        }
    }
}

/// The option a select reply picks (an index into `lines`, the "Type something." row included), or `None` when the
/// reply is the user's own text. A bare number out of range is also the user's own text, as in rpiv.
fn resolve_reply(chosen: &str, reply: &str, lines: &[String], q: &Question) -> Option<usize> {
    if let Some(line) = lines.iter().position(|l| l == chosen) {
        return Some(line);
    }
    if let Some(digits) = index_token(reply) {
        return parse_index(digits, lines.len());
    }
    q.options.iter().position(|o| o.label == reply)
}

/// `None` means the user dismissed the input (cancel the questionnaire). The reply is split at the first `;`: the
/// part before it holds option numbers (or nothing), the part after it is custom text. Anything else is custom text.
async fn multi_select(dialogs: &Dialogs, q: &Question, index: usize, header: &str) -> Option<Answer> {
    let title = format!(
        "{header}{}\n\n{}\n\n{MULTI_SELECT_INSTRUCTIONS}",
        q.question,
        option_lines(q).join("\n")
    );
    let value = input(dialogs, &title, MULTI_SELECT_PLACEHOLDER).await?;
    let trimmed = value.trim();
    let multi = |answer: Option<String>, selected: Vec<String>| Answer {
        question_index: index,
        question: q.question.clone(),
        kind: AnswerKind::Multi,
        answer,
        selected,
        notes: None,
        preview: None,
    };
    if trimmed.is_empty() {
        // The deliberate empty commit: the same as "Next" with nothing toggled.
        return Some(multi(None, Vec::new()));
    }
    let (selection, custom_text) = match trimmed.split_once(';') {
        Some((selection, custom)) => (selection.trim(), custom.trim()),
        None => (trimmed, ""),
    };
    let tokens: Vec<&str> = selection
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    let picks: Vec<Option<usize>> = tokens
        .iter()
        .map(|t| index_token(t).and_then(|d| parse_index(d, q.options.len())))
        .collect();
    if selection.is_empty() || picks.iter().all(Option::is_some) {
        let mut selected: Vec<String> = Vec::new();
        for option in picks.iter().flatten().filter_map(|&i| q.options.get(i)) {
            if !selected.contains(&option.label) {
                selected.push(option.label.clone());
            }
        }
        let answer = (!custom_text.is_empty()).then(|| custom_text.to_owned());
        return Some(multi(answer, selected));
    }
    // Unparsable input is kept verbatim as custom text rather than dropped.
    Some(multi(Some(trimmed.to_owned()), Vec::new()))
}

fn custom(index: usize, q: &Question, answer: String) -> Answer {
    Answer {
        question_index: index,
        question: q.question.clone(),
        kind: AnswerKind::Custom,
        answer: Some(answer),
        selected: Vec::new(),
        notes: None,
        preview: None,
    }
}

async fn select(dialogs: &Dialogs, title: &str, options: &[String]) -> Option<String> {
    let response = dialogs
        .request(json!({"method": "select", "title": title, "options": options}))
        .await?;
    response_value(&response)
}

async fn input(dialogs: &Dialogs, title: &str, placeholder: &str) -> Option<String> {
    let response = dialogs
        .request(json!({"method": "input", "title": title, "placeholder": placeholder}))
        .await?;
    response_value(&response)
}

/// `N. label — description`, numbered from 1.
fn option_line(o: &OptionItem, i: usize) -> String {
    format!("{}. {} — {}", i + 1, o.label, o.description)
}

fn option_lines(q: &Question) -> Vec<String> {
    q.options.iter().enumerate().map(|(i, o)| option_line(o, i)).collect()
}

/// The previews of the options, folded into the select's title (RPC has no side-by-side pane).
fn preview_block(q: &Question) -> String {
    let blocks: Vec<String> = q
        .options
        .iter()
        .enumerate()
        .filter_map(|(i, o)| {
            non_empty(o.preview.as_deref()).map(|p| {
                format!(
                    "--- {}. {} preview ---\n{}",
                    i + 1,
                    o.label,
                    first_units(&p, MAX_PREVIEW_UNITS)
                )
            })
        })
        .collect();
    if blocks.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", blocks.join("\n\n"))
    }
}

/// The longest prefix of `text` within `units` UTF-16 code units, never splitting a character.
fn first_units(text: &str, units: usize) -> &str {
    let mut used = 0;
    for (at, c) in text.char_indices() {
        used += c.len_utf16();
        if used > units {
            return &text[..at];
        }
    }
    text
}

fn non_empty(text: Option<&str>) -> Option<String> {
    text.filter(|t| !t.is_empty()).map(str::to_owned)
}

/// The digits of a reply that is a number, optionally followed by one dot (`/^\d+\.?$/`).
fn index_token(token: &str) -> Option<&str> {
    let digits = token.strip_suffix('.').unwrap_or(token);
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(digits)
}

/// A 0-based index from a 1-based number, when it is within `count`.
fn parse_index(digits: &str, count: usize) -> Option<usize> {
    let n: usize = digits.parse().ok()?;
    (n >= 1 && n <= count).then(|| n - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opt(label: &str, preview: Option<&str>) -> OptionItem {
        OptionItem {
            label: label.into(),
            description: format!("{label} desc"),
            preview: preview.map(str::to_owned),
        }
    }

    fn question(options: Vec<OptionItem>, multi_select: bool) -> Question {
        Question {
            question: "Which?".into(),
            header: "Pick".into(),
            options,
            multi_select,
        }
    }

    #[test]
    fn index_tokens_are_digits_with_an_optional_dot() {
        assert_eq!(index_token("2"), Some("2"));
        assert_eq!(index_token("2."), Some("2"));
        assert_eq!(index_token("2.."), None);
        assert_eq!(index_token("."), None);
        assert_eq!(index_token("a2"), None);
        assert_eq!(index_token("+2"), None);
    }

    #[test]
    fn indexes_are_one_based_and_bounded() {
        assert_eq!(parse_index("1", 3), Some(0));
        assert_eq!(parse_index("3", 3), Some(2));
        assert_eq!(parse_index("0", 3), None);
        assert_eq!(parse_index("4", 3), None);
        assert_eq!(parse_index("99999999999999999999999999", 3), None);
    }

    #[test]
    fn preview_is_cut_in_utf16_units_on_a_character_boundary() {
        assert_eq!(first_units("abcdef", 4), "abcd");
        assert_eq!(first_units("ab", 4), "ab");
        // "😀" is two UTF-16 units: a cut that would split it keeps it out.
        assert_eq!(first_units("a😀b", 2), "a");
        assert_eq!(first_units("a😀b", 3), "a😀");
    }

    #[test]
    fn preview_block_lists_only_non_empty_previews() {
        let q = question(vec![opt("A", Some("alpha")), opt("B", Some("")), opt("C", None)], false);
        assert_eq!(preview_block(&q), "\n\n--- 1. A preview ---\nalpha");
        assert_eq!(preview_block(&question(vec![opt("A", None)], false)), "");
    }

    #[test]
    fn replies_resolve_to_lines_numbers_then_labels() {
        let q = question(vec![opt("Alpha", None), opt("Beta", None)], false);
        let mut lines = option_lines(&q);
        lines.push("3. Type something.".into());
        assert_eq!(resolve_reply(&lines[1], lines[1].trim(), &lines, &q), Some(1));
        assert_eq!(resolve_reply("2", "2", &lines, &q), Some(1));
        assert_eq!(resolve_reply("3.", "3.", &lines, &q), Some(2), "the sentinel row");
        assert_eq!(
            resolve_reply("9", "9", &lines, &q),
            None,
            "out of range is the user's text"
        );
        assert_eq!(resolve_reply("Beta", "Beta", &lines, &q), Some(1));
        assert_eq!(resolve_reply("Gamma", "Gamma", &lines, &q), None);
    }

    #[test]
    fn a_response_is_its_value_unless_cancelled() {
        assert_eq!(response_value(&json!({"id": "x", "value": "A"})), Some("A".into()));
        assert_eq!(response_value(&json!({"id": "x", "cancelled": true})), None);
        assert_eq!(response_value(&json!({"id": "x", "confirmed": true})), None);
        assert_eq!(response_value(&json!({"id": "x", "value": 3})), None);
    }
}
