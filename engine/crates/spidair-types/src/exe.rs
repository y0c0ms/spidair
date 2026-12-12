//! The engine's own executable, for starting a copy of it.

use std::path::{Path, PathBuf};

/// This executable, for starting a copy of the engine (a subagent child, the re-exec at startup). On Linux a binary
/// that was replaced or removed while this process runs leaves `current_exe()` naming a path that does not exist (the
/// kernel says `<path> (deleted)`). The copy then starts from `/proc/self/exe`, this process's own inode, which exec
/// still opens. Without it every spawn fails until a restart (2026-11-29: a rebuild; 2026-12-12: an install pruned the
/// running version's folder).
pub fn self_exe() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(exe_or_proc(exe, Path::new("/proc/self/exe")))
}

/// `exe`, or `proc_exe` when `exe` does not exist on Linux and `proc_exe` does.
fn exe_or_proc(exe: PathBuf, proc_exe: &Path) -> PathBuf {
    if cfg!(target_os = "linux") && !exe.exists() && proc_exe.exists() {
        proc_exe.to_owned()
    } else {
        exe
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_that_exists_is_used_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("spidair");
        std::fs::write(&live, "x").unwrap();
        let proc_exe = dir.path().join("exe");
        std::fs::write(&proc_exe, "x").unwrap();
        assert_eq!(exe_or_proc(live.clone(), &proc_exe), live);
    }

    #[test]
    fn a_missing_path_falls_back_to_the_running_inode_on_linux() {
        let dir = tempfile::tempdir().unwrap();
        let proc_exe = dir.path().join("exe");
        std::fs::write(&proc_exe, "x").unwrap();
        let gone = dir.path().join("spidair (deleted)");
        let want = if cfg!(target_os = "linux") {
            proc_exe.clone()
        } else {
            gone.clone()
        };
        assert_eq!(exe_or_proc(gone, &proc_exe), want);
    }

    #[test]
    fn a_missing_path_stays_when_there_is_no_proc_exe() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("spidair");
        assert_eq!(exe_or_proc(gone.clone(), &dir.path().join("none")), gone);
    }

    /// The real case on Linux: a copy of this test binary removes its own file, then starts a copy of itself from
    /// `self_exe()`. The grandchild runs libtest's `--help` and exits 0 only when exec of the fallback works.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_removed_binary_starts_its_copy_from_the_running_inode() {
        use std::process::Stdio;

        const CHILD: &str = "SPIDAIR_SELF_EXE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            std::fs::remove_file(std::env::current_exe().unwrap()).unwrap();
            let status = std::process::Command::new(self_exe().unwrap())
                .arg("--help")
                .stdout(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "{status}");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("spidair-test");
        std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        let status = std::process::Command::new(&copy)
            .args([
                "--exact",
                "exe::tests::a_removed_binary_starts_its_copy_from_the_running_inode",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
    }
}
