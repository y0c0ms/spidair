//! A first start without any credentials, in a pseudo-terminal: it asks whether to open the list of providers, a message is
//! not lost, and the first login gives the session its model.
#![cfg(unix)]

use std::time::Duration;

use serde_json::json;
use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{ENTER, ESC, Harness, user_texts, wait_for_requests};

const NO_KEYS: &[(&str, &str)] = &[
    ("ANTHROPIC_API_KEY", ""),
    ("OPENAI_API_KEY", ""),
    ("OPENCODE_API_KEY", ""),
    ("GEMINI_API_KEY", ""),
    ("OPENROUTER_API_KEY", ""),
    ("OMNIROUTE_API_KEY", ""),
];

#[test]
fn a_first_start_without_a_key_asks_and_goes_on_from_there() {
    let h = Harness::new(vec![Reply::Text("hello from the first answer".into())]);
    // The provider is known, nobody has signed in to it.
    let models = json!({"providers": {
        "anthropic": {"baseUrl": h.mock.base_url()},
        "anthropic-api": {"baseUrl": h.mock.base_url()},
    }});
    std::fs::write(h.agent.join("models.json"), models.to_string()).unwrap();
    std::fs::write(h.agent.join("settings.json"), "{}").unwrap();

    // A no leaves the prompt, and one line that names the command.
    let mut term = h.spawn_with(&[], NO_KEYS);
    term.wait_for("No provider is connected yet.");
    let screen = term.screen();
    assert!(!screen.contains("OpenRouter"), "no list without a yes:\n{screen}");
    term.send(ESC);
    term.wait_for("/login shows the list");
    let screen = term.screen();
    assert!(screen.contains("no-model"), "the footer names no model: {screen}");

    // A message is not lost: the same question, and a yes opens the list.
    term.type_line("say hello");
    term.wait_for("Yes, show the providers");
    // A question that comes while somebody types takes no keys for a second.
    std::thread::sleep(Duration::from_millis(1500));
    term.send(ENTER);
    term.wait_for("OpenRouter");
    assert!(h.mock.requests().is_empty(), "nothing was sent");
    term.send(ESC);
    term.wait_until_gone("OpenRouter");
    assert!(term.screen().contains("say hello"), "{}", term.screen());

    // The first key gives the session its model.
    for _ in 0.."say hello".len() {
        term.send(b"\x7f");
    }
    term.type_line("/login anthropic-api");
    term.wait_for("API key");
    term.type_text("sk-test-first");
    term.send(ENTER);
    // The key overlay closes once the provider is stored; the footer follows when the model is set.
    term.wait_until_gone("API key");
    term.wait_until_gone("no-model");
    term.wait_for("claude-");
    term.type_line("say hello");
    term.wait_for("hello from the first answer");
    let requests = wait_for_requests(&h.mock, 1);
    assert!(user_texts(&requests[0]).iter().any(|t| t.contains("say hello")));
    term.quit();
}

/// Nobody can be asked there: an error that names the command.
#[test]
fn print_mode_without_a_key_ends_with_the_command_to_run() {
    let h = Harness::new(vec![]);
    std::fs::write(h.agent.join("models.json"), "{}").unwrap();
    std::fs::write(h.agent.join("settings.json"), "{}").unwrap();
    let mut term = h.spawn_with(&["-p", "hi"], NO_KEYS);
    term.wait_for("no model has credentials");
    let _ = term.exit_code();
}
