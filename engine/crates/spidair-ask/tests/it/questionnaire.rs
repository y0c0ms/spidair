//! Argument decoding, normalisation and validation (rpiv `normalize-params.ts`, `validate-questionnaire.ts`).

use serde_json::{Value, json};
use spidair_ask::Questionnaire;

fn option(label: &str) -> Value {
    json!({"label": label, "description": format!("About {label}")})
}

fn question(text: &str, labels: &[&str]) -> Value {
    json!({"question": text, "header": "Pick", "options": labels.iter().map(|l| option(l)).collect::<Vec<_>>()})
}

fn args(questions: &[Value]) -> Value {
    json!({"questions": questions})
}

fn valid(value: Value) -> Questionnaire {
    match Questionnaire::from_args(value) {
        Ok(q) => q,
        Err(rejection) => panic!("expected a valid questionnaire: {}", rejection.message),
    }
}

fn rejected(value: Value) -> (&'static str, String) {
    match Questionnaire::from_args(value) {
        Err(rejection) => (rejection.code, rejection.message),
        Ok(_) => panic!("expected a rejection"),
    }
}

#[test]
fn valid_questionnaire_keeps_order_and_fields() {
    let mut second = question("Which features?", &["A", "B"]);
    second["multiSelect"] = json!(true);
    second["options"][0]["preview"] = json!("```\nmock\n```");
    let q = valid(args(&[question("Which library?", &["X", "Y", "Z"]), second]));
    let questions = q.questions();
    assert_eq!(questions.len(), 2);
    assert_eq!(questions[0].question, "Which library?");
    assert_eq!(questions[0].options.len(), 3);
    assert!(!questions[0].multi_select);
    assert!(questions[1].multi_select);
    assert_eq!(questions[1].options[0].preview.as_deref(), Some("```\nmock\n```"));
    assert_eq!(questions[1].options[1].preview, None);
}

#[test]
fn line_terminators_are_normalised_in_every_text_field() {
    let mut q = question("GEMBA\r_LOG\r_FILE?\r\nline two", &["Y\r\nes", "N\ro"]);
    q["header"] = json!("Hea\rder");
    q["options"][0]["description"] = json!("d\r\ne");
    q["options"][1]["preview"] = json!("a\r\nb\rc");
    let parsed = valid(args(&[q]));
    let question = &parsed.questions()[0];
    assert_eq!(question.question, "GEMBA_LOG_FILE?\nline two");
    assert_eq!(question.header, "Header");
    assert_eq!(question.options[0].label, "Y\nes");
    assert_eq!(question.options[0].description, "d\ne");
    assert_eq!(question.options[1].label, "No");
    assert_eq!(question.options[1].preview.as_deref(), Some("a\nbc"));
}

#[test]
fn double_encoded_questions_and_options_are_decoded() {
    let options = json!([option("A"), option("B")]).to_string();
    let mut q = question("Stringy?", &[]);
    q["options"] = json!(options);
    let whole = json!({"questions": json!([q]).to_string()});
    let parsed = valid(whole);
    assert_eq!(parsed.questions()[0].options[1].label, "B");
}

#[test]
fn strings_that_do_not_decode_to_the_expected_shape_are_reported() {
    let (code, message) = rejected(json!({"questions": "not json"}));
    assert_eq!(code, "invalid_arguments");
    assert!(message.starts_with("Error: invalid arguments: "), "{message}");
    let mut q = question("Q?", &["A", "B"]);
    q["options"] = json!("{\"label\": \"A\"}");
    assert_eq!(rejected(args(&[q])).0, "invalid_arguments");
}

#[test]
fn validation_messages_match_the_source() {
    assert_eq!(
        rejected(args(&[])),
        ("no_questions", "Error: At least one question is required".into())
    );
    let five: Vec<Value> = (0..5).map(|i| question(&format!("Q{i}?"), &["A", "B"])).collect();
    assert_eq!(
        rejected(args(&five)),
        (
            "too_many_questions",
            "Error: At most 4 questions are allowed per invocation".into()
        )
    );
    assert_eq!(
        rejected(args(&[question("Same?", &["A", "B"]), question("Same?", &["A", "B"])])),
        (
            "duplicate_question",
            "Error: Question text must be unique within an invocation".into()
        )
    );
    assert_eq!(
        rejected(args(&[question("One?", &["A"])])),
        (
            "empty_options",
            "Error: Each question requires at least 2 options".into()
        )
    );
    assert_eq!(
        rejected(args(&[question("Many?", &["A", "B", "C", "D", "E"])])),
        (
            "too_many_options",
            "Error: At most 4 options are allowed per question".into()
        )
    );
    assert_eq!(
        rejected(args(&[question("Own?", &["A", "Other"])])),
        (
            "reserved_label",
            "Error: Option label is reserved (Other, Type something., Next)".into()
        )
    );
    assert_eq!(
        rejected(args(&[question("Typed?", &["A", "Type something."])])).0,
        "reserved_label"
    );
    assert_eq!(
        rejected(args(&[question("Next?", &["A", "Next\r"])])).0,
        "reserved_label",
        "a trailing carriage return must not hide a reserved label"
    );
    assert_eq!(
        rejected(args(&[question("Dup?", &["A", "A"])])),
        (
            "duplicate_option_label",
            "Error: Option labels must be unique within a question".into()
        )
    );
}

#[test]
fn schema_limits_are_enforced() {
    let mut long_header = question("H?", &["A", "B"]);
    long_header["header"] = json!("seventeen chars!!");
    assert_eq!(rejected(args(&[long_header])).0, "header_too_long");
    let mut header_at_limit = question("H?", &["A", "B"]);
    header_at_limit["header"] = json!("sixteen chars!!!");
    valid(args(&[header_at_limit]));
    let long_label = "x".repeat(61);
    assert_eq!(
        rejected(args(&[question("L?", &[&long_label, "B"])])).0,
        "label_too_long"
    );
}

#[test]
fn missing_fields_are_invalid_arguments() {
    let (code, _) = rejected(json!({"questions": [{"question": "Q?", "header": "H"}]}));
    assert_eq!(code, "invalid_arguments");
}
