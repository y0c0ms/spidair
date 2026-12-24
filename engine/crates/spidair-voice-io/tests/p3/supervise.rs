//! VM-150 and F16: a helper exit or a missed heartbeat turns voice off with a notice that carries a restart control; the
//! TUI and the agent keep running.

use spidair_voice_io::supervise::Supervisor;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn vm150_helper_exit_turns_voice_off_with_a_restart_control() {
    let mut sup = Supervisor::new();
    sup.start();
    let out = sup.helper_exited(Some(1));
    assert!(!out.voice_on, "VM-150: voice is off after the helper exits");
    assert!(
        out.notice.as_ref().is_some_and(|n| n.restart_control),
        "VM-150: the notice carries a restart control"
    );
    assert!(
        out.tui_running && out.agent_running,
        "VM-150: the TUI and the agent keep running"
    );
}

#[test]
fn f16_helper_killed_mid_utterance_keeps_the_tui_and_the_agent() {
    let mut sup = Supervisor::new();
    sup.start();
    sup.utterance_open();
    let out = sup.helper_exited(None);
    assert!(!out.voice_on, "F16: voice is off after the helper is killed");
    assert!(
        out.notice.as_ref().is_some_and(|n| n.restart_control),
        "F16: a restart is offered"
    );
    assert!(
        out.tui_running && out.agent_running,
        "F16: the TUI and the agent keep running"
    );
}

#[test]
fn vm150_missed_heartbeat_turns_voice_off_with_a_restart_control() {
    let mut sup = Supervisor::new();
    sup.start();
    let out = sup.heartbeat_missed();
    assert!(!out.voice_on, "VM-150: a missed heartbeat turns voice off");
    assert!(
        out.notice.as_ref().is_some_and(|n| n.restart_control),
        "VM-150: the notice carries a restart control"
    );
}

#[test]
fn vm150_supervisor_sees_a_killed_helper_process() {
    // The helper's path: nextest's, when the run comes from an archive (CI partitions), else the build's.
    let helper = std::env::var("NEXTEST_BIN_EXE_spidair-voice-io")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair-voice-io").to_owned());
    let mut child = Command::new(helper)
        .arg("--rig")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn the helper: {e}"));
    let mut sup = Supervisor::new();
    sup.start();
    child.kill().unwrap_or_else(|e| panic!("kill the helper: {e}"));
    sup.attach(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    let outcome = loop {
        if let Some(out) = sup.poll() {
            break out;
        }
        assert!(
            Instant::now() < deadline,
            "VM-150: the supervisor did not see the exit within 10 s"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        !outcome.voice_on,
        "VM-150: the supervisor turns voice off when it sees the exit"
    );
}
