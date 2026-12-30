//! The closed sets and their judgement (design 10.2, 10.3; VM-73 to VM-76, VM-80, VM-81, VM-104; F18).

use spidair_voice::answer::{Ask, Destructive, Pick, Route, Verdict, judge, route_outside_question, say_line, set_for};

fn judged(ask: Ask, text: &str) -> Verdict {
    judge(&set_for(ask), text)
}

fn is_reask(verdict: &Verdict) -> bool {
    matches!(verdict, Verdict::ReAsk { .. })
}

#[test]
fn vm73_nondestructive_closed_sets() {
    let approval = Ask::Approval { session: false };
    for yes in ["yes", "Yes.", "allow", "allow once"] {
        assert_eq!(judged(approval, yes), Verdict::Allow(Pick::Once), "{yes}");
    }
    for no in ["no", "deny", "don't", "Stop.", "cancel", "cancel that"] {
        assert_eq!(judged(approval, no), Verdict::Deny, "{no}");
    }
    // "allow for this session" only where the screen offers it
    assert!(is_reask(&judged(approval, "allow for this session")));
    assert_eq!(
        judged(Ask::Approval { session: true }, "allow for this session"),
        Verdict::Allow(Pick::Session)
    );
    // any other utterance is a re-ask
    assert!(is_reask(&judged(approval, "ok, not yet")));
    assert!(is_reask(&judged(approval, "maybe")));
}

#[test]
fn vm74_destructive_only_class_phrase() {
    destructive_phrases_allow_only_their_class();
    guard_rules_map_to_their_class();
}

fn destructive_phrases_allow_only_their_class() {
    let classes = [
        (Destructive::Delete, "confirm delete"),
        (Destructive::DeleteEverything, "confirm delete everything"),
        (Destructive::Reset, "confirm reset"),
        (Destructive::ForcePush, "confirm force push"),
        (Destructive::Git, "confirm git"),
        (Destructive::Command, "confirm command"),
    ];
    for (class, phrase) in classes {
        let ask = Ask::Destructive(class);
        assert_eq!(class.phrase(), phrase);
        assert_eq!(judged(ask, phrase), Verdict::Allow(Pick::Once), "{phrase}");
        for never in ["yes", "allow", "allow once"] {
            assert!(is_reask(&judged(ask, never)), "{never} must not answer {phrase}");
        }
        // a phrase of another class does not answer this question
        for (other, other_phrase) in classes {
            if other != class {
                assert!(is_reask(&judged(ask, other_phrase)), "{other_phrase} answered {phrase}");
            }
        }
    }
}

fn guard_rules_map_to_their_class() {
    assert_eq!(
        spidair_voice::answer::destructive_class("rm.remote-home-root-or-system"),
        Some(Destructive::DeleteEverything)
    );
    assert_eq!(
        spidair_voice::answer::destructive_class("rm.recursive-force-root-or-home"),
        Some(Destructive::DeleteEverything)
    );
    assert_eq!(
        spidair_voice::answer::destructive_class("rm.recursive-force-cwd-self"),
        Some(Destructive::Delete)
    );
    assert_eq!(
        spidair_voice::answer::destructive_class("find.delete"),
        Some(Destructive::Delete)
    );
    assert_eq!(
        spidair_voice::answer::destructive_class("shred.target"),
        Some(Destructive::Delete)
    );
    assert_eq!(
        spidair_voice::answer::destructive_class("git.reset-hard"),
        Some(Destructive::Reset)
    );
    assert_eq!(
        spidair_voice::answer::destructive_class("git.clean-force"),
        Some(Destructive::Reset)
    );
    assert_eq!(
        spidair_voice::answer::destructive_class("git.push-force"),
        Some(Destructive::ForcePush)
    );
    assert_eq!(
        spidair_voice::answer::destructive_class("git.reset-merge"),
        Some(Destructive::Git)
    );
    assert_eq!(
        spidair_voice::answer::destructive_class("xargs.rm-recursive-force-dynamic"),
        Some(Destructive::Command)
    );
    assert_eq!(
        spidair_voice::answer::destructive_class("dd.device-write"),
        Some(Destructive::Command)
    );
    assert_eq!(
        spidair_voice::answer::destructive_class("redirect.block-device"),
        Some(Destructive::Command)
    );
    assert_eq!(spidair_voice::answer::destructive_class("secret.file"), None);
    assert_eq!(spidair_voice::answer::destructive_class("read"), None);
}

