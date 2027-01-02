//! `spidair ext list|enable|disable|settings|doctor` run as the built binary, with the agent dir and the user
//! extensions dir in temp directories.

use crate::support::IsolateState;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn spidair_bin() -> String {
    std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned())
}

struct Sandbox {
    _root: tempfile::TempDir,
    agent: std::path::PathBuf,
    extensions: std::path::PathBuf,
    home: std::path::PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let root = ok(tempfile::tempdir());
        let base = root.path().to_path_buf();
        let sandbox = Self {
            agent: base.join("agent"),
            extensions: base.join("extensions"),
            home: base.join("home"),
            _root: root,
        };
        for dir in [&sandbox.agent, &sandbox.extensions, &sandbox.home] {
            ok(fs::create_dir_all(dir));
        }
        sandbox
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_env(args, &[], &[])
    }

    /// Runs with `set` added to the environment and `unset` removed from it.
    fn run_env(&self, args: &[&str], set: &[(&str, &str)], unset: &[&str]) -> Output {
        let mut cmd = Command::new(spidair_bin());
        cmd.args(args)
            .env("SPIDAIR_AGENT_DIR", &self.agent)
            .env("SPIDAIR_EXTENSIONS_DIR", &self.extensions)
            .env("HOME", &self.home)
            .isolate_state(&self.home)
            .env_remove("SPIDAIR_CODING_AGENT_DIR")
            .env_remove("SPIDAIR_BROWSER");
        for (key, value) in set {
            cmd.env(key, value);
        }
        for key in unset {
            cmd.env_remove(key);
        }
        ok(cmd.output())
    }

    fn settings(&self) -> serde_json::Value {
        let path = self.agent.join("settings.json");
        match fs::read_to_string(path) {
            Ok(text) => ok(serde_json::from_str(&text)),
            Err(_) => serde_json::json!({}),
        }
    }

    fn write_settings(&self, value: &serde_json::Value) {
        ok(fs::write(self.agent.join("settings.json"), value.to_string()));
    }
}

/// The value of `result`, or a panic naming the error (helpers are not `#[test]` fns, so no `unwrap`).
fn ok<T, E: std::fmt::Debug>(result: Result<T, E>) -> T {
    result.unwrap_or_else(|e| panic!("{e:?}"))
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The permissions of `path`, and a way to set them.
#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    ok(fs::metadata(path)).permissions().mode() & 0o777
}

