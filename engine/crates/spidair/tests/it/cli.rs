//! The `spidair` binary against a mock OpenAI-compatible server: print mode, tools, sessions, resume, json mode,
//! the line mode.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::interactive_pty::{Harness, MODEL, wait_for_requests};
use crate::support::IsolateState;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// One scripted model response.
#[derive(Clone)]
enum Reply {
    Text(&'static str),
    /// Calls tool `.0` with arguments `.1`.
    Tool(&'static str, Value),
    Status(u16),
    /// Starts streaming, then never finishes (only the unix tests use it).
    #[cfg(unix)]
    Stall,
}

fn chunk(delta: &Value, finish: Option<&str>) -> String {
    let c = json!({"id": "x", "object": "chat.completion.chunk", "model": "m",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
    format!("data: {c}\n\n")
}

fn http_response(reply: &Reply) -> String {
    let sse = |body: String| {
        format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{body}data: [DONE]\n\n")
    };
    match reply {
        Reply::Text(t) => {
            let (a, b) = t.split_at(t.len() / 2);
            sse([
                chunk(&json!({"role": "assistant", "content": a}), None),
                chunk(&json!({"content": b}), None),
                chunk(&json!({}), Some("stop")),
            ]
            .concat())
        }
        Reply::Tool(name, args) => {
            let call = json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                "function": {"name": name, "arguments": args.to_string()}}]});
            sse([chunk(&call, None), chunk(&json!({}), Some("tool_calls"))].concat())
        }
        #[cfg(unix)]
        Reply::Stall => {
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
            format!(
                "{head}{}",
                chunk(&json!({"role": "assistant", "content": "Wait"}), None)
            )
        }
        Reply::Status(code) => {
            let body = r#"{"error":{"message":"bad request"}}"#;
            format!(
                "HTTP/1.1 {code} Error\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
        }
    }
}

/// A mock chat completions server: answers with `replies` in order (the last one repeats) and records the
/// request bodies.
struct Mock {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

async fn read_request(sock: &mut tokio::net::TcpStream) -> Option<Value> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        let text = String::from_utf8_lossy(&buf);
        let Some(head_end) = text.find("\r\n\r\n") else {
            continue;
        };
        let len = text[..head_end]
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().parse::<usize>())
            })
            .and_then(Result::ok)
            .unwrap_or(0);
        if buf.len() >= head_end + 4 + len {
            return serde_json::from_slice(&buf[head_end + 4..head_end + 4 + len]).ok();
        }
    }
}

async fn serve(replies: Vec<Reply>, seen: Arc<Mutex<Vec<Value>>>, port: std::sync::mpsc::Sender<u16>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    port.send(listener.local_addr().unwrap().port()).unwrap();
    let mut next = 0;
    loop {
        let (mut sock, _) = listener.accept().await.unwrap();
        let Some(body) = read_request(&mut sock).await else {
            continue;
        };
        seen.lock().unwrap().push(body);
        let reply = &replies[next.min(replies.len() - 1)];
        next += 1;
        let response = http_response(reply);
        #[cfg(unix)]
        let stall = matches!(reply, Reply::Stall);
        tokio::spawn(async move {
            let _ = sock.write_all(response.as_bytes()).await;
            #[cfg(unix)]
            if stall {
                tokio::time::sleep(std::time::Duration::from_mins(1)).await;
            }
            let _ = sock.shutdown().await;
        });
    }
}

impl Mock {
    fn start(replies: Vec<Reply>) -> Self {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = std::sync::mpsc::channel();
        let seen = requests.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(serve(replies, seen, tx));
        });
        let port = rx.recv().unwrap();
        Self {
            url: format!("http://127.0.0.1:{port}/v1"),
            requests,
        }
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

/// A temp agent dir configured for the mock, and a temp working dir.
struct Env {
    root: tempfile::TempDir,
    agent: PathBuf,
    cwd: PathBuf,
}

