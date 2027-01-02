//! `server &` in a bash command: it runs on while spidair does, ends with it, and holds none of spidair's own streams, so
//! whoever reads the output of `spidair -p` is not kept waiting.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};

use crate::support::IsolateState;

const MODEL: &str = "claude-sonnet-4-5";
/// How long the left program would run: the test ends before that only when spidair ended it.
const LEFT_SECS: u32 = 40;

/// The file that a left program writes to while it runs.
fn size(beat: &Path) -> u64 {
    std::fs::metadata(beat).map_or(0, |meta| meta.len())
}

/// Runs `spidair -p` on a reply that has it start `prefix` + a program that writes to a file all the time, and returns how
/// long its output stayed open and whether the program still runs afterwards.
fn run_leaving(prefix: &str) -> (Duration, bool) {
    let root = tempfile::tempdir().unwrap();
    for sub in ["home", "agent", "cwd"] {
        std::fs::create_dir_all(root.path().join(sub)).unwrap();
    }
    let (home, agent, cwd) = (
        root.path().join("home"),
        root.path().join("agent"),
        root.path().join("cwd"),
    );
    std::fs::write(
        cwd.join("beat.sh"),
        format!(
            "for i in $(seq {}); do echo x >> beat; sleep 0.1; done\n",
            LEFT_SECS * 10
        ),
    )
    .unwrap();
    // The command ends once the program has written.
    let command =
        format!("{prefix} bash beat.sh >/dev/null 2>&1 & until [ -s beat ]; do sleep 0.1; done; echo left-it");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mock = runtime.block_on(MockAnthropic::start(vec![Reply::ToolUse {
        id: "toolu_1".into(),
        name: "bash".into(),
        input: json!({ "command": command }),
        then_text: "all-done".into(),
    }]));
    let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": "mock"}}});
    std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
    let exe = std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned());
    let mut cmd = Command::new(exe);
    cmd.args(["-p", "--model", MODEL, "--approve", "yolo", "go"])
        .current_dir(&cwd)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .isolate_state(&home)
        .env("SPIDAIR_AGENT_DIR", &agent)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    // Returns when the process has ended and nobody holds its output any more.
    let out = cmd.output().unwrap();
    let open = started.elapsed();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("all-done"),
        "{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let beat = cwd.join("beat");
    assert!(size(&beat) > 0, "the program never started");
    // One write may be under way.
    std::thread::sleep(Duration::from_millis(300));
    let before = size(&beat);
    std::thread::sleep(Duration::from_secs(2));
    (open, size(&beat) > before)
}

#[test]
fn a_program_left_in_the_background_ends_with_a_print_run_and_holds_no_output() {
    for prefix in ["", "nohup"] {
        let (open, runs) = run_leaving(prefix);
        assert!(
            open < Duration::from_secs(u64::from(LEFT_SECS) - 10),
            "{prefix:?}: the output stayed open for {open:?}"
        );
        assert!(!runs, "{prefix:?}: the program outlived spidair");
    }
}

/// The same at the end of an interactive session: what was started with `nohup` goes on.
#[cfg(target_os = "linux")]
#[test]
fn quitting_ends_a_program_left_in_the_background_and_not_a_detached_one() {
    use crate::interactive_pty::Harness;

    let write = |name: &str| format!("bash -c 'for i in $(seq 300); do echo x >> {name}; sleep 0.1; done'");
    let command = format!(
        "{} >/dev/null 2>&1 & until [ -s plain ]; do sleep 0.1; done",
        write("plain")
    );
    let detached = format!(
        "nohup {} >/dev/null 2>&1 & until [ -s kept ]; do sleep 0.1; done",
        write("kept")
    );
    let bash = |id: &str, command: &str, then_text: &str| Reply::ToolUse {
        id: id.into(),
        name: "bash".into(),
        input: json!({ "command": command }),
        then_text: then_text.into(),
    };
    let h = Harness::new(vec![
        bash("toolu_1", &command, "first is up"),
        bash("toolu_2", &detached, "second is up"),
    ]);
    let grows = |name: &str| {
        let before = size(&h.cwd.join(name));
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            if size(&h.cwd.join(name)) > before {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    };
    let mut term = h.spawn(&["--approve", "yolo"]);
    term.wait_for(crate::interactive_pty::MODEL);
    term.type_line("start the first");
    term.wait_for("first is up");
    term.type_line("start the second");
    term.wait_for("second is up");
    assert!(grows("plain"), "a later command ended it");
    term.quit();
    std::thread::sleep(Duration::from_millis(300));
    assert!(!grows("plain"), "it outlived the quit");
    assert!(grows("kept"), "nohup did not hold");
    // It ends by itself within 30 s; its folder goes before.
}
