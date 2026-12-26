//! Skill loading, matching and injection through the public API, on temp dirs and the shipped cluster skills. The cases
//! are the Node skill-inject tests (`extensions/skill-inject/{match,index}.test.ts`).

#![expect(
    clippy::expect_used,
    reason = "fixture setup panics on failure; tests are not library code"
)]

use std::fs;
use std::path::{Path, PathBuf};

use spidair_skills::{Skill, best_match, injection, load_skills};
use tempfile::TempDir;

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

const CLUSTER: &str = "---\nname: cluster-access\ndescription: Reach cluster nodes with kubectl, SSH, sudo and k3s API tokens.\ntriggers: [\"kubectl\", \"k3s api\"]\n---\nFixture body line.\n";
const CLUSTER_PROMPT: &str = "Reach cluster nodes with kubectl, SSH, sudo and k3s API tokens.";

/// The cluster skills, copied from the repo's `skills-cluster` into the crate (the eb build host ships only `engine/`).
fn shipped_dir() -> PathBuf {
    Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
        .join("tests/fixtures/skills-cluster")
}

/// Unrelated skills. BM25 idf depends on corpus size, so a one-skill roster never reaches the threshold (as in Node).
fn add_fillers(root: &Path) {
    let topics = [
        "gardening tomatoes basil",
        "baking sourdough bread",
        "knitting wool scarves",
        "watercolor landscapes",
        "birdwatching at dawn",
        "chess openings tactics",
        "bicycle repair tires",
        "cheese making dairy",
    ];
    for (i, topic) in topics.iter().enumerate() {
        write(
            root,
            &format!("filler-{i}/SKILL.md"),
            &format!("---\nname: filler-{i}\ndescription: Notes on {topic}.\n---\nFiller\n"),
        );
    }
}

fn names(skills: &[Skill]) -> Vec<&str> {
    skills.iter().map(|s| s.name.as_str()).collect()
}

#[test]
fn loads_nested_skills_and_skips_leaves_hidden_and_invalid_files() {
    let dir = TempDir::new().expect("tmp");
    write(dir.path(), "a/SKILL.md", CLUSTER);
    write(
        dir.path(),
        "group/b/SKILL.md",
        "---\ndescription: Second skill.\n---\nB body\n",
    );
    write(
        dir.path(),
        "group/b/nested/SKILL.md",
        "---\nname: nested\ndescription: Not loaded, b is a leaf.\n---\n",
    );
    write(
        dir.path(),
        ".hidden/SKILL.md",
        "---\nname: hidden\ndescription: Dot folder.\n---\n",
    );
    write(
        dir.path(),
        "node_modules/x/SKILL.md",
        "---\nname: deps\ndescription: Dependency.\n---\n",
    );
    write(
        dir.path(),
        "no-desc/SKILL.md",
        "---\nname: no-desc\n---\nNo description.\n",
    );
    write(
        dir.path(),
        "empty-desc/SKILL.md",
        "---\nname: empty\ndescription:   \n---\n",
    );
    write(
        dir.path(),
        "bad-yaml/SKILL.md",
        "---\nname: [unclosed\ndescription: Broken YAML.\n---\n",
    );
    write(
        dir.path(),
        "numeric-desc/SKILL.md",
        "---\nname: numeric\ndescription: 42\n---\n",
    );
    write(dir.path(), "plain/SKILL.md", "no frontmatter at all\n");
    fs::create_dir_all(dir.path().join("broken")).expect("mkdir");
    fs::write(dir.path().join("broken/SKILL.md"), [0xff, 0xfe, 0x00]).expect("write");

    let skills = load_skills(&[dir.path().to_path_buf()]);
    assert_eq!(names(&skills), vec!["cluster-access", "b"]);
    let b = &skills[1];
    assert_eq!(b.description, "Second skill.");
    assert_eq!(b.body, "B body\n");
    assert!(b.path.ends_with("group/b/SKILL.md"));
}

#[test]
fn root_markdown_files_are_skills_only_directly_in_the_skill_dir() {
    let dir = TempDir::new().expect("tmp");
    write(
        dir.path(),
        "top.md",
        "---\nname: top-level\ndescription: A root file skill.\n---\nTop body\n",
    );
    write(
        dir.path(),
        "plain.md",
        "---\ndescription: Named after its folder.\n---\n",
    );
    write(dir.path(), "readme.md", "# no frontmatter, no description\n");
    write(dir.path(), ".hidden.md", "---\ndescription: Dot file.\n---\n");
    write(
        dir.path(),
        "group/inner.md",
        "---\ndescription: Not a root file.\n---\n",
    );

    let skills = load_skills(&[dir.path().to_path_buf()]);
    // A root file without a name is named after the folder that holds it (Pi's fallback).
    let folder = dir.path().file_name().and_then(|n| n.to_str()).expect("folder name");
    assert_eq!(names(&skills), vec![folder, "top-level"], "entries load in name order");
    assert_eq!(skills[1].body, "Top body\n");
}

