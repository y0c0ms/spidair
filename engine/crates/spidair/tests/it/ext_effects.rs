//! `spidair ext install` prints only its summary: the converter's JSON report is captured, not streamed to stdout.
//! Runs the built binary on the fixture with the real Node converter. Skips with a printed reason when `node` or the
//! converter's pinned TypeScript is missing. The effect rules (`run_process`, notes) are unit tests in `ext_effects.rs`.

use crate::support::IsolateState;
use std::path::{Path, PathBuf};
use std::process::Command;

fn converter() -> PathBuf {
    Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
        .join("../../tools/ext-port/port.mjs")
}

fn fixture() -> PathBuf {
    Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
        .join("tests/fixtures/ext-install/hello-ext")
}

#[test]
fn install_prints_the_summary_and_not_the_converter_report() {
    if !converter()
        .with_file_name("node_modules/typescript/package.json")
        .is_file()
    {
        eprintln!("SKIP ext_effects: TypeScript missing; run `npm install` in engine/tools/ext-port");
        return;
    }
    let node = Command::new("node").arg("--version").output();
    if !node.is_ok_and(|o| o.status.success()) {
        eprintln!("SKIP ext_effects: `node` is not on PATH (install Node 20+)");
        return;
    }
    let root = tempfile::tempdir().expect("tempdir");
    let extensions = root.path().join("extensions");
    let home = root.path().join("home");
    std::fs::create_dir_all(&extensions).expect("extensions dir");
    std::fs::create_dir_all(&home).expect("home dir");
    let out = Command::new(
        &*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()),
    )
    .args(["ext", "install"])
    .arg(fixture())
    .env("SPIDAIR_EXTENSIONS_DIR", &extensions)
    .env("SPIDAIR_AGENT_DIR", home.join("agent"))
    .env("HOME", &home)
    .isolate_state(&home)
    .env("SPIDAIR_EXT_PORT_TOOL", converter())
    .env_remove("SPIDAIR_CODING_AGENT_DIR")
    .output()
    .expect("run spidair");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.starts_with("installed hello-ext into"), "{stdout}");
    assert!(stdout.contains("next steps:"), "{stdout}");
    // The converter's report is a JSON object with these keys; none of them may reach stdout.
    assert!(!stdout.contains("todoLinesAll") && !stdout.contains('{'), "{stdout}");
    assert!(extensions.join("hello-ext/report.json").is_file(), "{stderr}");
}
