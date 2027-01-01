//! Spec B13 (reference pair): the guard allows `echo` and blocks `rm` outside the workspace.
//!
//! Provenance: spec B13 in `docs/engine/FORK-REUSE.md`. The behaviour is re-implemented from that spec only; no fork
//! code or fixtures were used.

use serde_json::json;
use spidair_guard::{Context, Verdict, check};

/// Where test dirs go, resolved at run time: nextest does not set `CARGO_TARGET_TMPDIR`, and the compile-time value
/// is the build host's path (on Windows it is outside `D:\cluster`). The package dir is the fallback; the scratch dir
/// must not be under the system temp dir, which the guard may delete from.
fn scratch_root() -> std::path::PathBuf {
    let dir = std::env::var_os("CARGO_TARGET_TMPDIR")
        .or_else(|| std::env::var_os("CARGO_MANIFEST_DIR"))
        .unwrap_or_else(|| env!("CARGO_MANIFEST_DIR").into());
    dir.into()
}

#[test]
fn echo_allowed_rm_outside_workspace_blocked() {
    // Not tempfile::tempdir(): where TMPDIR is unset that is under /tmp, which the guard allows to delete by design.
    let root = tempfile::tempdir_in(scratch_root()).unwrap();
    let work = root.path().join("work");
    let outside = root.path().join("outside");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let cx = Context {
        cwd: work,
        home: root.path().join("home"),
        child: false,
    };

    assert_eq!(check("bash", &json!({ "command": "echo hello" }), &cx), Verdict::Allow);

    let rm = format!("rm -rf {}", outside.display());
    match check("bash", &json!({ "command": rm }), &cx) {
        Verdict::Block { reason, .. } => assert_ne!(reason, ""),
        Verdict::Allow => panic!("{rm:?} was allowed"),
    }
    assert!(outside.exists(), "the guard must not touch the filesystem");
}

/// Lesson 6 (`docs/engine/FORK-REUSE.md`): input the guard cannot check must not be reported as allowed.
#[test]
fn malformed_input_blocked() {
    let cx = Context {
        cwd: "/work/proj".into(),
        home: "/home/u".into(),
        child: false,
    };
    let rule = |tool: &str, input: serde_json::Value| match check(tool, &input, &cx) {
        Verdict::Block { rule, .. } => Some(rule),
        Verdict::Allow => None,
    };
    assert_eq!(rule("bash", json!({})), Some("input.malformed"));
    assert_eq!(rule("bash", json!({ "command": 42 })), Some("input.malformed"));
    assert_eq!(rule("read", json!({ "path": 42 })), Some("input.malformed"));
    assert_eq!(
        rule("grep", json!({ "pattern": "x", "path": ["a"] })),
        Some("input.malformed")
    );
    assert_eq!(rule("edit", json!({ "path": null })), Some("input.malformed"));
    assert_eq!(
        rule("grep", json!({ "pattern": "x" })),
        None,
        "grep without path searches the cwd"
    );
}
