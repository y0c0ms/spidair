#![cfg(target_os = "linux")]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]
//! Idle cost of voice mode (design section 4.5; VM-190). With voice off the engine runs no helper
//! process, no `voice-*` thread and holds no audio file descriptor. The checks read procfs of the running engine
//! (`spidair --mode rpc`, idle on stdin). Linux only: no Windows check is written, so VM-196 is not claimed (see the record).

#[cfg(target_os = "linux")]
mod procfs {
    use crate::support::IsolateState;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};

    /// The helper process name (VM-190).
    pub(super) const HELPER: &str = "spidair-voice-io";

    /// An engine in rpc mode, idle on stdin, with its state in a scratch dir (so the `PipeWire` socket path is ours).
    pub(super) struct Engine {
        child: Child,
        pub(super) pid: u32,
        _root: tempfile::TempDir,
    }

    impl Engine {
        pub(super) fn start() -> Self {
            let root = tempfile::tempdir().unwrap();
            let agent: PathBuf = root.path().join("agent");
            let cwd = root.path().join("cwd");
            std::fs::create_dir_all(&agent).unwrap();
            std::fs::create_dir_all(&cwd).unwrap();
            // A provider with a key, so the engine starts; no prompt is sent, so no request is made.
            let models = serde_json::json!({"providers": {"fake": {"baseUrl": "http://127.0.0.1:9", "api": "openai-completions",
                "apiKey": "fake-key", "models": [{"id": "m", "name": "Fake"}]}}});
            std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
            let settings = serde_json::json!({"defaultProvider": "fake", "defaultModel": "m"});
            std::fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_spidair"));
            cmd.args(["--mode", "rpc", "--no-session"])
                .current_dir(&cwd)
                .env("SPIDAIR_AGENT_DIR", &agent)
                .env("HOME", root.path())
                .env_remove("SPIDAIR_CONFIG")
                .env_remove("SPIDAIR_PROFILE")
                .isolate_state(root.path())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            let child = cmd.spawn().unwrap();
            let pid = child.id();
            Self {
                child,
                pid,
                _root: root,
            }
        }

        /// Waits until the engine has started and is still running (it reads stdin until stdin closes).
        pub(super) fn settle(&mut self) {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            assert!(self.child.try_wait().unwrap().is_none(), "the engine exited at start");
        }
    }

    impl Drop for Engine {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn proc_stat_ppid(pid: u32) -> Option<u32> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The fields after the ')' that ends the command name: the state, then the parent pid.
        let after = stat.rsplit_once(')')?.1;
        after.split_whitespace().nth(1)?.parse().ok()
    }

    /// The pids of the children of `pid` whose command name is `name`. The kernel cuts the command name to 15 bytes.
    pub(super) fn children_named(pid: u32, name: &str) -> Vec<u32> {
        let comm_name = &name[..name.len().min(15)];
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
            .filter(|&child| proc_stat_ppid(child) == Some(pid))
            .filter(|&child| {
                std::fs::read_to_string(format!("/proc/{child}/comm")).is_ok_and(|comm| comm.trim() == comm_name)
            })
            .collect()
    }

    /// The names of the threads of `pid` that start with `prefix`.
    pub(super) fn threads_starting_with(pid: u32, prefix: &str) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|task| std::fs::read_to_string(task.path().join("comm")).ok())
            .map(|comm| comm.trim().to_owned())
            .filter(|comm| comm.starts_with(prefix))
            .collect()
    }

    /// The socket inodes of the `PipeWire` socket(s) listed in `/proc/net/unix`.
    fn pipewire_inodes() -> Vec<String> {
        std::fs::read_to_string("/proc/net/unix")
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("pipewire"))
            .filter_map(|line| line.split_whitespace().nth(6).map(str::to_owned))
            .collect()
    }

    /// The open descriptors of `pid` that are audio devices (`/dev/snd`) or the `PipeWire` socket.
    pub(super) fn audio_fds(pid: u32) -> Vec<String> {
        let inodes = pipewire_inodes();
        let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|fd| std::fs::read_link(fd.path()).ok())
            .map(|target| target.to_string_lossy().into_owned())
            .filter(|target| {
                target.starts_with("/dev/snd")
                    || target
                        .strip_prefix("socket:[")
                        .and_then(|rest| rest.strip_suffix(']'))
                        .is_some_and(|inode| inodes.iter().any(|known| known == inode))
            })
            .collect()
    }

    /// The VM-190 checks: no helper child, no voice thread, no audio descriptor.
    pub(super) fn assert_idle(pid: u32, when: &str) {
        assert_eq!(
            children_named(pid, HELPER),
            Vec::<u32>::new(),
            "{when}: a {HELPER} child runs"
        );
        assert_eq!(
            threads_starting_with(pid, "voice-"),
            Vec::<String>::new(),
            "{when}: a voice thread runs"
        );
        assert_eq!(
            audio_fds(pid),
            Vec::<String>::new(),
            "{when}: an audio descriptor is held"
        );
    }
}