#[test]
fn a_skill_md_stops_the_walk_of_its_folder() {
    let dir = TempDir::new().expect("tmp");
    write(dir.path(), "solo/SKILL.md", "---\nname: no-desc\n---\n");
    write(
        dir.path(),
        "solo/other.md",
        "---\ndescription: Ignored because the folder has a SKILL file.\n---\n",
    );
    write(
        dir.path(),
        "solo/sub/SKILL.md",
        "---\nname: sub\ndescription: Also ignored.\n---\n",
    );
    assert_eq!(load_skills(&[dir.path().join("solo")]), Vec::new());
}

#[test]
fn missing_and_unreadable_dirs_give_no_skills_without_panicking() {
    let dir = TempDir::new().expect("tmp");
    let missing = dir.path().join("nope");
    assert_eq!(load_skills(&[missing]), Vec::new());
    assert_eq!(load_skills(&[]), Vec::new());
    // A path that is there and cannot be listed: a file where a folder is expected.
    let file = dir.path().join("a-file");
    fs::write(&file, "x").expect("write");
    assert_eq!(load_skills(&[file]), Vec::new());
}

#[test]
fn earlier_directory_wins_a_name_collision() {
    let user = TempDir::new().expect("tmp");
    let cluster = TempDir::new().expect("tmp");
    write(
        user.path(),
        "x/SKILL.md",
        "---\nname: same\ndescription: From the user folder.\n---\n",
    );
    write(
        cluster.path(),
        "y/SKILL.md",
        "---\nname: same\ndescription: From cluster.\n---\n",
    );
    write(
        cluster.path(),
        "z/SKILL.md",
        "---\nname: other\ndescription: Only cluster.\n---\n",
    );
    let skills = load_skills(&[user.path().to_path_buf(), cluster.path().to_path_buf()]);
    assert_eq!(names(&skills), vec!["same", "other"]);
    assert_eq!(skills[0].description, "From the user folder.");
}

#[test]
fn a_symlink_loop_terminates() {
    let dir = TempDir::new().expect("tmp");
    write(dir.path(), "a/SKILL.md", CLUSTER);
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path(), dir.path().join("a/loop")).expect("symlink");
    assert_eq!(names(&load_skills(&[dir.path().to_path_buf()])), vec!["cluster-access"]);
}

#[test]
fn matching_prompt_gets_the_body_text_and_a_plain_prompt_gets_nothing() {
    let dir = TempDir::new().expect("tmp");
    write(dir.path(), "cluster/SKILL.md", CLUSTER);
    add_fillers(dir.path());
    let skills = load_skills(&[dir.path().to_path_buf()]);

    let injected = injection(CLUSTER_PROMPT, &skills).expect("a match");
    let file = skills[0].path.display().to_string();
    assert_eq!(injected.skill, "cluster-access");
    assert_eq!(
        injected.text,
        format!(
            "Skill \"cluster-access\" matches this request. Follow it where it applies.\nFile: {file}\n\nFixture body line."
        )
    );
    assert_eq!(
        best_match(CLUSTER_PROMPT, &skills).map(|s| s.name.as_str()),
        Some("cluster-access")
    );

    assert_eq!(
        injection("Refactor the parser function to remove the duplicated branch.", &skills),
        None
    );
    assert!(best_match("Write a unit test for the date formatter.", &skills).is_none());
}

#[test]
fn hidden_skills_are_never_matched() {
    let dir = TempDir::new().expect("tmp");
    let hidden = CLUSTER.replace("triggers:", "disable-model-invocation: true\ntriggers:");
    write(dir.path(), "cluster/SKILL.md", &hidden);
    add_fillers(dir.path());
    let skills = load_skills(&[dir.path().to_path_buf()]);
    assert_eq!(skills.len(), 9, "hidden skills still load, only matching skips them");
    assert!(best_match(CLUSTER_PROMPT, &skills).is_none());
    assert_eq!(injection(CLUSTER_PROMPT, &skills), None);
}

#[test]
fn the_best_of_several_skills_wins() {
    let dir = TempDir::new().expect("tmp");
    write(dir.path(), "cluster/SKILL.md", CLUSTER);
    write(
        dir.path(),
        "crypto/SKILL.md",
        "---\nname: crypto-policy\ndescription: Post-quantum cryptography rules for key exchange and signatures.\ntriggers: [\"tls\"]\n---\nCrypto body\n",
    );
    add_fillers(dir.path());
    let skills = load_skills(&[dir.path().to_path_buf()]);
    let hit = best_match(
        "Post-quantum cryptography policy: which TLS key exchange and signatures?",
        &skills,
    );
    assert_eq!(hit.map(|s| s.name.as_str()), Some("crypto-policy"));
}