#[test]
fn vm74_unrecognised_destructive_rule_only_class_phrase() {
    // a dotted rule id the enumerated prefixes do not know is asked as a destructive command: its class phrase only
    for rule in ["mv.overwrite", "truncate.file"] {
        let ask = spidair_voice::answer::ask_for_rule(rule).expect("a dotted rule is asked");
        assert_eq!(ask, Ask::Destructive(Destructive::Command), "{rule}");
        assert_eq!(judged(ask, "confirm command"), Verdict::Allow(Pick::Once), "{rule}");
        for never in ["yes", "allow", "allow once", "allow for this session", "ok"] {
            assert!(
                !matches!(judged(ask, never), Verdict::Allow(_)),
                "{never} must not allow {rule}"
            );
        }
    }
    // a word without a dot is not a rule: no destructive question for it
    assert_eq!(spidair_voice::answer::ask_for_rule("read"), None);
}

#[test]
fn vm75_near_miss_reask_names_heard() {
    let set = set_for(Ask::Destructive(Destructive::Delete));
    // within edit distance 2: a re-ask that names what was heard
    assert_eq!(
        judge(&set, "confirm deleted"),
        Verdict::ReAsk {
            heard: Some("confirm deleted".into())
        }
    );
    assert_eq!(say_line(&set), "confirm delete, or no");
    // beyond 2: a plain re-ask
    assert_eq!(judge(&set, "confirm del"), Verdict::ReAsk { heard: None });
    assert_eq!(judge(&set, "confirm delay"), Verdict::ReAsk { heard: None });
}

#[test]
fn vm76_negation_never_allow() {
    for text in [
        "yes, no",
        "ok, não",
        "no thanks, confirm delete",
        "yes not",
        "don't confirm delete",
        "never",
    ] {
        for ask in [
            Ask::Approval { session: true },
            Ask::Destructive(Destructive::Delete),
            Ask::SecretThirdTry,
        ] {
            let verdict = judged(ask, text);
            assert!(!matches!(verdict, Verdict::Allow(_)), "{text:?} allowed {ask:?}");
        }
    }
    assert!(is_reask(&judged(Ask::Approval { session: false }, "yes, no")));
    assert!(is_reask(&judged(Ask::Approval { session: false }, "ok, não")));
}

#[test]
fn vm80_secret_third_try_allow_once_only() {
    let secret = Ask::SecretThirdTry;
    assert_eq!(judged(secret, "allow once"), Verdict::Allow(Pick::Once));
    assert_eq!(judged(secret, "no"), Verdict::Deny);
    assert!(is_reask(&judged(secret, "allow")));
    assert!(is_reask(&judged(secret, "yes")));
    // no session grant, whatever is said
    assert!(is_reask(&judged(secret, "allow for this session")));
}

#[test]
fn vm81_cost_questions_closed_sets() {
    let thinking = Ask::Thinking;
    assert_eq!(judged(thinking, "switch now"), Verdict::Allow(Pick::SwitchNow));
    assert_eq!(
        judged(thinking, "compact then switch"),
        Verdict::Allow(Pick::CompactThenSwitch)
    );
    assert_eq!(judged(thinking, "keep the level"), Verdict::Allow(Pick::KeepLevel));
    assert_eq!(judged(thinking, "keep"), Verdict::Deny);
    assert_eq!(judged(thinking, "no"), Verdict::Deny);
    assert!(is_reask(&judged(thinking, "yes")));
    let bust = Ask::Bust;
    assert_eq!(judged(bust, "go ahead"), Verdict::Allow(Pick::GoAhead));
    assert_eq!(judged(bust, "compact first"), Verdict::Allow(Pick::CompactFirst));
    assert_eq!(judged(bust, "not yet"), Verdict::Allow(Pick::NotYet));
    assert_eq!(judged(bust, "no"), Verdict::Deny);
    assert_eq!(judged(bust, "keep"), Verdict::Deny);
    assert!(is_reask(&judged(bust, "yes")));
}

#[test]
fn f18_bust_question_closed_set() {
    // F18: an engine update changed the fixed request settings; the question is answered by voice in the closed set
    let bust = set_for(Ask::Bust);
    let allow: Vec<&str> = bust.allow.iter().map(|(phrase, _)| *phrase).collect();
    assert_eq!(allow, ["go ahead", "compact first", "not yet"]);
    assert_eq!(bust.deny, ["no", "keep"]);
    assert_eq!(say_line(&bust), "go ahead, compact first, not yet, or no");
}

#[test]
fn vm104_voice_never_changes_level() {
    for text in [
        "more thinking",
        "think harder",
        "less thinking",
        "set thinking to high",
        "use max thinking",
    ] {
        assert_eq!(route_outside_question(text), Route::Prompt, "{text}");
    }
    assert_eq!(route_outside_question(""), Route::Nothing);
    assert_eq!(route_outside_question(" ... "), Route::Nothing);
    // during the thinking question "more thinking" is not one of its phrases: a re-ask, not a change
    assert!(is_reask(&judged(Ask::Thinking, "more thinking")));
}