impl Env {
    fn new(name: &str, mock: &Mock) -> Self {
        let root = tempfile::Builder::new()
            .prefix(&format!("spidair-cli-{name}"))
            .tempdir()
            .unwrap();
        let (agent, cwd) = (root.path().join("agent"), root.path().join("work"));
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let models = json!({"providers": {"mock": {"baseUrl": mock.url, "api": "openai-completions",
            "apiKey": "fake-key", "models": [{"id": "m", "name": "Mock"}]}}});
        std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "mock", "defaultModel": "m"});
        std::fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
        Self { root, agent, cwd }
    }

    /// A package root as the launcher has one (`ROOT` in `bin/spidair.mjs`): `config/spidair.config.json` and the
    /// skill folders next to it. Returns that config file.
    fn package(&self) -> PathBuf {
        let config = self.root.path().join("pkg/config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("spidair.config.json"), "{}").unwrap();
        config.join("spidair.config.json")
    }

    fn command(&self, args: &[&str]) -> Command {
        let bin = std::env::var_os("NEXTEST_BIN_EXE_spidair")
            .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from);
        let mut cmd = Command::new(bin);
        cmd.args(args)
            .current_dir(&self.cwd)
            .env("SPIDAIR_AGENT_DIR", &self.agent)
            .env_remove("SPIDAIR_PROFILE")
            .isolate_state(self.root.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn run(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = self.command(args).spawn().unwrap();
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    }

    /// [`Env::run`] with `SPIDAIR_PROFILE` set to `profile`.
    fn run_as(&self, profile: &str, args: &[&str], stdin: &str) -> Output {
        let mut cmd = self.command(args);
        cmd.env("SPIDAIR_PROFILE", profile);
        let mut child = cmd.spawn().unwrap();
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    }

    /// Session files: `sessions/<encoded cwd>/<file>.jsonl`.
    fn sessions(&self) -> Vec<PathBuf> {
        let list = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
        list(&self.agent.join("sessions"))
            .flat_map(|d| list(&d).collect::<Vec<_>>())
            .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
            .collect()
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Roles of the messages in a chat completions request.
fn roles(req: &Value) -> Vec<String> {
    req["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn version() {
    let mock = Mock::start(vec![Reply::Text("x")]);
    let out = Env::new("version", &mock).run(&["--version"], "");
    assert!(out.status.success());
    // The version line names the version and the commit the build came from (see `build_identity`).
    let line = text(&out.stdout);
    assert!(
        line.starts_with(&format!("spidair {} (", env!("CARGO_PKG_VERSION"))),
        "{line}"
    );
    assert!(spidair_update::commit_of_version_line(line.trim()).is_some(), "{line}");
}

#[test]
fn print_mode_answers_with_the_default_system_prompt() {
    let mock = Mock::start(vec![Reply::Text("Hello there")]);
    let env = Env::new("print", &mock);
    std::fs::write(env.cwd.join("AGENTS.md"), "Always be kind.").unwrap();
    // The interactive profile: the full tool set and Pi's prompt (headless would send the four lean tools).
    let out = env.run_as("interactive", &["-p", "say hi"], "");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "Hello there\n");
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["model"], "m");
    assert!(reqs[0]["stream"].as_bool().unwrap());
    let system = reqs[0]["messages"][0]["content"].as_str().unwrap();
    assert!(system.starts_with("You are a coding assistant"), "{system}");
    assert!(system.contains("Always be kind.") && system.contains("- read: Read file contents"));
    let user = &reqs[0]["messages"].as_array().unwrap().last().unwrap()["content"];
    assert!(user.to_string().contains("say hi"));
    let tools: Vec<&str> = reqs[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    // The operator's steer: the core set is `read`, `bash`, `write` and `edit`, and `bash` carries the file
    // operations (ls, grep, find), as in Node, whose tool list offers no such tools. The old `ls`, `grep` and `find`
    // schemas are gone from every request.
    for t in ["read", "bash", "edit", "write"] {
        assert!(tools.contains(&t), "{t} missing from {tools:?}");
    }
    for t in ["ls", "grep", "find"] {
        assert!(
            !tools.contains(&t),
            "{t} is folded into bash and must not be offered: {tools:?}"
        );
    }
}

#[test]
fn print_mode_starts_with_no_ca_certificates() {
    // A minimal image has no certificate store: SSL_CERT_FILE is an empty file and SSL_CERT_DIR an empty dir, so the
    // platform store loads nothing. The plain http provider must still answer.
    let mock = Mock::start(vec![Reply::Text("Hello there")]);
    let env = Env::new("no-ca", &mock);
    let cert_dir = env.root.path().join("no-certs");
    std::fs::create_dir_all(&cert_dir).unwrap();
    let cert_file = env.root.path().join("no-certs.pem");
    std::fs::write(&cert_file, "").unwrap();
    let mut cmd = env.command(&["-p", "say hi"]);
    cmd.env("SSL_CERT_FILE", &cert_file).env("SSL_CERT_DIR", &cert_dir);
    let mut child = cmd.spawn().unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "Hello there\n");
    assert_eq!(mock.requests().len(), 1);
}

#[test]
fn piped_stdin_joins_the_prompt() {
    let mock = Mock::start(vec![Reply::Text("ok")]);
    let env = Env::new("stdin", &mock);
    let out = env.run(&["-p", "--no-session", "second"], "first ");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let last = mock.requests()[0]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .to_string();
    assert!(last.contains(r"first\nsecond"), "{last}");
    assert_eq!(env.sessions(), Vec::<PathBuf>::new());
}

/// Without `-p` and without a terminal, the words were dropped and the exit code said success.
#[test]
fn words_without_a_terminal_are_the_first_prompt() {
    let mock = Mock::start(vec![Reply::Text("fixed")]);
    let env = Env::new("words", &mock);
    let out = env.run(&["--no-session", "fix", "the", "bug"], "");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(mock.requests().len(), 1);
    assert!(mock.requests()[0]["messages"].to_string().contains("fix the bug"));
    assert!(text(&out.stdout).contains("fixed"), "{}", text(&out.stdout));
}

/// One byte that is not UTF-8 dropped the whole input, and the model answered without it.
#[test]
fn piped_input_in_another_encoding_reaches_the_model() {
    let mock = Mock::start(vec![Reply::Text("ok")]);
    let env = Env::new("latin1", &mock);
    let mut child = env.command(&["-p", "--no-session", "summarise"]).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"\xe9 IMPORTANT\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(mock.requests()[0]["messages"].to_string().contains("IMPORTANT"));
}

/// Waits until `child` handles SIGTERM itself (the kernel's list of its caught signals has it).
#[cfg(target_os = "linux")]
fn wait_for_the_handler(child: &std::process::Child) {
    let status = format!("/proc/{}/status", child.id());
    let deadline = std::time::Instant::now() + CHILD_WAIT;
    let handles = || {
        let text = std::fs::read_to_string(&status).unwrap();
        let caught = text.lines().find_map(|line| line.strip_prefix("SigCgt:")).unwrap();
        u64::from_str_radix(caught.trim(), 16).unwrap() & (1 << 14) != 0
    };
    while !handles() {
        assert!(std::time::Instant::now() < deadline, "no SIGTERM handler");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Sends SIGTERM to `child` and waits for its exit code, bounded.
#[cfg(target_os = "linux")]
fn exit_after_sigterm(child: &mut std::process::Child) -> Option<i32> {
    let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
    let deadline = std::time::Instant::now() + CHILD_WAIT;
    while std::time::Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    child.kill().unwrap();
    None
}

/// The process that starts `spidair -p` can keep its end of the pipe open: the read then never ends, and a stop was not heard.
#[cfg(target_os = "linux")]
#[test]
fn print_mode_stops_while_its_input_is_still_open() {
    let mock = Mock::start(vec![Reply::Text("never asked")]);
    let env = Env::new("open-stdin", &mock);
    let mut child = env.command(&["-p", "--no-session", "a task"]).spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    wait_for_the_handler(&child);
    assert_eq!(exit_after_sigterm(&mut child), Some(143));
    drop(stdin);
    assert_eq!(mock.requests().len(), 0);
}

#[test]
fn tool_round_trip_reads_a_file() {
    let mock = Mock::start(vec![
        Reply::Tool("read", json!({"path": "notes.txt"})),
        Reply::Text("The file says pineapple."),
    ]);
    let env = Env::new("tool", &mock);
    std::fs::write(env.cwd.join("notes.txt"), "pineapple\n").unwrap();
    let out = env.run(&["-p", "what is in notes.txt?"], "");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "The file says pineapple.\n");
    assert!(text(&out.stderr).contains("[read] notes.txt"), "{}", text(&out.stderr));
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(roles(&reqs[1]), ["system", "user", "assistant", "tool"]);
    assert!(reqs[1]["messages"][3]["content"].to_string().contains("pineapple"));
}

#[test]
fn session_is_written_and_resumed() {
    let mock = Mock::start(vec![Reply::Text("Answer one"), Reply::Text("Answer two")]);
    let env = Env::new("session", &mock);
    let out = env.run(&["-p", "first question"], "");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let files = env.sessions();
    assert_eq!(files.len(), 1);
    let entries: Vec<Value> = std::fs::read_to_string(&files[0])
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let types: Vec<&str> = entries.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(
        types,
        ["session", "model_change", "thinking_level_change", "message", "message"]
    );
    // Compare canonical forms: the temp dir may be an 8.3 or symlinked path, and canonicalize adds the Windows
    // verbatim prefix (\\?\) to both sides alike.
    let header_cwd = std::fs::canonicalize(entries[0]["cwd"].as_str().unwrap()).unwrap();
    assert_eq!(header_cwd, env.cwd.canonicalize().unwrap());
    assert_eq!(
        (entries[1]["provider"].as_str(), entries[1]["modelId"].as_str()),
        (Some("mock"), Some("m"))
    );
    for pair in entries[1..].windows(2) {
        assert_eq!(pair[1]["parentId"], pair[0]["id"]);
    }
    assert_eq!(entries[3]["message"]["role"], "user");
    assert_eq!(entries[4]["message"]["role"], "assistant");
    assert_eq!(entries[4]["message"]["content"][0]["text"], "Answer one");
    check_resume(&env, &mock, &files[0]);
}

#[test]
fn session_flag_creates_a_missing_file() {
    let mock = Mock::start(vec![Reply::Text("first"), Reply::Text("second")]);
    let env = Env::new("session-path", &mock);
    let file = env.cwd.join("runs/one/session.jsonl");
    let path = file.to_string_lossy().into_owned();
    let out = env.run(&["-p", "--session", &path, "first question"], "");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(file.exists(), "--session must create the missing file");
    assert!(env.sessions().is_empty(), "no session in the default directory");
    let out = env.run(&["-p", "--session", &path, "second question"], "");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let reqs = mock.requests();
    assert_eq!(
        roles(&reqs[1]),
        ["system", "user", "assistant", "user"],
        "the second run reopens the file"
    );
}

fn check_resume(env: &Env, mock: &Mock, file: &Path) {
    let out = env.run(&["-c", "-p", "what did I ask?"], "");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "Answer two\n");
    let req = &mock.requests()[1];
    assert_eq!(roles(req), ["system", "user", "assistant", "user"]);
    assert!(req["messages"][1]["content"].to_string().contains("first question"));
    assert_eq!(env.sessions().len(), 1);
    let lines = std::fs::read_to_string(file).unwrap().lines().count();
    assert_eq!(lines, 7);
    let ctx = spidair_session::Session::open(file).unwrap().build_context().unwrap();
    let roles: Vec<&str> = ctx.messages.iter().map(spidair_types::Message::role).collect();
    assert_eq!(roles, ["user", "assistant", "user", "assistant"]);
    assert_eq!(ctx.model.unwrap().model_id, "m");
}

#[test]
fn json_mode_prints_one_event_per_line() {
    let mock = Mock::start(vec![Reply::Text("Hi")]);
    let out = Env::new("json", &mock).run(&["--mode", "json", "--no-session", "hello"], "");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let events: Vec<Value> = text(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types.first(), Some(&"agent_start"));
    assert_eq!(types.last(), Some(&"agent_end"));
    assert!(types.contains(&"message_update") && types.contains(&"message_end"));
}

#[test]
fn provider_error_exits_1() {
    let mock = Mock::start(vec![Reply::Status(400)]);
    let out = Env::new("error", &mock).run(&["-p", "--no-session", "hi"], "");
    assert_eq!(out.status.code(), Some(1));
    assert_ne!(text(&out.stderr), "");
}

#[test]
fn line_mode_answers_until_quit() {
    let mock = Mock::start(vec![Reply::Text("One"), Reply::Text("Two")]);
    let env = Env::new("lines", &mock);
    let out = env.run(&["--no-session"], "first\n\nsecond\n/quit\nnever\n");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "> One\n> > Two\n> ");
    assert_eq!(mock.requests().len(), 2);
    let out = env.run(&["--no-session"], "third\n");
    assert!(out.status.success());
    assert_eq!(text(&out.stdout), "> Two\n> ");
}

#[test]
fn line_mode_turns_are_listed_by_rewind() {
    let mock = Mock::start(vec![Reply::Text("One")]);
    let env = Env::new("rewind", &mock);
    let out = env.run(&[], "first prompt\n/rewind\n");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    assert!(shown.contains("#1  "), "{shown}");
    assert!(shown.contains("0 file(s)  first prompt"), "{shown}");
    assert!(shown.contains("Rewind to turn (number, empty to cancel): "), "{shown}");
    assert!(shown.contains("rewind: cancelled, nothing changed"), "{shown}");
    // The turn is a manifest in the checkpoints directory next to the session file.
    let session = env.sessions().pop().unwrap();
    let manifest = session
        .with_extension("")
        .join("checkpoints")
        .join("turns")
        .join("1.json");
    assert!(std::fs::read_to_string(manifest).unwrap().contains("first prompt"));
}

#[test]
fn line_mode_quit_with_arguments_is_a_prompt() {
    // Pi quits only on the bare `/quit`: `/quit now` goes to the model, and the line after it is still read.
    let mock = Mock::start(vec![Reply::Text("Sent.")]);
    let out = Env::new("quit-args", &mock).run(&["--no-session"], "/quit now\n");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(mock.requests().len(), 1);
    let user = &mock.requests()[0]["messages"];
    assert!(user.to_string().contains("/quit now"), "{user}");
    assert_eq!(text(&out.stdout), "> Sent.\n> ");
}

/// How long a child may take to answer, or to exit once its input closed. A wait past it fails with what the child
/// printed so far, instead of hanging the run.
const CHILD_WAIT: std::time::Duration = std::time::Duration::from_mins(1);

/// Appends what `pipe` produces to `sink` until its end.
fn copy_until_eof(mut pipe: impl std::io::Read, sink: &Mutex<Vec<u8>>) {
    let mut chunk = [0u8; 1024];
    while let Ok(n @ 1..) = pipe.read(&mut chunk) {
        sink.lock().unwrap().extend_from_slice(&chunk[..n]);
    }
}

/// A child's stdout and stderr, read on threads from the start, so a snapshot shows what arrived before a timeout.
struct Captured {
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
}

impl Captured {
    fn new(child: &mut std::process::Child) -> Self {
        fn pump(pipe: impl std::io::Read + Send + 'static) -> Arc<Mutex<Vec<u8>>> {
            let buf = Arc::new(Mutex::new(Vec::new()));
            let sink = buf.clone();
            std::thread::spawn(move || copy_until_eof(pipe, &sink));
            buf
        }
        Self {
            stdout: pump(child.stdout.take().unwrap()),
            stderr: pump(child.stderr.take().unwrap()),
        }
    }

    fn snapshot(&self) -> String {
        let show = |b: &Arc<Mutex<Vec<u8>>>| text(&b.lock().unwrap());
        format!(
            "stdout so far:\n{}\nstderr so far:\n{}",
            show(&self.stdout),
            show(&self.stderr)
        )
    }

    /// Waits for the child to exit within [`CHILD_WAIT`]; kills it and panics with the output otherwise.
    fn finish(&self, child: &mut std::process::Child) -> std::process::ExitStatus {
        let deadline = std::time::Instant::now() + CHILD_WAIT;
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status;
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "the child did not exit within {CHILD_WAIT:?} of its input closing\n{}",
                    self.snapshot()
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

/// A stop during a run that a job's result had started ended the run and not the process: the next line was sent as a prompt.
#[cfg(target_os = "linux")]
#[test]
fn line_mode_stops_during_a_run_a_job_started() {
    let job = json!({"command": "sleep 0.3; echo job-output", "background": true});
    let mock = Mock::start(vec![Reply::Tool("bash", job), Reply::Text("Started it."), Reply::Stall]);
    let env = Env::new("job-stop", &mock);
    let mut child = env
        .command(&["--no-session"])
        .env("SPIDAIR_JOB_GRACE_MS", "0")
        .spawn()
        .unwrap();
    let captured = Captured::new(&mut child);
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"run it in the background\n").unwrap();
    let deadline = std::time::Instant::now() + CHILD_WAIT;
    while !text(&captured.stdout.lock().unwrap()).contains("Wait") {
        assert!(std::time::Instant::now() < deadline, "{}", captured.snapshot());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(exit_after_sigterm(&mut child), Some(143), "{}", captured.snapshot());
    drop(stdin);
}

#[test]
fn line_mode_shows_job_results_that_arrive_while_idle() {
    let job = json!({"command": "sleep 0.3; echo job-output", "background": true});
    let mock = Mock::start(vec![
        Reply::Tool("bash", job),
        Reply::Text("Started it."),
        Reply::Text("The job printed job-output."),
    ]);
    let env = Env::new("job", &mock);
    // No job grace: the 0.3 s job would otherwise be answered inline, with no receipt and no later delivery.
    let mut child = env
        .command(&["--no-session"])
        .env("SPIDAIR_JOB_GRACE_MS", "0")
        .spawn()
        .unwrap();
    let captured = Captured::new(&mut child);
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"run it in the background\n").unwrap();
    // The job result starts the third run while the line loop is idle. Bounded: a run that never starts fails here.
    let deadline = std::time::Instant::now() + CHILD_WAIT;
    while mock.requests().len() < 3 {
        assert!(
            std::time::Instant::now() < deadline,
            "the job result never started a run (requests: {}) within {CHILD_WAIT:?}\n{}",
            mock.requests().len(),
            captured.snapshot()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // The third answer is streamed and printed after its request arrives; stdin closing first ends the run before the
    // print. Wait for the printed answer and the next prompt instead of a fixed sleep (1.5 s failed merge gates under
    // coverage load three times, 2026-12-06/07).
    let deadline = std::time::Instant::now() + CHILD_WAIT;
    while !text(&captured.stdout.lock().unwrap()).contains("The job printed job-output.\n> ") {
        assert!(
            std::time::Instant::now() < deadline,
            "the third answer was never printed within {CHILD_WAIT:?}\n{}",
            captured.snapshot()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    drop(stdin);
    let status = captured.finish(&mut child);
    let (stdout, stderr) = (
        text(&captured.stdout.lock().unwrap()),
        text(&captured.stderr.lock().unwrap()),
    );
    assert!(status.success(), "exit {status}\n{}", captured.snapshot());
    assert!(
        stdout.contains("Started it.\n> The job printed job-output.\n> "),
        "{stdout}"
    );
    assert!(stderr.contains("[bash] sleep 0.3; echo job-output"), "{stderr}");
    assert!(stderr.contains("] done: "), "{stderr}");
    assert!(mock.requests()[2]["messages"].to_string().contains("job-output"));
}

/// Sends SIGINT to `child` once its stdout shows `marker`; returns the stdout read so far.
#[cfg(unix)]
fn interrupt_after(child: &mut std::process::Child, marker: &str) -> String {
    let mut stdout = child.stdout.take().unwrap();
    let mut seen = String::new();
    read_until(&mut stdout, &mut seen, 0, marker);
    sigint(child);
    seen
}

/// Reads `stdout` onto `seen` until `marker` shows at or after byte `from`.
#[cfg(unix)]
fn read_until(stdout: &mut std::process::ChildStdout, seen: &mut String, from: usize, marker: &str) {
    use std::io::Read;
    let mut buf = [0u8; 256];
    while !seen[from..].contains(marker) {
        let n = stdout.read(&mut buf).unwrap();
        assert_ne!(n, 0, "output ended before {marker:?}: {seen}");
        seen.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
}

#[cfg(unix)]
fn sigint(child: &std::process::Child) {
    let pid = child.id().to_string();
    assert!(Command::new("kill").args(["-INT", &pid]).status().unwrap().success());
}

#[cfg(unix)]
#[test]
fn ctrl_c_aborts_the_run() {
    let mock = Mock::start(vec![Reply::Stall]);
    let env = Env::new("abort", &mock);
    let mut child = env.command(&["-p", "--no-session", "hi"]).spawn().unwrap();
    drop(child.stdin.take());
    assert_eq!(interrupt_after(&mut child, "Wait"), "Wait");
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("abort"), "{}", text(&out.stderr));
}

#[cfg(unix)]
#[test]
fn ctrl_c_twice_quits_the_line_mode() {
    let mock = Mock::start(vec![Reply::Stall]);
    let env = Env::new("quit", &mock);
    let mut child = env.command(&["--no-session"]).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"hi\n").unwrap();
    // Kept open to the end: the line mode writes its next prompt after the first Ctrl-C.
    let mut stdout = child.stdout.take().unwrap();
    let mut seen = String::new();
    read_until(&mut stdout, &mut seen, 0, "Wait");
    assert_eq!(seen, "> Wait");
    sigint(&child);
    let aborted_at = seen.len();
    read_until(&mut stdout, &mut seen, aborted_at, "> ");
    assert!(child.try_wait().unwrap().is_none(), "the first Ctrl-C only aborts");
    sigint(&child);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
}

/// The processes of session `session` that run (a zombie has ended).
#[cfg(target_os = "linux")]
fn session_members(session: u32) -> Vec<u32> {
    let procs = std::fs::read_dir("/proc").unwrap().filter_map(Result::ok);
    procs
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            // `pid (comm) state ppid pgrp session ...`
            let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
            let state = fields.next()?;
            let in_it = fields.nth(2)?.parse() == Ok(session);
            (in_it && state != "Z").then_some(pid)
        })
        .collect()
}

/// A SIGTERM to the engine while a background job ignores SIGTERM: the engine exits, and nothing of the job is left.
#[cfg(target_os = "linux")]
#[test]
fn a_stopped_engine_leaves_no_process_of_a_job_that_ignores_sigterm() {
    let command = "trap '' TERM; echo $$ > shell.pid.new; mv shell.pid.new shell.pid; sleep 30 & wait; sleep 30";
    let job = json!({"command": command, "background": true});
    let mock = Mock::start(vec![Reply::Tool("bash", job), Reply::Stall]);
    let env = Env::new("sigterm-job", &mock);
    let mut child = env
        .command(&["-p", "--no-session", "start it"])
        .env("SPIDAIR_JOB_GRACE_MS", "0")
        .spawn()
        .unwrap();
    drop(child.stdin.take());
    let captured = Captured::new(&mut child);
    let pid_file = env.cwd.join("shell.pid");
    let deadline = std::time::Instant::now() + CHILD_WAIT;
    let shell: u32 = loop {
        let read = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|t| t.trim().parse().ok());
        if let Some(pid) = read.filter(|_| mock.requests().len() == 2) {
            break pid;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the job never started\n{}",
            captured.snapshot()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let pid = child.id().to_string();
    assert!(Command::new("kill").args(["-TERM", &pid]).status().unwrap().success());
    let status = captured.finish(&mut child);
    // A SIGKILL sent just before the exit takes a moment to show.
    std::thread::sleep(std::time::Duration::from_millis(200));
    let left = session_members(shell);
    for pid in &left {
        let _ = Command::new("kill").args(["-KILL", &pid.to_string()]).status();
    }
    assert_eq!(status.code(), Some(143), "{}", captured.snapshot());
    assert!(left.is_empty(), "left after the exit: {left:?}");
}

/// Print mode with `SPIDAIR_PROFILE` (or none) and an optional saved `workspaceBrief` toggle; returns the request.
fn print_request(name: &str, profile: Option<&str>, brief: Option<bool>) -> Value {
    let mock = Mock::start(vec![Reply::Text("ok")]);
    let env = Env::new(name, &mock);
    std::fs::write(env.cwd.join("README.md"), "Project readme.\n").unwrap();
    if let Some(on) = brief {
        let settings = json!({"defaultProvider": "mock", "defaultModel": "m", "workspaceBrief": {"enabled": on}});
        std::fs::write(env.agent.join("settings.json"), settings.to_string()).unwrap();
    }
    let mut cmd = env.command(&["-p", "say hi"]);
    cmd.env_remove("SPIDAIR_PROFILE");
    if let Some(p) = profile {
        cmd.env("SPIDAIR_PROFILE", p);
    }
    let mut child = cmd.spawn().unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 1);
    reqs.into_iter().next().unwrap()
}

/// The text of the request's last user message (the prompt, with the brief when it is on).
fn last_user(req: &Value) -> String {
    req["messages"].as_array().unwrap().last().unwrap()["content"].to_string()
}

#[test]
fn headless_profile_gets_the_lean_prompt_and_no_brief() {
    let req = print_request("lean-headless", Some("headless"), None);
    let system = req["messages"][0]["content"].as_str().unwrap();
    assert!(
        system.contains("<docs>\nPi documentation is not needed in this run.\n</docs>"),
        "{system}"
    );
    assert!(
        system.contains("<efficiency>\nBatch independent read-only tool calls"),
        "{system}"
    );
    // A print run carries no brief: measured 2026-12-01, Node's `-p` sends a 36-character user turn and no
    // <workspace> block, and this run used to pay ~3.7k tokens for one.
    let user = last_user(&req);
    assert!(user.contains("say hi"), "{user}");
    assert!(!user.contains("<workspace>"), "a print run gets no brief: {user}");
}

#[test]
fn interactive_run_keeps_the_pi_prompt_and_gets_no_brief_in_a_print_run() {
    let req = print_request("plain", Some("interactive"), None);
    let system = req["messages"][0]["content"].as_str().unwrap();
    assert!(
        !system.contains("<efficiency>") && !system.contains("Pi documentation is not needed"),
        "{system}"
    );
    assert!(
        !last_user(&req).contains("<workspace>"),
        "a -p run sends no brief: {}",
        last_user(&req)
    );
}

#[test]
fn unset_profile_with_print_and_piped_stdin_is_interactive() {
    // No SPIDAIR_PROFILE: the default is interactive (Node's resolveProfileName), so Pi's own prompt — but a print
    // run sends no brief (Node's `-p` measured 2026-12-01).
    let req = print_request("unset-print", None, None);
    let system = req["messages"][0]["content"].as_str().unwrap();
    assert!(
        !system.contains("<efficiency>") && !system.contains("Pi documentation is not needed"),
        "{system}"
    );
    assert!(!last_user(&req).contains("<workspace>"), "{}", last_user(&req));
}

#[test]
fn saved_setting_overrides_the_profile_default_for_the_brief() {
    let off = print_request("brief-off-headless", Some("headless"), Some(false));
    assert!(!last_user(&off).contains("<workspace>"));
    let off_interactive = print_request("brief-off-interactive", Some("interactive"), Some(false));
    assert!(!last_user(&off_interactive).contains("<workspace>"));
    let on = print_request("brief-on-plain", None, Some(true));
    assert!(last_user(&on).contains("<workspace>"));

    // A print run sends no brief by itself, so a saved "off" shows only where the default is on: the TUI.
    let h = Harness::new(vec![spidair_testkit::mock_anthropic::Reply::Text("ok".into())]);
    std::fs::write(h.cwd.join("README.md"), "Something for a brief to tell.\n").unwrap();
    let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL, "workspaceBrief": {"enabled": false}});
    std::fs::write(h.agent.join("settings.json"), settings.to_string()).unwrap();
    let mut term = h.spawn_with(&[], &[("SPIDAIR_PROFILE", "interactive")]);
    term.wait_for(MODEL);
    term.type_line("say hi");
    let sent = wait_for_requests(&h.mock, 1)[0]["messages"].to_string();
    assert!(sent.contains("say hi"), "{sent}");
    assert!(!sent.contains("<workspace>"), "saved off: {sent}");
}

#[test]
fn skill_text_follows_the_briefed_prompt() {
    // Skill injection on (user settings), cluster skills from the package root `SPIDAIR_CONFIG` names (a fixture
    // written here, not the checkout's skills-cluster), a brief-on prompt.
    let mock = Mock::start(vec![Reply::Text("ok")]);
    let env = Env::new("skill-order", &mock);
    std::fs::write(env.cwd.join("README.md"), "Project readme.\n").unwrap();
    let settings = json!({"defaultProvider": "mock", "defaultModel": "m", "workspaceBrief": {"enabled": true}});
    std::fs::write(env.agent.join("settings.json"), settings.to_string()).unwrap();
    let user_settings = env.agent.join("user-settings.json");
    std::fs::write(&user_settings, r#"{"skillInject":{"enabled":true}}"#).unwrap();
    let cluster = env.root.path().join("pkg/skills-cluster");
    let prompt = "Reach cluster nodes with kubectl, SSH, sudo and k3s API tokens.";
    write_skill(&cluster, "fixture-access", "fixture-access", prompt);
    for (i, topic) in [
        "gardening tomatoes basil",
        "baking sourdough bread",
        "knitting wool scarves",
    ]
    .iter()
    .enumerate()
    {
        write_skill(
            &cluster,
            &format!("filler-{i}"),
            &format!("filler-{i}"),
            &format!("Notes on {topic}."),
        );
    }
    // The interactive profile: skill injection is off in headless. The brief is on here by the saved setting (and
    // by default).
    let mut cmd = env.command(&["-p", prompt]);
    cmd.env("SPIDAIR_SKILLS", "cluster")
        .env("SPIDAIR_USER_SETTINGS", &user_settings)
        .env("SPIDAIR_CONFIG", env.package())
        .env("SPIDAIR_PROFILE", "interactive");
    let mut child = cmd.spawn().unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let req = mock.requests().into_iter().next().unwrap();
    let messages = req["messages"].as_array().unwrap();
    let user_at = messages.iter().position(|m| m["role"] == "user").unwrap();
    let skill_at = messages
        .iter()
        .position(|m| {
            m["content"]
                .to_string()
                .contains("Skill \\\"fixture-access\\\" matches this request.")
        })
        .unwrap_or_else(|| panic!("no skill text in {req}"));
    assert_eq!(skill_at, user_at + 1, "the skill text follows the user message: {req}");
    let user = messages[user_at]["content"].to_string();
    assert!(user.contains("<workspace>") && user.contains(prompt), "{user}");
    let system = messages[0]["content"].to_string();
    assert!(
        !system.contains("<available_skills>"),
        "injection on: the prompt lists no skills, the injected text stands in for them: {system}"
    );
}

/// A SKILL.md under `root/<dir>` with the given name and description.
fn write_skill(root: &Path, dir: &str, name: &str, description: &str) {
    let path = root.join(dir);
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(
        path.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\ntriggers: [\"{description}\"]\n---\nFixture body of {name}.\n"),
    )
    .unwrap();
}

/// The binary starts itself again with glibc's two memory settings (main.rs, `malloc_tuning`): its tools see them, and
/// a value the user set is kept.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn the_binary_runs_with_the_glibc_memory_settings_and_keeps_the_users() {
    let probe =
        json!({"command": "echo arena=$MALLOC_ARENA_MAX mmap=$MALLOC_MMAP_THRESHOLD_ tuned=$SPIDAIR_MALLOC_TUNED"});
    for (user_arena, expected) in [
        (None, "arena=2 mmap=65536 tuned=1"),
        (Some("8"), "arena=8 mmap=65536 tuned=1"),
    ] {
        let mock = Mock::start(vec![Reply::Tool("bash", probe.clone()), Reply::Text("ok")]);
        let env = Env::new("malloc", &mock);
        let mut cmd = env.command(&["-p", "--no-session", "probe"]);
        cmd.env_remove("MALLOC_MMAP_THRESHOLD_")
            .env_remove("SPIDAIR_MALLOC_TUNED");
        match user_arena {
            Some(v) => cmd.env("MALLOC_ARENA_MAX", v),
            None => cmd.env_remove("MALLOC_ARENA_MAX"),
        };
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let sent = mock.requests()[1]["messages"].to_string();
        assert!(sent.contains(expected), "{expected} not in {sent}");
    }
}

/// The variable that makes the `herdr_child_spawns_spidair` test run (the parent sets it; otherwise it is a no-op).
const HERDR_CHILD_VAR: &str = "SPIDAIR_CLI_HERDR_CHILD";

/// The pane directory of the test process's own environment: where a spawn that inherits the state dir writes.
fn real_pane_dir() -> PathBuf {
    let state = match std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        Some(state) => PathBuf::from(state),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"),
    };
    state.join("spidair/herdr-panes")
}

