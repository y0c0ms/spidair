//! The generated user-extension workspace: converted extensions (Rust crates, see `engine/tools/ext-port`) are
//! copied into a workspace whose binary links them into the engine. Phase 1 is native: no dylib, no unsafe, no
//! build.rs. The library writes the workspace and knows how to build it; the caller runs the commands.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

mod generate;
mod rewrite;

pub use generate::{UserExt, write_workspace};
pub use rewrite::rewrite_spidair_ext_path;

/// Environment variable that overrides the engine checkout.
const ENGINE_ENV: &str = "SPIDAIR_ENGINE_DIR";
/// The binary the generated workspace builds (`spidair-bin`, installed under another name by the caller).
const BIN_NAME: &str = "spidair-bin";

/// The engine checkout the generated workspace links against: `SPIDAIR_ENGINE_DIR` when set, else the checkout this
/// crate was built from (`CARGO_MANIFEST_DIR/../..`, as `spidair ext port` finds its tool).
#[must_use]
pub fn engine_dir() -> PathBuf {
    engine_dir_from(env::var_os(ENGINE_ENV), Path::new(env!("CARGO_MANIFEST_DIR")))
}

/// `engine_dir` with the environment value and this crate's manifest dir given: the override when present, else the
/// checkout two levels above `manifest_dir` (made canonical when it exists). The manifest dir is a parameter so the
/// test can pass the one it runs in: a compile-time path does not exist where the tests run on another machine.
fn engine_dir_from(override_dir: Option<OsString>, manifest_dir: &Path) -> PathBuf {
    override_dir.map_or_else(
        || {
            let built = manifest_dir.parent().and_then(Path::parent).unwrap_or(manifest_dir);
            spidair_types::canonical_path(built).unwrap_or_else(|_| built.to_path_buf())
        },
        PathBuf::from,
    )
}

/// The release binary of a generated workspace: `<root>/target/release/spidair-bin` (`.exe` on Windows).
#[must_use]
pub fn output_binary(root: &Path) -> PathBuf {
    root.join("target/release")
        .join(format!("{BIN_NAME}{}", env::consts::EXE_SUFFIX))
}

/// The command that builds the binary of the generated workspace at `root`, release profile, into `<root>/target`.
/// The caller runs it. Uses `eb cargo` when `eb` is on PATH (the shared build slots), else plain `cargo`.
#[must_use]
pub fn build_command(root: &Path) -> Command {
    cargo_command(root, &["build", "--release", "-p", BIN_NAME])
}

/// A cargo command for the generated workspace at `root`: `<args>` with the workspace's manifest and target dir.
/// `eb cargo` when `eb` is on PATH, else `cargo`.
#[must_use]
pub fn cargo_command(root: &Path, args: &[&str]) -> Command {
    let eb = find_on_path("eb", env::var_os("PATH").as_deref());
    command_with(root, args, eb)
}

/// `cargo_command` with the `eb` location given (`None`: run cargo directly).
fn command_with(root: &Path, args: &[&str], eb: Option<PathBuf>) -> Command {
    let mut cmd = match eb {
        Some(path) => {
            let mut cmd = Command::new(path);
            cmd.arg("cargo");
            cmd
        }
        None => Command::new("cargo"),
    };
    cmd.args(args)
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(root.join("target"));
    cmd
}

/// The first file called `name` in the directories of `path_var` (a PATH value), if any.
fn find_on_path(name: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
    env::split_paths(path_var?)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::ffi::{OsStr, OsString};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use super::{command_with, engine_dir_from, find_on_path, output_binary};

    fn args_of(cmd: &Command) -> Vec<String> {
        cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn engine_dir_is_the_override_or_the_checkout_two_levels_up() {
        assert_eq!(
            engine_dir_from(
                Some(OsString::from("/x/engine")),
                Path::new("/elsewhere/crates/spidair-userexts")
            ),
            PathBuf::from("/x/engine")
        );
        // The manifest dir at run time, not env!: the test binary may run where the build tree does not exist (Windows
        // test box); cargo and nextest run a test with the crate dir as its working directory.
        let manifest = env::current_dir().expect("test cwd is the crate dir");
        let default = engine_dir_from(None, &manifest);
        assert!(
            default.join("crates/spidair-ext/Cargo.toml").is_file(),
            "{}",
            default.display()
        );
    }

    #[test]
    fn output_binary_is_under_the_release_dir() {
        let bin = output_binary(Path::new("/w"));
        assert_eq!(bin.parent(), Some(Path::new("/w/target/release")));
        assert!(
            bin.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("spidair-bin"))
        );
    }

    #[test]
    fn command_runs_cargo_with_the_workspace_manifest_and_target() {
        let root = Path::new("/w");
        let cmd = command_with(root, &["build", "--release", "-p", "spidair-bin"], None);
        assert_eq!(cmd.get_program(), "cargo");
        // The product hands cargo `root.join(..)` paths, so the expectation is built the same way: on Windows the
        // join uses `\` and that is the form cargo receives (a literal "/w/Cargo.toml" would not match there).
        let manifest = root.join("Cargo.toml").to_string_lossy().into_owned();
        let target = root.join("target").to_string_lossy().into_owned();
        assert_eq!(
            args_of(&cmd),
            [
                "build".to_owned(),
                "--release".to_owned(),
                "-p".to_owned(),
                "spidair-bin".to_owned(),
                "--manifest-path".to_owned(),
                manifest,
                "--target-dir".to_owned(),
                target,
            ]
        );
    }

    #[test]
    fn command_goes_through_eb_cargo_when_eb_is_found() {
        let cmd = command_with(Path::new("/w"), &["check"], Some(PathBuf::from("/bin/eb")));
        assert_eq!(cmd.get_program(), "/bin/eb");
        assert_eq!(args_of(&cmd).first().map(String::as_str), Some("cargo"));
        assert_eq!(args_of(&cmd).get(1).map(String::as_str), Some("check"));
    }

    #[test]
    fn find_on_path_searches_the_listed_directories_in_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("eb"), "").expect("write");
        let path = env::join_paths([Path::new("/no/such/dir"), dir.path()]).expect("join");
        assert_eq!(find_on_path("eb", Some(&path)), Some(dir.path().join("eb")));
        assert_eq!(find_on_path("nope", Some(&path)), None);
        assert_eq!(find_on_path("eb", None), None);
        assert_eq!(find_on_path("eb", Some(OsStr::new(""))), None);
    }
}
