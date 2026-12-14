//! Linux and Windows path rules, through a fake environment.

use std::path::PathBuf;

use spidair_import::Paths;

fn env(pairs: &[(&str, &str)], windows: bool) -> Paths {
    let pairs: Vec<(String, String)> = pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
    Paths::from_env(&|k| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()), windows)
}

fn p(s: &str) -> PathBuf {
    PathBuf::from(s)
}

#[test]
fn linux_defaults_come_from_home() {
    let x = env(&[("HOME", "/home/me"), ("PATH", "/usr/bin:/opt/bin")], false);
    assert_eq!(x.path_dirs, vec![p("/usr/bin"), p("/opt/bin")]);
    assert_eq!(x.omp_dirs(), vec![p("/home/me/.omp/agent")]);
    assert_eq!(x.pi_dirs(), vec![p("/home/me/.pi/agent")]);
    assert_eq!(x.claude_dirs(), vec![p("/home/me/.claude")]);
    assert_eq!(x.opencode_data_dirs(), vec![p("/home/me/.local/share/opencode")]);
    assert_eq!(x.opencode_config_dirs(), vec![p("/home/me/.config/opencode")]);
    assert_eq!(x.gcloud_config_dir(), Some(p("/home/me/.config/gcloud")));
    assert_eq!(x.gemini_dir(), Some(p("/home/me/.gemini")));
    assert_eq!(x.gemini_direct_dir(), Some(p("/home/me/.gemini-direct")));
}

#[test]
fn linux_overrides_win() {
    let x = env(
        &[
            ("HOME", "/home/me"),
            ("XDG_DATA_HOME", "/xd"),
            ("XDG_CONFIG_HOME", "/xc"),
            ("PI_CODING_AGENT_DIR", "/pi"),
            ("CLOUDSDK_CONFIG", "/gc"),
            ("GEMINI_DIRECT_DIR", "/gd"),
        ],
        false,
    );
    assert_eq!(x.opencode_data_dirs(), vec![p("/xd/opencode")]);
    assert_eq!(x.opencode_config_dirs(), vec![p("/xc/opencode")]);
    assert_eq!(x.pi_dirs(), vec![p("/pi")]);
    assert_eq!(x.gcloud_config_dir(), Some(p("/gc")));
    assert_eq!(x.gemini_direct_dir(), Some(p("/gd")));
}

#[test]
fn windows_uses_userprofile_appdata_and_backslashes() {
    let x = env(
        &[
            ("USERPROFILE", r"C:\Users\me"),
            ("APPDATA", r"C:\Users\me\AppData\Roaming"),
            ("LOCALAPPDATA", r"C:\Users\me\AppData\Local"),
            ("PATH", r"C:\bin;C:\tools"),
        ],
        true,
    );
    assert_eq!(x.path_dirs, vec![p(r"C:\bin"), p(r"C:\tools")]);
    assert_eq!(x.omp_dirs(), vec![p(r"C:\Users\me\.omp\agent")]);
    assert_eq!(x.pi_dirs(), vec![p(r"C:\Users\me\.pi\agent")]);
    assert_eq!(x.claude_dirs(), vec![p(r"C:\Users\me\.claude")]);
    assert_eq!(
        x.opencode_data_dirs(),
        vec![
            p(r"C:\Users\me\.local\share\opencode"),
            p(r"C:\Users\me\AppData\Local\opencode"),
            p(r"C:\Users\me\AppData\Roaming\opencode"),
        ]
    );
    assert_eq!(
        x.opencode_config_dirs(),
        vec![
            p(r"C:\Users\me\.config\opencode"),
            p(r"C:\Users\me\AppData\Roaming\opencode")
        ]
    );
    assert_eq!(x.gcloud_config_dir(), Some(p(r"C:\Users\me\AppData\Roaming\gcloud")));
    assert_eq!(x.gemini_dir(), Some(p(r"C:\Users\me\.gemini")));
}

#[test]
fn home_wins_over_userprofile_and_empty_values_are_unset() {
    let x = env(&[("HOME", "/h"), ("USERPROFILE", "/u"), ("XDG_DATA_HOME", "")], false);
    assert_eq!(x.home, Some(p("/h")));
    assert_eq!(x.xdg_data, None);
}

#[test]
fn no_home_means_no_candidates() {
    let x = env(&[], false);
    assert!(x.omp_dirs().is_empty() && x.pi_dirs().is_empty() && x.claude_dirs().is_empty());
    assert_eq!(x.gcloud_config_dir(), None);
}

#[cfg(unix)]
#[test]
fn on_path_finds_a_file_in_the_first_matching_dir() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    std::fs::write(b.path().join("tool"), "").unwrap();
    let path = format!("{}:{}", a.path().display(), b.path().display());
    let x = env(&[("PATH", &path)], false);
    assert_eq!(x.on_path("tool"), Some(b.path().join("tool")));
    assert_eq!(x.on_path("other"), None);
}

#[cfg(windows)]
#[test]
fn on_path_tries_windows_extensions() {
    let a = tempfile::tempdir().unwrap();
    std::fs::write(a.path().join("claude.cmd"), "").unwrap();
    let x = env(&[("PATH", &a.path().display().to_string())], true);
    assert!(x.on_path("claude").is_some());
}

#[test]
#[test]
fn windows_home_is_the_profile_unless_home_is_a_windows_path() {
    // Git Bash sets HOME=/c/Users/me, which a Windows process cannot open: the profile is the home.
    let msys = env(&[("HOME", "/c/Users/me"), ("USERPROFILE", r"C:\Users\me")], true);
    assert_eq!(msys.home, Some(p(r"C:\Users\me")));
    assert_eq!(msys.omp_dirs(), vec![p(r"C:\Users\me\.omp\agent")]);
    let native = env(&[("HOME", r"D:\home\me"), ("USERPROFILE", r"C:\Users\me")], true);
    assert_eq!(
        native.home,
        Some(p(r"D:\home\me")),
        "a HOME that is a drive path is used, as sesync uses it"
    );
    let unix = env(&[("HOME", "/home/me"), ("USERPROFILE", r"C:\Users\me")], false);
    assert_eq!(unix.home, Some(p("/home/me")));
}
