//! Phrase matching and routing: VM-60 (whole utterance), VM-61 to VM-65 (control phrases), VM-67 (navigation phrases),
//! and the built-in descriptions (design 9.4).

use ext_voice::{Control, PhraseRegistry, Route, builtins, match_control, normalise, open_phrase, route};

#[test]
fn normalise_lowers_case_drops_punctuation_and_collapses_spaces() {
    assert_eq!(normalise("  Stop,   the   SERVER! "), "stop the server");
    assert_eq!(normalise("It's done"), "its done");
    assert_eq!(normalise("NÃO!"), "não");
    assert_eq!(normalise("!!!"), "");
}

#[test]
fn vm60_control_phrase_must_match_the_whole_utterance() {
    assert_eq!(match_control("Stop."), Some(Control::Stop));
    assert_eq!(match_control("I'm reading"), Some(Control::Quiet));
    assert_eq!(match_control("just tell me when it's done"), Some(Control::WorkQuietly));
    assert_eq!(match_control("stop the server"), None);
    assert_eq!(match_control("please stop"), None);
}

#[test]
fn vm60_a_control_word_inside_a_sentence_is_a_prompt() {
    let phrases = PhraseRegistry::new();
    assert_eq!(
        route("stop the server", &phrases),
        Route::Prompt("stop the server".into())
    );
}

#[test]
fn portuguese_and_punctuation_only_input_is_a_prompt_not_a_control() {
    let phrases = PhraseRegistry::new();
    for text in ["pare", "não", "Ok, não", "!!!", "ção ção ção"] {
        assert_eq!(route(text, &phrases), Route::Prompt(text.into()), "{text:?}");
    }
}

#[test]
fn vm67_open_and_show_phrases_name_a_view_in_at_most_four_words() {
    assert_eq!(open_phrase("open files"), Some("files".into()));
    assert_eq!(open_phrase("Show the git tab."), Some("git".into()));
    assert_eq!(open_phrase("open the calendar"), Some("calendar".into()));
    assert_eq!(open_phrase("open the big report about the release"), None);
    assert_eq!(open_phrase("show"), None);
    assert_eq!(open_phrase("reopen files"), None);
}

#[test]
fn routing_sends_navigation_and_prompts_to_their_own_routes() {
    let phrases = PhraseRegistry::new();
    assert_eq!(route("open files", &phrases), Route::Navigate("files".into()));
    assert_eq!(route("stop", &phrases), Route::Control(Control::Stop));
    assert_eq!(
        route("check the failing pods in staging", &phrases),
        Route::Prompt("check the failing pods in staging".into())
    );
}

#[test]
fn every_builtin_phrase_has_a_description() {
    let all = builtins();
    assert!(all.len() >= 15, "control and navigation phrases: {}", all.len());
    for builtin in &all {
        assert!(
            !builtin.description.trim().is_empty(),
            "{:?} has no description",
            builtin.phrase
        );
    }
    let phrases: Vec<&str> = all.iter().map(|b| b.phrase.as_str()).collect();
    for phrase in [
        "stop",
        "cancel that",
        "never mind",
        "what are you doing",
        "faster",
        "show git",
        "open files",
    ] {
        assert!(phrases.contains(&phrase), "{phrase:?} is a built-in phrase");
    }
}
