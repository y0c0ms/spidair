//! The text the model reads back (rpiv `format-answer.ts`, `response-envelope.ts`). Strings are pinned exactly.

use serde_json::json;
use spidair_ask::{Answer, AnswerKind, Answers, Questionnaire, format_answers};

fn questionnaire() -> Questionnaire {
    let parsed = json!({"questions": [
        {"question": "Which library?", "header": "Lib", "options": [
            {"label": "chrono", "description": "d", "preview": "let x = 1;"}, {"label": "time", "description": "d"}]},
        {"question": "Which features?", "header": "Feat", "multiSelect": true, "options": [
            {"label": "A", "description": "d"}, {"label": "B", "description": "d"}]},
    ]});
    match Questionnaire::from_args(parsed) {
        Ok(q) => q,
        Err(rejection) => panic!("fixture: {}", rejection.message),
    }
}

fn option(index: usize, question: &str, label: &str) -> Answer {
    Answer {
        question_index: index,
        question: question.into(),
        kind: AnswerKind::Option,
        answer: Some(label.into()),
        selected: vec![],
        notes: None,
        preview: None,
    }
}

#[test]
fn cancelled_reads_as_decline() {
    assert_eq!(
        format_answers(&questionnaire(), None),
        "User declined to answer questions"
    );
}

#[test]
fn answered_envelope_has_prefix_segments_and_suffix() {
    let answers: Answers = vec![
        option(0, "Which library?", "chrono"),
        Answer {
            kind: AnswerKind::Multi,
            selected: vec!["A".into(), "B".into()],
            answer: Some("custom bit".into()),
            ..option(1, "Which features?", "")
        },
    ];
    let text = format_answers(&questionnaire(), Some(&answers));
    assert_eq!(
        text,
        "User has answered your questions: \"Which library?\"=\"chrono\". \"Which features?\"=\"A, B, custom bit\". \
         You can now continue with the user's answers in mind."
    );
}

#[test]
fn custom_text_and_notes_and_preview_are_appended() {
    let custom = Answer {
        kind: AnswerKind::Custom,
        answer: Some("use jiff".into()),
        notes: Some("prefer std".into()),
        ..option(0, "Which library?", "")
    };
    let picked = Answer {
        preview: Some("let x = 1;".into()),
        notes: Some(String::new()),
        ..option(0, "Which library?", "chrono")
    };
    let q = questionnaire();
    let features = option(1, "Which features?", "A");
    assert_eq!(
        format_answers(&q, Some(&vec![custom, features.clone()])),
        "User has answered your questions: \"Which library?\"=\"use jiff\". user notes: prefer std. \
         \"Which features?\"=\"A\". You can now continue with the user's answers in mind."
    );
    assert_eq!(
        format_answers(&q, Some(&vec![picked, features])),
        "User has answered your questions: \"Which library?\"=\"chrono\". selected preview: let x = 1;. \
         \"Which features?\"=\"A\". You can now continue with the user's answers in mind."
    );
}

#[test]
fn empty_answers_are_no_input() {
    let blank_custom = Answer {
        kind: AnswerKind::Custom,
        answer: Some(String::new()),
        ..option(0, "Which library?", "")
    };
    let empty_multi = Answer {
        kind: AnswerKind::Multi,
        answer: None,
        ..option(1, "Which features?", "")
    };
    let text = format_answers(&questionnaire(), Some(&vec![blank_custom, empty_multi]));
    assert_eq!(
        text,
        "User has answered your questions: \"Which library?\"=\"(no input)\". \"Which features?\"=\"(no input)\". \
         You can now continue with the user's answers in mind."
    );
}

#[test]
fn unanswered_questions_are_named_and_partial_is_not_declined() {
    let answers = vec![option(1, "Which features?", "")];
    let text = format_answers(&questionnaire(), Some(&answers));
    assert!(text.starts_with("User has answered your questions: "), "{text}");
    assert!(text.contains(" unanswered: \"Which library?\"."), "{text}");
}

#[test]
fn no_answers_reads_as_decline() {
    assert_eq!(
        format_answers(&questionnaire(), Some(&vec![])),
        "User declined to answer questions"
    );
}

#[test]
fn preview_is_echoed_only_for_single_select_options() {
    let multi = Answer {
        kind: AnswerKind::Multi,
        selected: vec!["A".into()],
        preview: Some("ignored".into()),
        ..option(1, "Which features?", "")
    };
    let text = format_answers(
        &questionnaire(),
        Some(&vec![option(0, "Which library?", "time"), multi]),
    );
    assert!(!text.contains("selected preview"), "{text}");
}
