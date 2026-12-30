//! `spidair install` with the real binary, on Linux and Windows: programs copied by hand to `~/.local/bin` become the managed
//! install, the launcher starts it, and `spidair update` stops refusing.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::support::IsolateState;

fn run(program: &Path, args: &[&str], home: &Path) -> Output {
    Command::new(program)
        .isolate_state(home)
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        // Nothing listens there: an update that is not refused ends with a network error.
        .env("SPIDAIR_UPDATE_URL", "http://127.0.0.1:9")
        .output()
        .unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn programs_copied_by_hand_become_the_install_that_update_accepts() {
    let binary = std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from);
    let home = tempfile::tempdir().unwrap();
    // A space in the user's folder, as in C:\Users\Rose Tyler.
    let home = home.path().join("Rose Tyler");
    let bin = home.join(".local").join("bin");
    let hand = bin.join(binary.file_name().unwrap());
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(&binary, &hand).unwrap();
    let settings = home.join(".config/spidair/agent/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, "{\"theme\": \"dark\"}").unwrap();

    let refused = run(&hand, &["update", "--yes"], &home);
    assert!(!refused.status.success());
    assert!(text(&refused).contains("spidair install") || text(&refused).contains("spidair.exe install"));

    let installed = run(&hand, &["install"], &home);
    assert!(installed.status.success(), "{}", text(&installed));
    assert!(text(&installed).contains("is installed."), "{}", text(&installed));
    assert!(
        !hand.symlink_metadata().is_ok_and(|meta| meta.is_file()),
        "the hand-placed program made room"
    );
    let kept = bin.join(format!("{}.old", hand.file_name().unwrap().to_str().unwrap()));
    assert!(kept.is_file(), "and it is kept");
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{\"theme\": \"dark\"}");

    let launcher = bin.join(if cfg!(windows) { "spidair.cmd" } else { "spidair" });
    let version = run(&launcher, &["--version"], &home);
    assert_eq!(text(&version), text(&run(&binary, &["--version"], &home)));
    let update = run(&launcher, &["update", "--yes"], &home);
    assert!(
        text(&update).contains("network: "),
        "not refused any more: {}",
        text(&update)
    );
    // From the installed one: it repairs, and copies nothing.
    let again = run(&launcher, &["install"], &home);
    assert!(text(&again).contains("was installed already"), "{}", text(&again));
}
