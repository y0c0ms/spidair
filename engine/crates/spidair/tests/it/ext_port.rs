//! `spidair ext port` against the real Node converter (`engine/tools/ext-port/port.mjs`) on a tiny fake extension.
//! Skips with a printed reason when node or the tool's pinned TypeScript is missing.

use crate::support::IsolateState;
use std::path::Path;
use std::process::Command;

fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn converter_writes_src_lib_rs_for_a_fake_extension() {
    if !node_available() {
        eprintln!("SKIP ext_port: `node` is not on PATH (install Node 20+ to run this test)");
        return;
    }
    let tool_dir =
        Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
            .join("../../tools/ext-port");
    if !tool_dir.join("node_modules/typescript/package.json").is_file() {
        eprintln!(
            "SKIP ext_port: TypeScript missing; run `npm install` in {}",
            tool_dir.display()
        );
        return;
    }
    let work = tempfile::tempdir().unwrap();
    let ext = work.path().join("fake-ext");
    let out = work.path().join("out");
    std::fs::create_dir_all(&ext).unwrap();
    std::fs::write(
        ext.join("index.ts"),
        "export default function (pi: any) {\n  pi.on(\"session_start\", async () => {});\n}\n",
    )
    .unwrap();

    let result = Command::new(
        &*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()),
    )
    .args(["ext", "port"])
    .isolate_state(work.path())
    .arg(&ext)
    .arg("--out")
    .arg(&out)
    .output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "exit {:?}: {stderr}", result.status.code());
    assert!(out.join("src/lib.rs").is_file(), "no src/lib.rs in {}", out.display());
    assert!(out.join("Cargo.toml").is_file());
    // the converter's report goes through to our stdout
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(stdout.contains("session_start"), "{stdout}");
}

#[test]
fn converter_usage_error_exit_code_is_passed_through() {
    if !node_available() {
        eprintln!("SKIP ext_port: `node` is not on PATH (install Node 20+ to run this test)");
        return;
    }
    let tool_dir =
        Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
            .join("../../tools/ext-port");
    if !tool_dir.join("node_modules/typescript/package.json").is_file() {
        eprintln!(
            "SKIP ext_port: TypeScript missing; run `npm install` in {}",
            tool_dir.display()
        );
        return;
    }
    // no --out: the converter prints its usage and exits 2; spidair must pass that code on
    let work = tempfile::tempdir().unwrap();
    let result = Command::new(
        &*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()),
    )
    .args(["ext", "port"])
    .isolate_state(work.path())
    .arg(work.path())
    .output()
    .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&result.stderr).contains("usage: node"));
}
