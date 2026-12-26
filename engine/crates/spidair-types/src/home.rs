//! The user's home directory, as the harnesses and sesync resolve it.
//!
//! `HOME` wins when it is usable. On Windows `USERPROFILE` is the fallback: a native shell has no `HOME`, and a daemon
//! started at logon has neither a shell nor a profile to inherit one from. On Windows a `HOME` that is not a drive or
//! UNC path (an MSYS shell's `/c/Users/...`) is skipped, because it names nothing a Windows process can open. This is
//! sesync's rule (`sesync::home::home_dir`), so spidair finds the folders sesync wrote.
//!
//! `std::env::home_dir` is not this rule: on Windows it reads `USERPROFILE` only, so a `HOME` that sesync used is not
//! seen.

use std::path::PathBuf;

/// The home directory of this process, by [`home_from`] on the process environment.
pub fn home_dir() -> Option<PathBuf> {
    home_from(&|key| std::env::var(key).ok(), cfg!(windows))
}

/// [`home_dir`] with the environment passed in (`get`; an empty value counts as unset) and the platform named, so the
/// rules are testable on every platform.
pub fn home_from(get: &dyn Fn(&str) -> Option<String>, windows: bool) -> Option<PathBuf> {
    let usable = |key: &str| get(key).filter(|v| !v.is_empty() && (!windows || windows_absolute(v)));
    usable("HOME")
        .or_else(|| if windows { usable("USERPROFILE") } else { None })
        .map(PathBuf::from)
}

/// An absolute drive (`C:\`, `C:/`) or UNC (`\\server\share`) path.
fn windows_absolute(path: &str) -> bool {
    let b = path.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || path.starts_with("\\\\")
        || path.starts_with("//")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROFILE: &str = "C:\\Users\\Jo\u{e3}o";

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |key| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| (*v).to_owned())
    }

    #[test]
    fn unix_uses_home_only() {
        assert_eq!(
            home_from(&env(&[("HOME", "/home/you"), ("USERPROFILE", PROFILE)]), false),
            Some(PathBuf::from("/home/you"))
        );
        assert_eq!(home_from(&env(&[("USERPROFILE", PROFILE)]), false), None);
        assert_eq!(home_from(&env(&[("HOME", "")]), false), None, "an empty HOME is unset");
    }

    #[test]
    fn windows_home_is_used_when_it_is_a_windows_path() {
        let get = env(&[("HOME", "C:\\Users\\other"), ("USERPROFILE", PROFILE)]);
        assert_eq!(home_from(&get, true), Some(PathBuf::from("C:\\Users\\other")));
        let unc = env(&[("HOME", "\\\\server\\share\\u")]);
        assert_eq!(home_from(&unc, true), Some(PathBuf::from("\\\\server\\share\\u")));
    }

    #[test]
    fn windows_takes_a_drive_with_forward_slashes_but_no_path_relative_to_a_drive() {
        let slashes = env(&[("HOME", "C:/Users/other"), ("USERPROFILE", PROFILE)]);
        assert_eq!(home_from(&slashes, true), Some(PathBuf::from("C:/Users/other")));
        let relative = env(&[("HOME", "C:Users"), ("USERPROFILE", PROFILE)]);
        assert_eq!(home_from(&relative, true), Some(PathBuf::from(PROFILE)));
    }

    #[test]
    fn the_home_of_the_process_is_its_home_variable() {
        // Read in a child run of this test with `HOME` set: setting it here needs `unsafe` in edition 2024.
        const CHILD: &str = "SPIDAIR_HOME_TEST_CHILD";
        const HOME: &str = if cfg!(windows) { "C:\\Users\\you" } else { "/home/you" };
        if std::env::var_os(CHILD).is_some() {
            assert_eq!(home_dir(), Some(PathBuf::from(HOME)));
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().expect("the test binary"))
            .args([
                "--exact",
                "home::tests::the_home_of_the_process_is_its_home_variable",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("HOME", HOME)
            .output()
            .expect("the child runs");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && stdout.contains("1 passed"), "{stdout}");
    }

    #[test]
    fn windows_skips_an_msys_home_for_the_profile() {
        // Git Bash sets HOME=/c/Users/Jo\u{e3}o; a Windows process cannot open that path.
        let msys = env(&[("HOME", "/c/Users/Jo\u{e3}o"), ("USERPROFILE", PROFILE)]);
        assert_eq!(home_from(&msys, true), Some(PathBuf::from(PROFILE)));
    }

    #[test]
    fn windows_without_home_uses_the_profile() {
        assert_eq!(
            home_from(&env(&[("USERPROFILE", PROFILE)]), true),
            Some(PathBuf::from(PROFILE))
        );
        assert_eq!(
            home_from(&env(&[("HOME", ""), ("USERPROFILE", PROFILE)]), true),
            Some(PathBuf::from(PROFILE))
        );
    }

    #[test]
    fn windows_nothing_usable_is_none() {
        assert_eq!(home_from(&env(&[("HOME", "/x")]), true), None);
        assert_eq!(home_from(&env(&[("USERPROFILE", "relative\\dir")]), true), None);
    }
}
