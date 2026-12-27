//! `spidair ext install` and `spidair ext build` as the built binary, with the user extensions dir in a temp dir.
//! The converter test needs Node 20+ and the converter's TypeScript (`npm install` in `engine/tools/ext-port`); it is
//! `#[ignore]` and prints SKIP when either is missing: run it with `--run-ignored all`.

use crate::support::IsolateState;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Sandbox {
    _root: tempfile::TempDir,
    extensions: PathBuf,
    home: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let root = ok(tempfile::tempdir());
        let base = root.path().to_path_buf();
        let sandbox = Self {
            extensions: base.join("extensions"),
            home: base.join("home"),
            _root: root,
        };
        ok(fs::create_dir_all(&sandbox.extensions));
        ok(fs::create_dir_all(&sandbox.home));
        sandbox
    }

    fn run(&self, args: &[&str], tool: Option<&Path>) -> Output {
        let mut cmd = Command::new(
            &*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()),
        );
        cmd.args(args)
            .env("SPIDAIR_EXTENSIONS_DIR", &self.extensions)
            .env("SPIDAIR_AGENT_DIR", self.home.join("agent"))
            .env("HOME", &self.home)
            .isolate_state(&self.home)
            .env_remove("SPIDAIR_CODING_AGENT_DIR");
        match tool {
            Some(tool) => cmd.env("SPIDAIR_EXT_PORT_TOOL", tool),
            None => cmd.env_remove("SPIDAIR_EXT_PORT_TOOL"),
        };
        ok(cmd.output())
    }
}

/// The value of `result`, or a panic naming the error (helpers are not `#[test]` fns, so no `unwrap`).
fn ok<T, E: std::fmt::Debug>(result: Result<T, E>) -> T {
    result.unwrap_or_else(|e| panic!("{e:?}"))
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn fixture() -> PathBuf {
    Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
        .join("tests/fixtures/ext-install/hello-ext")
}

fn converter() -> PathBuf {
    Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
        .join("../../tools/ext-port/port.mjs")
}

#[test]
fn an_npm_name_is_not_supported_yet() {
    let sb = Sandbox::new();
    let out = sb.run(&["ext", "install", "@scope/some-ext"], None);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("npm install not supported yet, use a path"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn a_directory_without_index_ts_is_refused() {
    let sb = Sandbox::new();
    let dir = sb.home.join("empty-ext");
    ok(fs::create_dir_all(&dir));
    let out = sb.run(&["ext", "install", &dir.display().to_string()], None);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("no index.ts"), "{}", stderr(&out));
    assert!(!sb.extensions.join("empty-ext").exists(), "nothing is written");
}

#[test]
fn an_installed_id_is_not_overwritten() {
    let sb = Sandbox::new();
    let target = sb.extensions.join("hello-ext");
    ok(fs::create_dir_all(&target));
    ok(fs::write(target.join("Cargo.toml"), "hand-finished"));
    let out = sb.run(&["ext", "install", &fixture().display().to_string()], None);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("already exists"), "{}", stderr(&out));
    assert_eq!(ok(fs::read_to_string(target.join("Cargo.toml"))), "hand-finished");
}

#[test]
#[ignore = "needs Node 20+ and `npm install` in engine/tools/ext-port; run with --run-ignored all"]
fn install_converts_the_fixture_and_lists_the_todos() {
    if !converter()
        .with_file_name("node_modules/typescript/package.json")
        .is_file()
    {
        eprintln!("SKIP ext install: TypeScript missing; run `npm install` in engine/tools/ext-port");
        return;
    }
    let node = Command::new("node").arg("--version").output();
    if !node.is_ok_and(|o| o.status.success()) {
        eprintln!("SKIP ext install: `node` is not on PATH (install Node 20+)");
        return;
    }
    let sb = Sandbox::new();
    let out = sb.run(
        &["ext", "install", &fixture().display().to_string()],
        Some(&converter()),
    );
    assert!(out.status.success(), "{}\n{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("installed hello-ext into"), "{text}");
    assert!(text.contains("TODO(port):"), "{text}");
    assert!(
        text.contains("next steps:") && text.contains("spidair ext build"),
        "{text}"
    );
    let dir = sb.extensions.join("hello-ext");
    let manifest = ok(fs::read_to_string(dir.join("extension.toml")));
    assert!(
        manifest.contains("id = \"hello-ext\"") && manifest.contains("default_on = false"),
        "{manifest}"
    );
    assert!(manifest.contains("api = \"^1\""), "{manifest}");
    assert!(dir.join("Cargo.toml").is_file() && dir.join("src/lib.rs").is_file());
    assert!(dir.join("report.json").is_file());
    let finish = sb.run(
        &["ext", "install", &fixture().display().to_string(), "--finish"],
        Some(&converter()),
    );
    // the second run refuses (the id exists); the prompt test is the unit test in ext_install
    assert!(!finish.status.success());
}