/// VM-190: with the default settings (voice off), the engine runs no helper, no voice thread and holds no audio fd.
#[cfg(target_os = "linux")]
#[test]
fn vm190_idle_with_voice_off() {
    let mut engine = procfs::Engine::start();
    engine.settle();
    procfs::assert_idle(engine.pid, "voice off, started");

    // The control: a child of this process with the helper's name is found, so the empty list above means something.
    let dir = tempfile::tempdir().unwrap();
    let helper = dir.path().join(procfs::HELPER);
    std::os::unix::fs::symlink("/bin/sleep", &helper).unwrap();
    let mut child = std::process::Command::new(&helper).arg("10").spawn().unwrap();
    let found = procfs::children_named(std::process::id(), procfs::HELPER);
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(found, [child.id()], "a child named {} is seen", procfs::HELPER);
}

/// VM-190 in the terminal, where voice can be turned on: the thread and the helper the check looks for are there with
/// voice on, so their absence with voice off means something (rpc mode never starts the voice host).
#[cfg(target_os = "linux")]
#[test]
fn vm190_the_interactive_engine_has_no_voice_thread_until_voice_is_on() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::{Duration, Instant};

    use crate::interactive_pty::Harness;

    let dir = tempfile::tempdir().unwrap();
    let helper = dir.path().join(procfs::HELPER);
    // A shell that reads what it is told and says nothing: its command name stays the script's.
    std::fs::write(&helper, "#!/bin/sh\nwhile read -r line; do :; done\n").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = [("SPIDAIR_VOICE_IO", helper.to_str().unwrap())];
    let start = |on: bool| {
        let h = Harness::new(Vec::new());
        let path = h.agent.join("settings.json");
        let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        settings["voice"] = serde_json::json!({
            "startWithVoice": on, "sttUrl": "http://127.0.0.1:1/stt", "ttsUrl": "http://127.0.0.1:1/tts"
        });
        std::fs::write(&path, settings.to_string()).unwrap();
        let term = h.spawn_with(&["--no-session"], &env);
        term.wait_for("alt+");
        (h, term)
    };

    let (_h, term) = start(false);
    std::thread::sleep(Duration::from_millis(1500));
    procfs::assert_idle(term.pid().unwrap(), "voice off, on screen");
    drop(term);

    let (_h, term) = start(true);
    let pid = term.pid().unwrap();
    let begun = Instant::now();
    while procfs::children_named(pid, procfs::HELPER).is_empty()
        || procfs::threads_starting_with(pid, "voice-").is_empty()
    {
        assert!(
            begun.elapsed() < Duration::from_secs(30),
            "with voice on: helper {:?}, threads {:?}\n{}",
            procfs::children_named(pid, procfs::HELPER),
            procfs::threads_starting_with(pid, "voice-"),
            term.screen()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
