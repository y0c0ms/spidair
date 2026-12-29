//! The browser of the browser view ends with the engine that started it, in a pty: at an exit and at a restart. A browser left
//! behind has no window to close, and it holds the profile, so the next engine could not open its own.
//!
//! Chromium and the daemon are shell scripts that write their pids and sleep. Linux only (`/proc`).

#![cfg(target_os = "linux")]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::json;
use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL, Term};

/// The daemon, Chromium and a helper Chromium starts.
const PROCESSES: usize = 3;
const WAIT: Duration = Duration::from_secs(10);

/// An app with an open browser, and where its processes wrote their pids.
struct Open {
    h: Harness,
    term: Term,
    pids: PathBuf,
    /// The port the "daemon" answers on.
    _port: TcpListener,
}

/// Starts the app and lets the model open the browser view.
fn open() -> Open {
    let h = Harness::new(vec![
        Reply::ToolUse {
            id: "toolu_browser_1".into(),
            name: "enable_tools".into(),
            input: json!({"bundle": "browser_view"}),
            then_text: "The tool is there.".into(),
        },
        Reply::ToolUse {
            id: "toolu_browser_2".into(),
            name: "use_tool".into(),
            input: json!({"name": "browser_view", "arguments": {"action": "open"}}),
            then_text: "The page is open.".into(),
        },
    ]);
    let port = TcpListener::bind("127.0.0.1:0").unwrap();
    let dir = h.agent.with_file_name("browser");
    std::fs::create_dir(&dir).unwrap();
    let pids = dir.join("pids");
    let script = |name: &str, body: &str| {
        let path = dir.join(name);
        let text = format!(
            "#!/bin/sh\numask 077\n{body}\necho $$ >> '{}'\nexec sleep 600\n",
            pids.display()
        );
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    };
    let chromium = script("chromium", &format!("sleep 600 &\necho $! >> '{}'", pids.display()));
    let node = script(
        "node",
        &format!(
            "mkdir -p \"$HOME/.browsermcp\"\nprintf '{{\"port\":{},\"viewToken\":\"t\"}}' > \"$HOME/.browsermcp/daemon.json\"",
            port.local_addr().unwrap().port()
        ),
    );
    let extension = dir.display().to_string();
    let mut term = h.spawn_with(
        &[],
        &[
            ("SPIDAIR_CHROMIUM", &chromium),
            ("SPIDAIR_NODE", &node),
            ("SPIDAIR_BROWSER_EXTENSION", &extension),
            ("SPIDAIR_BROWSERMCP_ENTRY", &node),
        ],
    );
    term.wait_for(MODEL);
    term.type_line("load it");
    term.wait_for("The tool is there.");
    term.type_line("open it");
    term.wait_for("The page is open.");
    let open = Open {
        h,
        term,
        pids,
        _port: port,
    };
    let begun = Instant::now();
    while open.running().len() < PROCESSES {
        assert!(begun.elapsed() < WAIT, "not started:\n{}", open.term.screen());
        std::thread::sleep(Duration::from_millis(20));
    }
    open
}

impl Open {
    /// The pids of the browser's processes that still run.
    fn running(&self) -> Vec<String> {
        let pids = std::fs::read_to_string(&self.pids).unwrap_or_default();
        let runs = |pid: &&str| {
            // `pid (name) state ...`: a dead process nobody has waited for yet is a `Z`.
            std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| !stat.contains(") Z "))
        };
        pids.lines().filter(runs).map(str::to_owned).collect()
    }

    /// All of them end, soon.
    fn all_end(&self, when: &str) {
        let begun = Instant::now();
        while !self.running().is_empty() {
            if begun.elapsed() >= WAIT {
                let left = self.running();
                // The test's own processes are not left behind either.
                std::process::Command::new("kill").arg("-9").args(&left).status().ok();
                panic!("still running after {when}: {left:?}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn the_browser_ends_when_the_app_quits() {
    let mut open = open();
    open.term.quit();
    open.all_end("the exit");
}

#[test]
fn the_browser_ends_when_the_engine_restarts() {
    let mut open = open();
    let next = open.h.second_build();
    open.term.type_line(&format!("/restart {}", next.display()));
    open.term.wait_for("engine restarted:");
    open.all_end("the restart");
    // The engine kept its pid, so it is still their parent: one that nobody waited for has a process entry for good, and the
    // check whether the profile is in use would take it for a running browser.
    let pids = std::fs::read_to_string(&open.pids).unwrap();
    let kept = || pids.lines().any(|pid| Path::new("/proc").join(pid).exists());
    let begun = Instant::now();
    while kept() {
        assert!(begun.elapsed() < WAIT, "an ended process was not waited for: {pids:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    open.term.quit();
}
