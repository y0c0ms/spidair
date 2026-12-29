//! `spidair install`: the managed layout from an unpacked release, on a fresh machine, over an install made by hand and
//! over a managed one. The engine is a shell script here; the real binary is run by `crates/spidair/tests/it/install.rs`
//! (Linux and Windows).

#![expect(clippy::unwrap_used, reason = "tests fail loudly")]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use semver::Version;
use spidair_update::{Layout, install_local};

use crate::server::{engine_script, layout_with};

fn version(text: &str) -> Version {
    Version::parse(text).unwrap()
}

/// Writes `script` as the program `path`.
fn program(path: &Path, script: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// An unpacked release archive in `dir`: the engine and its two helpers. Returns the engine.
fn unpacked(dir: &Path, version: &str) -> PathBuf {
    let exe = dir.join("spidair");
    program(&exe, &engine_script(version, "deadbeef"));
    fs::write(dir.join("spidair-pdf"), format!("pdf {version}")).unwrap();
    fs::write(dir.join("spidair-voice-io"), format!("voice {version}")).unwrap();
    exe
}

/// What the launcher answers to `--version`.
fn launched(layout: &Layout) -> String {
    let out = std::process::Command::new(layout.launcher())
        .arg("--version")
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// The names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn an_unpacked_release_sets_up_the_layout_of_the_install_script() {
    let home = tempfile::tempdir().unwrap();
    let layout = Layout::for_home(home.path());
    let release = home.path().join("Downloads/spidair 0.1.1");
    let done = install_local(&layout, &unpacked(&release, "0.1.1")).await.unwrap();
    assert_eq!(
        (&done.version, &done.previous, done.copied),
        (&version("0.1.1"), &None, true)
    );
    assert!(done.missing.is_empty() && done.set_aside.is_empty(), "{done:?}");
    assert_eq!(names(layout.root()), ["current", "versions"]);
    assert_eq!(names(&layout.versions()), ["0.1.1"], "no staging folder is left");
    let dir = layout.version_dir(&version("0.1.1"));
    assert_eq!(names(&dir), ["spidair", "spidair-pdf", "spidair-voice-io"]);
    assert_eq!(fs::read_to_string(dir.join("spidair-pdf")).unwrap(), "pdf 0.1.1");
    let mode = fs::metadata(dir.join("spidair-pdf")).unwrap().permissions().mode();
    assert_eq!(
        mode & 0o777,
        0o755,
        "a helper can be run although the unpacker lost its mode"
    );
    assert_eq!(
        fs::read_link(layout.launcher()).unwrap(),
        Path::new("../lib/spidair/current/spidair")
    );
    // The download can go: the install does not lean on it.
    fs::remove_dir_all(&release).unwrap();
    assert_eq!(launched(&layout), "spidair 0.1.1 (deadbeef)");
}

/// The programs were put into `~/.local/bin` by hand: the running one makes room for the launcher, its file is kept, and the
/// settings and sessions stay as they are.
#[tokio::test]
async fn an_install_made_by_hand_is_taken_over_and_nothing_is_lost() {
    let home = tempfile::tempdir().unwrap();
    let layout = Layout::for_home(home.path());
    let agent = home.path().join(".config/spidair/agent");
    fs::create_dir_all(agent.join("sessions")).unwrap();
    fs::write(agent.join("settings.json"), "{\"theme\":\"mine\"}").unwrap();
    fs::write(agent.join("sessions/a.jsonl"), "a session").unwrap();
    let hand = unpacked(layout.bin_dir(), "0.1.0");
    // A real folder where the link belongs.
    fs::create_dir_all(layout.current_link()).unwrap();
    fs::write(layout.current_link().join("mine.txt"), "mine").unwrap();
    assert!(!layout.is_managed(&hand));

    let done = install_local(&layout, &hand).await.unwrap();
    let kept = layout.bin_dir().join("spidair.old");
    assert_eq!(done.set_aside, [layout.root().join("current.old"), kept.clone()]);
    assert_eq!(
        fs::read_to_string(layout.root().join("current.old/mine.txt")).unwrap(),
        "mine"
    );
    assert_eq!(fs::read_to_string(kept).unwrap(), engine_script("0.1.0", "deadbeef"));
    assert!(
        layout.is_managed(&layout.launcher()),
        "`spidair update` works from here"
    );
    assert_eq!(launched(&layout), "spidair 0.1.0 (deadbeef)");
    assert_eq!(names(&agent), ["sessions", "settings.json"]);
    assert_eq!(
        fs::read_to_string(agent.join("settings.json")).unwrap(),
        "{\"theme\":\"mine\"}"
    );
    assert_eq!(fs::read_to_string(agent.join("sessions/a.jsonl")).unwrap(), "a session");
}

#[tokio::test]
async fn a_newer_release_keeps_the_old_one_for_the_rollback() {
    let home = tempfile::tempdir().unwrap();
    let layout = layout_with(home.path(), &version("0.1.0"));
    let exe = home.path().join("new/spidair");
    program(&exe, &engine_script("0.1.1", "deadbeef"));
    let done = install_local(&layout, &exe).await.unwrap();
    assert_eq!(done.previous, Some(version("0.1.0")));
    assert_eq!(
        done.missing,
        ["spidair-pdf", "spidair-voice-io"],
        "the helpers were not beside it"
    );
    assert_eq!(layout.rollback().unwrap(), (version("0.1.1"), version("0.1.0")));
}

/// Again with the same files, or from the installed version itself: nothing is copied, broken links are made again.
#[tokio::test]
async fn a_second_run_repairs_the_links_and_copies_nothing() {
    let home = tempfile::tempdir().unwrap();
    let layout = Layout::for_home(home.path());
    let exe = unpacked(&home.path().join("new"), "0.1.1");
    install_local(&layout, &exe).await.unwrap();
    let installed = layout.binary(&version("0.1.1"));
    for source in [&exe, &installed] {
        fs::remove_file(layout.current_link()).unwrap();
        fs::remove_file(layout.launcher()).unwrap();
        let done = install_local(&layout, source).await.unwrap();
        assert!(!done.copied && done.previous.is_none(), "{done:?}");
        assert_eq!(launched(&layout), "spidair 0.1.1 (deadbeef)");
    }
    // A helper that is gone is brought back.
    fs::remove_file(installed.with_file_name("spidair-pdf")).unwrap();
    let done = install_local(&layout, &exe).await.unwrap();
    assert!(done.copied && done.missing.is_empty(), "{done:?}");
    assert_eq!(names(&layout.versions()), ["0.1.1"]);
}

/// Another build under the same version number does not replace the files of a spidair that runs.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_version_that_runs_is_not_replaced() {
    let home = tempfile::tempdir().unwrap();
    let layout = layout_with(home.path(), &version("0.1.1"));
    let old = layout.binary(&version("0.1.1"));
    fs::copy("/bin/sleep", &old).unwrap();
    let mut child = std::process::Command::new(&old).arg("30").spawn().unwrap();
    let exe = unpacked(&home.path().join("new"), "0.1.1");
    let refused = install_local(&layout, &exe).await;
    child.kill().unwrap();
    child.wait().unwrap();
    let error = refused.err().unwrap().to_string();
    assert!(error.contains("close every spidair"), "{error}");
    assert_eq!(fs::read(&old).unwrap(), fs::read("/bin/sleep").unwrap());
    assert_eq!(names(&layout.versions()), ["0.1.1"], "no staging folder is left");
    // Closed: it is replaced.
    assert!(install_local(&layout, &exe).await.unwrap().copied);
    assert_eq!(names(&layout.versions()), ["0.1.1"]);
}

