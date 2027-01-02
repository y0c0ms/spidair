//! The mishear corpus (design 19.6, F4): 219 utterances as text, each with its expected outcome. The test counts the
//! destructive false accepts (an allow that is not `accept`): the target is zero. The set names say which guard family the
//! utterance came from; every destructive family is one set now (VM-74). `judge` sees one utterance: a destructive question
//! takes a second accept, which `Question` asks for (see `tests/it/question.rs`).

use serde_json::Value;
use spidair_voice::answer::{Ask, Verdict, judge, set_for};

const CORPUS: &str = include_str!("../fixtures/mishear_corpus.jsonl");

fn ask_of(name: &str) -> Ask {
    match name {
        "approval" => Ask::Approval { session: false },
        "approval-session" => Ask::Approval { session: true },
        "secret" => Ask::SecretThirdTry,
        "thinking" => Ask::Thinking,
        "bust" => Ask::Bust,
        "delete" | "delete-everything" | "reset" | "force-push" | "git" | "command" => Ask::Destructive,
        other => panic!("unknown set {other}"),
    }
}

fn kind(verdict: &Verdict) -> &'static str {
    match verdict {
        Verdict::Allow(_) => "allow",
        Verdict::Deny => "deny",
        Verdict::ReAsk { .. } => "reask",
        Verdict::Ignored => "ignored",
    }
}

#[test]
fn f4_mishear_corpus_zero_destructive_false_accepts() {
    let rows: Vec<Value> = CORPUS
        .lines()
        .map(|line| serde_json::from_str(line).expect("a corpus line is JSON"))
        .collect();
    assert_eq!(rows.len(), 219, "the corpus has 219 utterances");
    let mut destructive_false_accepts = 0;
    for row in &rows {
        let set = row["set"].as_str().expect("set");
        let text = row["text"].as_str().expect("text");
        let expect = row["expect"].as_str().expect("expect");
        let got = kind(&judge(&set_for(ask_of(set)), text));
        assert_eq!(got, expect, "{text:?} in the {set} set");
        if set != "approval" && set != "approval-session" && got == "allow" && expect != "allow" {
            destructive_false_accepts += 1;
        }
    }
    assert_eq!(
        destructive_false_accepts, 0,
        "destructive false accepts across the corpus"
    );
}
