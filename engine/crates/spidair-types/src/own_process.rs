//! For the tests of what a process has once (its environment, the startup steps, the first hook that wins).

use std::ffi::OsStr;
use std::process::Command;

/// Runs the unit test `name` again in a process of its own, with the variables `env`, and asserts that it passes there. True
/// in that process, where the test does its work; false in the one that started it, where it is done.
pub(crate) fn is_own_process(name: &str, env: &[(&str, &OsStr)]) -> bool {
    const CHILD: &str = "SPIDAIR_TYPES_OWN_PROCESS";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let out = Command::new(std::env::current_exe().expect("the test binary"))
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, "1")
        .envs(env.iter().copied())
        .output()
        .expect("the child runs");
    let text = String::from_utf8_lossy(&out.stdout);
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("1 passed"), "{text}{errors}");
    false
}