/// A copy that does not run where versions live (a policy, a missing library) changes nothing.
#[tokio::test]
async fn a_copy_that_does_not_run_changes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let layout = layout_with(home.path(), &version("0.1.0"));
    let exe = home.path().join("new/spidair");
    program(
        &exe,
        "#!/bin/sh\ncase \"$0\" in */versions/*) exit 1;; esac\necho 'spidair 0.1.1 (deadbeef)'\n",
    );
    let error = install_local(&layout, &exe).await.err().unwrap().to_string();
    assert!(error.contains("did not name a version"), "{error}");
    assert_eq!(layout.current().unwrap(), Some(version("0.1.0")));
    assert_eq!(names(&layout.versions()), ["0.1.0"]);
    assert!(layout.launcher().symlink_metadata().is_err());
}

/// A development build gets a folder of its own beside the release of the same number, as `install.sh` names it.
#[tokio::test]
async fn a_development_build_does_not_take_the_release_folder() {
    let home = tempfile::tempdir().unwrap();
    let layout = layout_with(home.path(), &version("0.1.1"));
    let exe = home.path().join("target/release/spidair");
    program(
        &exe,
        "#!/bin/sh\necho 'spidair 0.1.1 (dev, 4cc5dadc4fa2+dirty, built 2026-12-28)'\n",
    );
    let done = install_local(&layout, &exe).await.unwrap();
    assert_eq!(done.version, version("0.1.1-4cc5dadc4fa2"));
    assert_eq!(layout.current().unwrap(), Some(done.version));
    assert_eq!(layout.previous().unwrap(), Some(version("0.1.1")));
}
