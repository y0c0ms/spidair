//! The closed sets and their judgement (design 10.2, 10.3; VM-73 to VM-76, VM-80, VM-81, VM-104; F18).

use spidair_voice::answer::{
    Ask, Pick, Route, Verdict, ask_for_rule, judge, route_outside_question, say_line, set_for,
};

fn judged(ask: Ask, text: &str) -> Verdict {
    judge(&set_for(ask), text)
}

fn is_reask(verdict: &Verdict) -> bool {
    matches!(verdict, Verdict::ReAsk { .. })
}

#[test]
fn vm73_nondestructive_closed_sets() {
    let approval = Ask::Approval { session: false };
    for yes in ["accept", "Accept.", "yes", "Yes.", "allow", "allow once"] {
        assert_eq!(judged(approval, yes), Verdict::Allow(Pick::Once), "{yes}");
    }
    for no in [
        "reject",
        "no",
        "deny",
        "don't",
        "dont",
        "Stop.",
        "cancel",
        "cancel that",
    ] {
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
    assert_eq!(say_line(&set_for(approval)), "accept, or reject");
    assert_eq!(
        say_line(&set_for(Ask::Approval { session: true })),
        "accept, allow for this session, or reject"
    );
}

#[test]
fn vm74_destructive_takes_accept_and_nothing_else_as_allow() {
    let ask = Ask::Destructive;
    assert_eq!(judged(ask, "accept"), Verdict::Allow(Pick::Once));
    assert_eq!(judged(ask, "Accept!"), Verdict::Allow(Pick::Once));
    for deny in ["reject", "no", "deny", "dont", "stop", "cancel", "cancel that"] {
        assert_eq!(judged(ask, deny), Verdict::Deny, "{deny}");
    }
    // never an allow: the old class phrases, the approval words, and a double accept in one utterance
    for never in [
        "yes",
        "allow",
        "allow once",
        "allow for this session",
        "ok",
        "confirm delete",
        "confirm command",
        "accept accept",
        "accept, no",
        "don't accept",
        "dont accept",
        "yes, accept",
        "accept, reject",
    ] {
        assert!(is_reask(&judged(ask, never)), "{never} must be a re-ask");
    }
    assert_eq!(say_line(&set_for(ask)), "accept, or reject");
}

#[test]
fn vm75_near_miss_reask_names_heard() {
    let set = set_for(Ask::Destructive);
    // within edit distance 2: a re-ask that names what was heard
    assert_eq!(
        judge(&set, "accent"),
        Verdict::ReAsk {
            heard: Some("accent".into())
        }
    );
    assert_eq!(
        judge(&set, "except"),
        Verdict::ReAsk {
            heard: Some("except".into())
        }
    );
    // beyond 2: a plain re-ask
    assert_eq!(judge(&set, "acc"), Verdict::ReAsk { heard: None });
    assert_eq!(judge(&set, "confirm delay"), Verdict::ReAsk { heard: None });
}

#[test]
fn vm76_negation_never_allow() {
    for text in [
        "yes, no",
        "ok, não",
        "no thanks, accept",
        "yes not",
        "don't accept",
        "never",
        "accept, no",
        "accept, reject",
    ] {
        for ask in [Ask::Approval { session: true }, Ask::Destructive, Ask::SecretThirdTry] {
            let verdict = judged(ask, text);
            assert!(!matches!(verdict, Verdict::Allow(_)), "{text:?} allowed {ask:?}");
        }
    }
    assert!(is_reask(&judged(Ask::Approval { session: false }, "yes, no")));
    assert!(is_reask(&judged(Ask::Approval { session: false }, "ok, não")));
}

#[test]
fn vm74_unrecognised_destructive_rule_takes_accept_only() {
    // a dotted rule id this build does not know is asked as a destructive question: accept only
    for rule in ["mv.overwrite", "truncate.file", "shell.unparsed"] {
        let ask = ask_for_rule(rule).expect("a dotted rule is asked");
        assert_eq!(ask, Ask::Destructive, "{rule}");
        assert_eq!(judged(ask, "accept"), Verdict::Allow(Pick::Once), "{rule}");
        for never in ["yes", "allow", "allow once", "allow for this session", "ok"] {
            assert!(
                !matches!(judged(ask, never), Verdict::Allow(_)),
                "{never} must not allow {rule}"
            );
        }
    }
    // a word without a dot is not a rule: no destructive question for it
    assert_eq!(ask_for_rule("read"), None);
}

#[test]
fn vm74_rules_map_to_their_question() {
    for rule in [
        "rm.remote-home-root-or-system",
        "rm.recursive-force-root-or-home",
        "rm.recursive-force-cwd-self",
        "find.delete",
        "shred.target",
        "git.reset-hard",
        "git.clean-force",
        "git.push-force",
        "git.reset-merge",
        "xargs.rm-recursive-force-dynamic",
        "dd.device-write",
        "redirect.block-device",
        "kill.all-processes",
    ] {
        assert_eq!(ask_for_rule(rule), Some(Ask::Destructive), "{rule}");
    }
    assert_eq!(ask_for_rule("secret.file"), Some(Ask::SecretThirdTry));
    assert_eq!(ask_for_rule("secret.dump-environment"), Some(Ask::SecretThirdTry));
    assert_eq!(ask_for_rule("read"), None);
}

#[test]
fn vm80_secret_third_try_allow_once_or_accept_no_session() {
    let secret = Ask::SecretThirdTry;
    assert_eq!(judged(secret, "allow once"), Verdict::Allow(Pick::Once));
    assert_eq!(judged(secret, "accept"), Verdict::Allow(Pick::Once));
    assert_eq!(judged(secret, "no"), Verdict::Deny);
    assert_eq!(judged(secret, "reject"), Verdict::Deny);
    assert_eq!(judged(secret, "stop"), Verdict::Deny);
    assert_eq!(judged(secret, "cancel"), Verdict::Deny);
    assert!(is_reask(&judged(secret, "allow")));
    assert!(is_reask(&judged(secret, "yes")));
    assert!(is_reask(&judged(secret, "accept, no")));
    // no session grant, whatever is said
    assert!(is_reask(&judged(secret, "allow for this session")));
    assert_eq!(say_line(&set_for(secret)), "accept, or reject");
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
