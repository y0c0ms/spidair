//! YAML block lists and block text in agent files, and an external-CLI file in a folder.

use crate::agents::{discover, parse};

#[test]
fn a_yaml_block_list_is_read_as_the_tools() {
    let def = parse(
        "---\nname: helper\ndescription: d\ntools:\n  - read\n  - bash\n---\nbody\n",
        None,
    )
    .expect("parses");
    assert_eq!(def.tools, Some(vec!["read".to_owned(), "bash".to_owned()]));
}

#[test]
fn block_text_is_refused_with_a_message() {
    for marker in [">", "|", ">-", "|-"] {
        let text = format!("---\nname: helper\ndescription: {marker}\n  one line\n---\nbody\n");
        let err = parse(&text, None).expect_err("block text is not read").to_string();
        assert!(err.contains("block text"), "{marker}: {err}");
    }
}

#[test]
fn a_folder_file_with_a_runner_is_not_offered() {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join(".spidair/agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("claude-code.md"),
        "---\nname: claude-code\ndescription: d\nrunner:\n  type: external-cli\n---\nbody\n",
    )
    .unwrap();
    let (defs, errors) = discover(&[agents]);
    assert!(defs.iter().all(|d| d.name != "claude-code"), "not offered as a child");
    let text = errors.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n");
    assert!(text.contains("claude-code") && text.contains("external-cli"), "{text}");
}

#[test]
fn a_yaml_block_list_works_for_aliases_too() {
    let def = parse(
        "---\nname: helper\ndescription: d\naliases:\n  - h\n  - help\n---\nbody\n",
        None,
    )
    .expect("parses");
    assert_eq!(def.aliases, ["h", "help"]);
}
