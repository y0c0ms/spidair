//! The release archive's smoke job (`.github/workflows/archive.yml`) runs the Windows console and `ConPTY` tests against the
//! unpacked zip (`SPIDAIR_SMOKE_BINARY`), so a release proves the paste fix in the binary it ships. Read from the workflow
//! file, so a change to that selection fails here, before a release does.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

/// The workflow, from the test's directory (`engine/crates/spidair/tests/it`) up to the repository root.
const ARCHIVE_WORKFLOW: &str = include_str!("../../../../../.github/workflows/archive.yml");

/// The text of the `smoke` job: from its header to the `checksums` job that follows it.
fn smoke_job() -> &'static str {
    let start = ARCHIVE_WORKFLOW.find("\n  smoke:\n").unwrap();
    let end = ARCHIVE_WORKFLOW.find("\n  checksums:\n").unwrap();
    &ARCHIVE_WORKFLOW[start..end]
}

#[test]
fn archive_smoke_runs_the_conpty_and_console_tests_on_the_windows_zip() {
    let step = smoke_job()
        .split("\n      - ")
        .find(|step| step.contains("windows_conpty::"))
        .unwrap();
    assert!(
        step.contains("if: matrix.archive == 'windows'"),
        "the ConPTY step must run only for the Windows zip:\n{step}"
    );
    assert!(
        // 0.2.11 leaves out one restart test (docs/engine/changes/2026-12-20-release-0.2.11-win-smoke.md); the rest stays.
        step.contains("-E 'binary_id(spidair::it) & (test(/^windows_conpty::/) | test(/^windows_console::/))"),
        "the ConPTY step must select the windows_conpty and windows_console tests:\n{step}"
    );
    assert!(
        smoke_job().contains("SPIDAIR_SMOKE_BINARY=$dest\\spidair.exe"),
        "the Windows smoke job must point SPIDAIR_SMOKE_BINARY at the unpacked zip"
    );
}