/// `settings.json` can hold a token: no command that changes it lets others read a file that was the owner's alone, a new file is
/// the owner's alone, and a file the user opened to a group stays as it was. A link stays a link.
#[cfg(unix)]
#[test]
fn every_command_that_changes_the_settings_keeps_who_may_read_them() {
    use std::os::unix::fs::PermissionsExt as _;
    let commands: [&[&str]; 4] = [
        &["ext", "disable", "herdr"],
        &["ext", "enable", "herdr"],
        &["ext", "settings", "loop-guard", "observeAt", "3"],
        &["ext", "disable", "pdf"],
    ];
    let sandbox = Sandbox::new();
    let settings = sandbox.agent.join("settings.json");
    let out = sandbox.run(commands[0]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(mode(&settings), 0o600, "a new settings file");
    for bits in [0o600, 0o640] {
        for command in commands {
            sandbox.write_settings(&serde_json::json!({"update": {"token": "not-a-real-token"},
                "packs": ["pdf"], "nativeExtensions": {"disabled": if command[1] == "enable" { vec!["herdr"] } else { vec![] }}}));
            ok(fs::set_permissions(&settings, fs::Permissions::from_mode(bits)));
            let before = ok(fs::read_to_string(&settings));
            let out = sandbox.run(command);
            assert!(out.status.success(), "{command:?}: {}", stderr(&out));
            assert_ne!(
                ok(fs::read_to_string(&settings)),
                before,
                "{command:?} changed the file"
            );
            assert_eq!(mode(&settings), bits, "{command:?}");
            assert_eq!(sandbox.settings()["update"]["token"], "not-a-real-token", "{command:?}");
        }
    }
    let real = sandbox.home.join("dotfiles-settings.json");
    ok(fs::rename(&settings, &real));
    ok(fs::set_permissions(&real, fs::Permissions::from_mode(0o600)));
    ok(std::os::unix::fs::symlink(&real, &settings));
    let out = sandbox.run(commands[0]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(ok(fs::symlink_metadata(&settings)).is_symlink());
    assert_eq!(mode(&real), 0o600, "the file behind the link");
}

/// The state column of `id` in the `ext list` table.
fn state_of(list: &str, id: &str) -> String {
    let line = list
        .lines()
        .find(|l| l.split_whitespace().next() == Some(id))
        .unwrap_or_else(|| panic!("no row for {id} in:\n{list}"));
    line.split_whitespace().nth(2).unwrap_or_default().to_string()
}

const BUILTINS: [&str; 5] = ["away", "thinking-guard", "loop-guard", "feedback", "herdr"];

#[test]
fn list_shows_the_five_builtins_active() {
    let sb = Sandbox::new();
    let out = sb.run(&["ext", "list"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.lines().next().unwrap().starts_with("ID"), "{text}");
    for id in BUILTINS {
        assert_eq!(state_of(&text, id), "active", "{text}");
        let row = text.lines().find(|l| l.starts_with(id)).unwrap();
        assert!(row.contains("builtin"), "{row}");
    }
    assert_eq!(text.lines().count(), 6, "no user extensions yet:\n{text}");
}

#[test]
fn disable_then_enable_round_trips_and_keeps_other_keys() {
    let sb = Sandbox::new();
    sb.write_settings(&serde_json::json!({ "theme": "dark", "defaultModel": "m" }));
    let out = sb.run(&["ext", "disable", "loop-guard"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "loop-guard: disabled");
    let settings = sb.settings();
    assert_eq!(settings["theme"], "dark");
    assert_eq!(settings["defaultModel"], "m");
    assert_eq!(
        settings["nativeExtensions"]["disabled"],
        serde_json::json!(["loop-guard"])
    );
    let text = stdout(&sb.run(&["ext", "list"]));
    assert_eq!(state_of(&text, "loop-guard"), "disabled", "{text}");
    assert_eq!(state_of(&text, "away"), "active", "{text}");

    let out = sb.run(&["ext", "enable", "loop-guard"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "loop-guard: active");
    assert_eq!(sb.settings()["nativeExtensions"]["disabled"], serde_json::json!([]));
}

#[test]
fn disabling_twice_lists_the_extension_once_and_keeps_the_other_ones() {
    let sb = Sandbox::new();
    for id in ["away", "loop-guard", "away", "loop-guard"] {
        let out = sb.run(&["ext", "disable", id]);
        assert!(out.status.success(), "{}", stderr(&out));
        assert_eq!(stdout(&out).trim(), format!("{id}: disabled"));
    }
    assert_eq!(
        sb.settings()["nativeExtensions"]["disabled"],
        serde_json::json!(["away", "loop-guard"])
    );
}

#[test]
fn build_with_settings_that_cannot_be_read_fails_and_makes_no_workspace() {
    let sb = Sandbox::new();
    ok(fs::write(sb.agent.join("settings.json"), "{ broken"));
    let out = sb.run(&["ext", "build"]);
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("spidair ext build: ") && err.contains("settings.json"),
        "{err}"
    );
    assert!(!sb.extensions.join("build").exists(), "nothing is built");
}

#[test]
fn unknown_id_fails_and_lists_the_known_ids() {
    let sb = Sandbox::new();
    let out = sb.run(&["ext", "disable", "nope"]);
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(err.contains("unknown extension nope"), "{err}");
    for id in BUILTINS {
        assert!(err.contains(id), "{err}");
    }
    assert!(!sb.agent.join("settings.json").exists(), "nothing written");
}

#[test]
fn settings_set_a_valid_value_and_refuse_a_bad_one() {
    let sb = Sandbox::new();
    // loop-guard's schema: observeAt is an integer with a minimum of 1
    let bad = sb.run(&["ext", "settings", "loop-guard", "observeAt", "0"]);
    assert!(!bad.status.success());
    let err = stderr(&bad);
    assert!(err.contains("settings.observeAt"), "{err}");
    assert!(
        !sb.agent.join("settings.json").exists(),
        "a rejected value writes nothing"
    );

    let unknown = sb.run(&["ext", "settings", "loop-guard", "noSuchKey", "1"]);
    assert!(!unknown.status.success());
    assert!(stderr(&unknown).contains("settings.noSuchKey: unknown key"));

    let good = sb.run(&["ext", "settings", "loop-guard", "observeAt", "3"]);
    assert!(good.status.success(), "{}", stderr(&good));
    assert_eq!(
        sb.settings()["nativeExtensions"]["settings"]["loop-guard"]["observeAt"],
        3
    );

    let shown = sb.run(&["ext", "settings", "loop-guard"]);
    assert!(shown.status.success(), "{}", stderr(&shown));
    let printed: serde_json::Value = serde_json::from_str(&stdout(&shown)).unwrap();
    assert_eq!(printed["observeAt"], 3);
}

#[test]
fn an_unknown_key_on_an_extension_without_schema_fails() {
    let sb = Sandbox::new();
    // away has no schema: any key is unknown, so a string value fails the same way and writes nothing
    let out = sb.run(&["ext", "settings", "away", "label", "hello"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("settings.label: unknown key"), "{}", stderr(&out));
    assert!(
        !sb.agent.join("settings.json").exists(),
        "a rejected key writes nothing"
    );
}

#[test]
fn doctor_is_ok_in_a_clean_dir() {
    let sb = Sandbox::new();
    let out = sb.run(&["ext", "doctor"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert_eq!(text.lines().next(), Some("ok"), "{text}");
    assert!(
        text.lines()
            .last()
            .is_some_and(|l| l.starts_with("ok: browser (gemini_answer): ")
                || l == "warning: browser (gemini_answer): not found: set SPIDAIR_BROWSER"
                || l == "ok: browser (gemini_answer): not built (the gemini feature is off)"),
        "{text}"
    );
}

/// The browser row names the browser `SPIDAIR_BROWSER` gives, and the doctor exits 0 with it.
#[test]
fn doctor_browser_row_names_the_configured_browser() {
    let sb = Sandbox::new();
    let browser = sb.home.join("chrome-test");
    let path = browser.display().to_string();
    let row = || {
        let out = sb.run_env(&["ext", "doctor"], &[("SPIDAIR_BROWSER", &path)], &[]);
        assert!(out.status.success(), "{}", stderr(&out));
        stdout(&out).lines().last().map(str::to_owned)
    };
    let want = |text: String| {
        Some(if cfg!(feature = "gemini") {
            text
        } else {
            "ok: browser (gemini_answer): not built (the gemini feature is off)".to_owned()
        })
    };
    assert_eq!(
        row(),
        want(format!("warning: browser (gemini_answer): {path} is not there"))
    );
    ok(fs::write(&browser, ""));
    assert_eq!(row(), want(format!("ok: browser (gemini_answer): {path}")));
}

/// With no browser configured and none on PATH or in the puppeteer cache, the row warns and says to set
/// `SPIDAIR_BROWSER`; the doctor still exits 0. The child gets only the variables set here (no inherited
/// `ProgramFiles`, which on Windows would sit beside the test's own spelling of it), and every root the lookup reads
/// points at an empty directory, so a browser installed on the machine (Chrome in Program Files on a Windows runner)
/// is not found.
#[test]
fn doctor_browser_row_warns_when_no_browser_is_found() {
    let sb = Sandbox::new();
    let empty = sb.home.join("empty");
    ok(fs::create_dir_all(&empty));
    let mut cmd = Command::new(spidair_bin());
    cmd.args(["ext", "doctor"])
        .env_clear()
        .env("SPIDAIR_AGENT_DIR", &sb.agent)
        .env("SPIDAIR_EXTENSIONS_DIR", &sb.extensions)
        .env("HOME", &sb.home)
        .env("LOCALAPPDATA", &empty)
        .env("ProgramFiles", &empty)
        .env("ProgramFiles(x86)", &empty)
        .isolate_state(&sb.home);
    let out = ok(cmd.output());
    assert!(out.status.success(), "{}", stderr(&out));
    let want = if cfg!(feature = "gemini") {
        "warning: browser (gemini_answer): not found: set SPIDAIR_BROWSER"
    } else {
        "ok: browser (gemini_answer): not built (the gemini feature is off)"
    };
    assert_eq!(stdout(&out).lines().last(), Some(want), "{}", stdout(&out));
}

#[test]
fn doctor_reports_a_broken_user_extension_and_exits_1() {
    let sb = Sandbox::new();
    let dir = sb.extensions.join("broken");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("extension.toml"), "id = \"broken\"\nversion = \n").unwrap();
    sb.write_settings(&serde_json::json!({ "nativeExtensions": { "disabled": ["ghost"] } }));
    let out = sb.run(&["ext", "doctor"]);
    assert_eq!(out.status.code(), Some(1));
    let text = stdout(&out);
    assert!(
        text.lines()
            .any(|l| l.starts_with("error: broken: ") && l.contains("extension.toml:2")),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|l| l == "warning: ghost: nativeExtensions.disabled names no extension ghost"),
        "{text}"
    );
    assert!(!text.contains("ok\n"));
}

#[test]
fn a_user_extension_is_listed_as_user() {
    let sb = Sandbox::new();
    let dir = sb.extensions.join("mine");
    fs::create_dir_all(&dir).unwrap();
    write_manifest(&dir, "mine", "0.2.0", true);
    let text = stdout(&sb.run(&["ext", "list"]));
    assert_eq!(state_of(&text, "mine"), "validated", "{text}");
    let row = text.lines().find(|l| l.starts_with("mine")).unwrap();
    assert!(
        row.contains("0.2.0") && row.contains("user") && row.contains("yes"),
        "{row}"
    );
}

#[test]
fn a_non_default_user_extension_is_on_and_disable_then_enable_round_trips() {
    let sb = Sandbox::new();
    let dir = sb.extensions.join("opt-in");
    fs::create_dir_all(&dir).unwrap();
    write_manifest(&dir, "opt-in", "0.1.0", false);
    let text = stdout(&sb.run(&["ext", "list"]));
    assert_eq!(
        state_of(&text, "opt-in"),
        "validated",
        "installing is the opt-in: {text}"
    );
    let out = sb.run(&["ext", "disable", "opt-in"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "opt-in: disabled");
    let out = sb.run(&["ext", "enable", "opt-in"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "opt-in: validated");
    // Enabling writes no load position: `order` stays empty.
    assert!(
        sb.settings()["nativeExtensions"]["order"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
}

/// Turning the pdf pack on says where its helper is; turning it on again, or off, says what changed.
#[test]
fn installing_the_pdf_pack_turns_it_on_and_names_its_helper() {
    let sb = Sandbox::new();
    sb.write_settings(&serde_json::json!({ "theme": "dark" }));
    let helper = [("SPIDAIR_PDF_HELPER", "/opt/tools/spidair-pdf")];
    let lines = |args: &[&str]| {
        let out = sb.run_env(args, &helper, &[]);
        assert!(out.status.success(), "{}", stderr(&out));
        stdout(&out).lines().map(str::to_owned).collect::<Vec<_>>()
    };
    let on = lines(&["ext", "install", "pdf"]);
    assert_eq!(on, ["pdf: on", "helper: /opt/tools/spidair-pdf"]);
    assert_eq!(sb.settings(), serde_json::json!({ "theme": "dark", "packs": ["pdf"] }));
    let again = lines(&["ext", "install", "pdf"]);
    assert_eq!(again, ["pdf: on (no change)", "helper: /opt/tools/spidair-pdf"]);
    assert_eq!(lines(&["ext", "disable", "pdf"]), ["pdf: off"]);
    assert_eq!(sb.settings()["packs"], serde_json::json!([]));
}

#[test]
fn disable_names_who_needs_it_and_enable_refuses_until_it_is_back() {
    let sb = Sandbox::new();
    for (id, extra) in [("base", ""), ("top", "requires = [\"base\"]\n")] {
        let dir = sb.extensions.join(id);
        fs::create_dir_all(&dir).unwrap();
        write_manifest(&dir, id, "0.1.0", true);
        let path = dir.join("extension.toml");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(path, format!("{text}{extra}")).unwrap();
    }
    let out = sb.run(&["ext", "disable", "base"]);
    assert_eq!(
        stdout(&out).trim(),
        "base: disabled\ntop: off too, it needs base, which is off"
    );
    let text = stdout(&sb.run(&["ext", "list"]));
    assert_eq!(state_of(&text, "top"), "disabled", "{text}");
    assert!(text.contains("top: needs base, which is off"), "{text}");
    // `top` was already off: switching an unrelated extension does not name it again.
    let out = sb.run(&["ext", "disable", "away"]);
    assert_eq!(stdout(&out).trim(), "away: disabled");
    assert!(sb.run(&["ext", "disable", "top"]).status.success());
    let before = sb.settings();
    let out = sb.run(&["ext", "enable", "top"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("top needs base, which is off"),
        "{}",
        stderr(&out)
    );
    assert_eq!(sb.settings(), before, "a refused enable writes nothing");
    assert!(sb.run(&["ext", "enable", "base"]).status.success());
    let out = sb.run(&["ext", "enable", "top"]);
    assert_eq!(stdout(&out).trim(), "top: validated");
}

#[test]
fn enabling_an_unrelated_extension_is_not_refused_for_another_one_that_is_held_off() {
    let sb = Sandbox::new();
    // `aaa` sorts before every other one and is held off; `zed` needs nothing.
    for (id, extra) in [("base", ""), ("aaa", "requires = [\"base\"]\n"), ("zed", "")] {
        let dir = sb.extensions.join(id);
        fs::create_dir_all(&dir).unwrap();
        write_manifest(&dir, id, "0.1.0", true);
        let path = dir.join("extension.toml");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(path, format!("{text}{extra}")).unwrap();
    }
    assert!(sb.run(&["ext", "disable", "base"]).status.success());
    assert!(sb.run(&["ext", "disable", "zed"]).status.success());
    let out = sb.run(&["ext", "enable", "zed"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "zed: validated");
}

/// A user copy of a built-in is refused, and it is not named as something switching the built-in off also switched off.
#[test]
fn disabling_a_builtin_with_a_user_copy_names_nothing_else() {
    let sb = Sandbox::new();
    let dir = sb.extensions.join("away");
    fs::create_dir_all(&dir).unwrap();
    write_manifest(&dir, "away", "0.1.0", true);
    let out = sb.run(&["ext", "disable", "away"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), "away: disabled");
}

fn write_manifest(dir: &Path, id: &str, version: &str, default_on: bool) {
    let text = format!(
        "id = \"{id}\"\nname = \"{id}\"\nversion = \"{version}\"\napi = \"^1\"\ndefault_on = {default_on}\ndescription = \"d\"\n"
    );
    ok(fs::write(dir.join("extension.toml"), text));
}
