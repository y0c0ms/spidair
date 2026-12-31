//! The paths of Git Bash on Windows: the guard judges the file that the shell opens, however it is written.
#![cfg(windows)]

use serde_json::json;
use spidair_guard::{Context, Verdict, check};

fn rule(tool: &str, input: &serde_json::Value) -> Option<&'static str> {
    let cx = Context {
        cwd: r"C:\work\proj".into(),
        home: r"C:\Users\u".into(),
        child: false,
    };
    match check(tool, input, &cx) {
        Verdict::Allow => None,
        Verdict::Block { rule, .. } => Some(rule),
    }
}

#[test]
fn a_delete_is_judged_by_the_folder_the_shell_opens() {
    let temp = spidair_types::path::shell_path("/tmp").replace('\\', "/");
    let outside = Some("rm.recursive-force-outside-cwd");
    for (command, want) in [
        ("rm -rf /tmp/x", None),
        ("cd /tmp/x && rm -rf y", None),
        ("rm -rf TEMP/x", None),
        ("rm -rf /tmp", outside),
        ("rm -rf TEMP", outside),
        ("rm -rf /tmp/../x", outside),
        ("rm -rf /tmp/../c/work/other", outside),
        ("cd /tmp && rm -rf ../x", outside),
        ("rm -rf /tmp/$X/../y", Some("rm.recursive-force-dynamic-target")),
        ("rm -rf /c/work/proj/build", None),
        ("rm -rf /c/work", outside),
        ("rm -rf /tmp/../c/Users/u", Some("rm.recursive-force-root-or-home")),
        ("rm -rf /c/Users", Some("rm.recursive-force-root-or-home")),
        ("rm -rf /c/work/proj/.git", Some("rm.git-metadata")),
        ("d=$(mktemp -d); rm -rf \"$d\"", None),
        (
            "d=$(mktemp -d); rm -rf \"$d\"/*",
            Some("rm.recursive-force-dynamic-target"),
        ),
    ] {
        let command = command.replace("TEMP", &temp);
        assert_eq!(rule("bash", &json!({ "command": command })), want, "{command}");
    }
}

#[test]
fn a_secret_of_the_home_is_one_in_every_spelling() {
    for path in [
        "~/.config/gh/hosts.yml",
        "/c/Users/u/.config/gh/hosts.yml",
        "/tmp/../c/Users/u/.config/gh/hosts.yml",
        "C:/Users/u/.config/gh/hosts.yml",
    ] {
        assert_eq!(rule("read", &json!({ "path": path })), Some("secret.file"), "{path}");
        let cat = json!({ "command": format!("cat {path}") });
        assert_eq!(rule("bash", &cat), Some("secret.file"), "{path}");
    }
}
