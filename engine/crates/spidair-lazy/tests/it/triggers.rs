//! The labelled trigger set of Node `triggers.test.ts`, run through the registry: each positive prompt loads its
//! bundle, and the coding prompts load nothing. `triggers.rs` is frozen with this set.

use spidair_lazy::{Bundle, Registry, STANDARD_BUNDLES};

use crate::support::Fake;

const POSITIVE: &[(&str, &str)] = &[
    ("Use a subagent to review this diff independently.", "subagent"),
    ("Delegate the schema check to a specialist agent.", "subagent"),
    ("Fork a run that tests the migration in isolation.", "subagent"),
    (
        "I want an independent review of this pull request from another agent.",
        "subagent",
    ),
    ("Spin up a subagent for the docs pass.", "subagent"),
    (
        "Delegate the task of renaming the config keys to a helper run.",
        "subagent",
    ),
    ("Supervise the child runs and report how each one is doing.", "subagent"),
    ("Reply to the child run that is waiting on approval.", "subagent"),
    ("Start a background job for the build and check it later.", "subagent"),
    ("Check on the background task we started earlier.", "subagent"),
    ("What is the supervisor waiting for right now?", "subagent"),
    ("Search the web for the current Node.js LTS version.", "web"),
    ("Look online for news about the release date.", "web"),
    ("Fetch this webpage and summarize the pricing table.", "web"),
    ("Check the source for this claim before we rely on it.", "web"),
    ("Show me the saved search results from the last run.", "web"),
    ("Cite the source for the retry limit in that RFC.", "web"),
    ("Connect to the GitHub MCP server and list open issues.", "mcp"),
    (
        "Use the database connector through MCP to run a query on staging.",
        "mcp",
    ),
    (
        "Which model context protocol tools does the staging server expose?",
        "mcp",
    ),
    (
        "What did we decide about the database migration in an earlier session?",
        "vcc_recall",
    ),
    ("Recall the naming decision from the previous session.", "vcc_recall"),
    ("Remember what we agreed before compaction dropped it.", "vcc_recall"),
    (
        "Look at this screenshot and tell me what the error dialog says.",
        "describe_image",
    ),
    ("Describe this photo of the router label.", "describe_image"),
    ("Analyze this image file and list the labels in it.", "describe_image"),
    ("Describe the image attached to the bug report.", "describe_image"),
    ("Does the vision model read the numbers on this jpg?", "describe_image"),
];

/// Coding prompts that need no dormant tool. Includes near misses: "image", "png", "search the codebase", "remember to".
const NEGATIVE: &[&str] = &[
    "Refactor the parser function to remove the duplicated branch.",
    "Write a unit test for the date formatter.",
    "Rename the variable userId to accountId across the module.",
    "Why is this loop not terminating? Look at the counter update.",
    "Add a timeout to the HTTP client in lib/net.ts.",
    "Explain what this regex matches and simplify it.",
    "Fix the off-by-one error in the pagination helper.",
    "Update the README install section for the new flag.",
    "Make the config loader return defaults when the file is missing.",
    "Run the linter and fix the reported warnings in utils.",
    "Convert this callback code to async and await.",
    "The build fails with a type error in routes.ts, please fix it.",
    "Add input validation to the create-user endpoint.",
    "Deploy the new image to the staging namespace.",
    "Search the codebase for every call to parseConfig and list the files.",
    "Remember to keep the public API stable when you rename this.",
    "Delegate nothing here; just fix the failing assertion in parser.test.ts.",
    "What does the reducer do when the action type is unknown?",
    "Create a migration that adds an index on created_at.",
    "Show the git diff for the last commit and summarize it.",
    "Profile the hot loop and reduce allocations in the encoder.",
    "Explain the difference between a mutex and a semaphore in one paragraph.",
    "The web app login form double-submits; fix the handler.",
    "Read the page of the spec about pagination, then implement the helper.",
    "Check the types in the store module before the refactor.",
    "Why does the png encoder in tools/ use a fixed buffer?",
];

/// The bundle ids a prompt loads, through a fresh registry of the standard bundles.
fn loads(prompt: &str) -> Vec<String> {
    let bundles = STANDARD_BUNDLES
        .iter()
        .filter_map(|standard| Bundle::standard(standard.id, vec![Fake::arc("t", "a tool")]))
        .collect();
    let registry = Registry::new(Vec::new(), bundles, None);
    registry.on_prompt(prompt);
    registry.loaded_bundles()
}

#[test]
fn the_labelled_set_has_at_least_twenty_positives_and_twenty_negatives() {
    assert!(POSITIVE.len() >= 20);
    assert!(NEGATIVE.len() >= 20);
}

#[test]
fn every_positive_loads_its_bundle() {
    let missed: Vec<&str> = POSITIVE
        .iter()
        .filter(|(prompt, id)| !loads(prompt).iter().any(|b| b == id))
        .map(|(p, _)| *p)
        .collect();
    assert_eq!(missed, Vec::<&str>::new());
}

/// Negatives that load a bundle today and should not: "png" in a prompt about an encoder (the phrase is there for pasted
/// screenshots), and "web" in "web app" (the engine takes a bundle's id as a phrase of its own, which Node's list did not).
const KNOWN_FALSE_LOADS: [&str; 2] = [
    "The web app login form double-submits; fix the handler.",
    "Why does the png encoder in tools/ use a fixed buffer?",
];

/// Node's labelled test reports the false activations of the negatives without asserting none. A fix of a known one passes;
/// a new one fails.
#[test]
fn only_the_two_known_negatives_load_a_bundle() {
    let falsely: Vec<&str> = NEGATIVE
        .iter()
        .copied()
        .filter(|prompt| !loads(prompt).is_empty() && !KNOWN_FALSE_LOADS.contains(prompt))
        .collect();
    assert_eq!(falsely, Vec::<&str>::new());
}
