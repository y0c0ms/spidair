//! The folders of `PATH` that answer. The engine looks for programs in them at its start (`rg`, `git`, a browser), and one of
//! them can be on a network drive that is not connected: each look then waits tens of seconds, or for ever. So every folder is
//! asked once, off the calling thread, and one that does not answer is left out for this run.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::channel;
use std::thread;
use std::time::Duration;

/// How long one folder may take. A disk that spins up needs longer than this, but programs are not on such a disk.
const LIMIT: Duration = Duration::from_secs(1);

/// The folders of this process's `PATH`, in its order, without the ones that do not answer. Asked at the first call.
pub fn path_dirs() -> &'static [PathBuf] {
    static DIRS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    DIRS.get_or_init(|| {
        let dirs: Vec<PathBuf> =
            std::env::var_os("PATH").map_or_else(Vec::new, |path| std::env::split_paths(&path).collect());
        let _step = crate::startup_steps::waiting("the folders of PATH");
        let (dirs, silent) = answering(dirs, LIMIT, |dir| {
            let _ = std::fs::metadata(dir);
        });
        for dir in silent {
            let text = format!(
                "The folder {} of PATH does not answer: programs in it are not found.",
                dir.display()
            );
            crate::startup_notice(&text);
        }
        dirs
    })
}

/// [`path_dirs`] for the value `path` of the variable: another value than the process's (a test's) is only split.
pub fn path_dirs_of(path: &OsStr) -> Vec<PathBuf> {
    if std::env::var_os("PATH").is_some_and(|own| own == path) {
        path_dirs().to_vec()
    } else {
        std::env::split_paths(path).collect()
    }
}

/// `dirs` in order, parted into those for which `ask` returned within `limit` and the others. One thread asks them all; when one
/// holds it, another goes on after that one.
fn answering(dirs: Vec<PathBuf>, limit: Duration, ask: fn(&Path)) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut there, mut silent) = (Vec::new(), Vec::new());
    let mut left = dirs.into_iter();
    while !left.as_slice().is_empty() {
        let (tx, rx) = channel();
        let asked = left.as_slice().to_vec();
        // Ends with the first answer nobody waits for any more.
        let look = move || {
            asked.iter().try_for_each(|dir| {
                ask(dir);
                tx.send(())
            })
        };
        if thread::Builder::new().name("spidair-path".into()).spawn(look).is_err() {
            there.extend(left);
            break;
        }
        while !left.as_slice().is_empty() && rx.recv_timeout(limit).is_ok() {
            there.extend(left.next());
        }
        silent.extend(left.next());
    }
    (there, silent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_does_not_answer_is_left_out_and_the_order_stays() {
        let ask = |dir: &Path| {
            if dir.starts_with("/mnt/share") {
                thread::park();
            }
        };
        let dirs = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let path = dirs(&["/usr/local/bin", "/mnt/share/bin", "/usr/bin", "/mnt/share/tools"]);
        let (there, silent) = answering(path, Duration::from_millis(100), ask);
        assert_eq!(there, dirs(&["/usr/local/bin", "/usr/bin"]));
        assert_eq!(silent, dirs(&["/mnt/share/bin", "/mnt/share/tools"]));
    }

    #[test]
    fn another_path_than_the_process_has_is_only_split() {
        let path = std::env::join_paths(["/a", "/b"]).unwrap();
        assert_eq!(path_dirs_of(&path), [PathBuf::from("/a"), PathBuf::from("/b")]);
    }

    #[test]
    fn the_folders_of_the_process_are_those_of_its_path_in_order() {
        const NAME: &str = "path_dirs::tests::the_folders_of_the_process_are_those_of_its_path_in_order";
        let folders = tempfile::tempdir().unwrap();
        let path = std::env::join_paths([folders.path(), &std::env::temp_dir()]).unwrap();
        if crate::own_process::is_own_process(NAME, &[("PATH", &path), ("EXPECTED_PATH", &path)]) {
            let expected = std::env::var_os("EXPECTED_PATH").unwrap();
            let expected: Vec<PathBuf> = std::env::split_paths(&expected).collect();
            assert_eq!(expected.len(), 2);
            assert_eq!(path_dirs(), expected);
        }
    }
}