/// A test run inside herdr (`HERDR_ENV`, `HERDR_PANE_ID` in its environment) spawns the binary: the binary must not
/// write the pane file of that pane under the real state dir (it replaced the operator's live pane file that way).
#[cfg(unix)]
#[test]
fn a_spawn_from_inside_a_pane_writes_no_pane_file_to_the_real_state_dir() {
    let pane = format!("w9:pNoLeak{}", std::process::id());
    let real_file = real_pane_dir().join(format!("{}.json", pane.replace(':', "_")));
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "cli::herdr_child_spawns_spidair",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(HERDR_CHILD_VAR, "1")
        .env("HERDR_ENV", "1")
        .env("HERDR_BIN_PATH", "/nonexistent/herdr")
        .env("HERDR_PANE_ID", &pane)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(
        !real_file.exists(),
        "{} was written by a test spawn",
        real_file.display()
    );
}

/// The child of [`a_spawn_from_inside_a_pane_writes_no_pane_file_to_the_real_state_dir`]: it runs with the herdr variables
/// of a pane and spawns the binary, which must leave no pane file behind in its own scratch state either.
#[cfg(unix)]
#[test]
fn herdr_child_spawns_spidair() {
    if std::env::var_os(HERDR_CHILD_VAR).is_none() {
        return;
    }
    let mock = Mock::start(vec![Reply::Text("ok")]);
    let env = Env::new("herdr-child", &mock);
    let out = env.command(&["-p", "say hi"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let scratch_panes = env.root.path().join("state/spidair/herdr-panes");
    assert!(!scratch_panes.exists(), "{} was written", scratch_panes.display());
}