#[test]
fn long_bodies_are_cut_with_a_footer_naming_the_file() {
    let dir = TempDir::new().expect("tmp");
    let long_body = "a line of text that repeats\n".repeat(400);
    write(
        dir.path(),
        "big/SKILL.md",
        &format!(
            "---\nname: big\ndescription: Reach cluster nodes with kubectl and k3s API tokens.\ntriggers: [\"kubectl\"]\n---\n{long_body}"
        ),
    );
    add_fillers(dir.path());
    let skills = load_skills(&[dir.path().to_path_buf()]);
    let prompt = "Reach cluster nodes with kubectl and k3s API tokens.";
    let text = injection(prompt, &skills).expect("a match").text;
    assert!(
        text.encode_utf16().count() <= 4680,
        "the cap counts the header and the footer"
    );
    assert!(text.ends_with(&format!(
        "[cut at 1200 tokens. Full file: {}]",
        skills[0].path.display()
    )));
}

#[test]
fn multibyte_bodies_are_cut_on_char_boundaries() {
    let dir = TempDir::new().expect("tmp");
    let body = "é".repeat(6000);
    write(
        dir.path(),
        "u/SKILL.md",
        &format!(
            "---\nname: uni\ndescription: Reach cluster nodes with kubectl and k3s API tokens.\ntriggers: [\"kubectl\"]\n---\n{body}"
        ),
    );
    add_fillers(dir.path());
    let skills = load_skills(&[dir.path().to_path_buf()]);
    let text = injection("kubectl cluster nodes k3s API tokens", &skills)
        .expect("a match")
        .text;
    assert!(text.contains("Skill \"uni\" matches"));
    assert!(text.contains("[cut at 1200 tokens. Full file: "));
}

#[test]
fn paths_round_trip_through_the_skill_struct() {
    let dir = TempDir::new().expect("tmp");
    write(dir.path(), "cluster/SKILL.md", CLUSTER);
    let skills = load_skills(&[PathBuf::from(dir.path())]);
    assert_eq!(skills[0].path, dir.path().join("cluster/SKILL.md"));
}

// The labelled set from match.test.ts, written before the Node test ran. Each positive names the cluster skill it
// should match.
const POSITIVE: [(&str, &str); 20] = [
    (
        "Run kubectl get pods against the k3s API from this machine.",
        "cluster-access",
    ),
    (
        "How do I ssh into the worker node and use sudo there?",
        "cluster-access",
    ),
    (
        "The WireGuard tunnel is down, so check the k3s API token next.",
        "cluster-access",
    ),
    ("Which node should the new Ollama workload run on?", "cluster-topology"),
    (
        "List the namespaces and the CronJobs in the cluster layout.",
        "cluster-topology",
    ),
    (
        "I am adding a crypto library, which key exchange should it use?",
        "crypto-policy",
    ),
    (
        "Choose a signature algorithm for the post-quantum signing service.",
        "crypto-policy",
    ),
    ("Deploy the containerized app to k3s with podman.", "deploying-apps"),
    (
        "Roll out the new release of the app to the cluster registry.",
        "deploying-apps",
    ),
    (
        "Edit the manifests in the gitops repo and commit the change.",
        "gitops-workflow",
    ),
    (
        "Sync the ArgoCD app once the pre-commit gate passes.",
        "gitops-workflow",
    ),
    (
        "What is in the ops-folder12 workspace and where are the runbooks?",
        "cluster-overview",
    ),
    (
        "Orient me in this repo: which script runs the backup?",
        "cluster-overview",
    ),
    (
        "Add a hostname route in nginx-proxy-manager for the new service.",
        "ingress-npm",
    ),
    ("Expose the internal endpoint port through the LAN ACL.", "ingress-npm"),
    (
        "Before you report, verify the live state and write the report in English.",
        "working-style",
    ),
    ("Give me an honest assessment of the working setup.", "working-style"),
    (
        "Check the cluster-access permission boundaries before I use sudo.",
        "cluster-access",
    ),
    ("Ship this app to the cluster registry.", "deploying-apps"),
    (
        "Which cryptography policy applies when I configure key negotiation?",
        "crypto-policy",
    ),
];

// Coding prompts that need no skill, plus near misses ("crypto-js", "deploy a button", "node stream").
const NEGATIVE: [&str; 20] = [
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
    "Deploy the new button component to the storybook page.",
    "Explain how the crypto-js library encodes base64 strings.",
    "Profile the hot loop and reduce allocations in the encoder.",
    "Explain the difference between a mutex and a semaphore in one paragraph.",
    "Sync the scroll position of the two panels in the editor.",
    "Explain how a node stream handles backpressure in this function.",
    "Write the changelog entry for the parser fix.",
];

#[test]
fn shipped_skills_match_like_the_node_test_recall_and_false_activation() {
    let skills = load_skills(&[shipped_dir()]);
    assert_eq!(skills.len(), 8, "the eight cluster skills load");
    let correct = POSITIVE
        .iter()
        .filter(|(prompt, want)| best_match(prompt, &skills).is_some_and(|s| s.name == *want))
        .count();
    // Node injects 9 of the 20 labelled prompts (its test records the misses without a threshold on recall).
    assert_eq!(correct, 9, "same recall as the Node skill-inject matcher");
    let falsely = NEGATIVE
        .iter()
        .filter(|prompt| best_match(prompt, &skills).is_some())
        .count();
    assert_eq!(falsely, 0, "no false activation on the coding prompts");
}
