//! External provider processes against the reference provider (`engine/tools/fake-external-provider.mjs`), run
//! with real `node`. Tests skip with a message when `node` is not on `PATH`.

#![expect(clippy::unwrap_used, clippy::expect_used, reason = "tests fail on errors")]

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use spidair_provider::external::{self, ExternalProvider, ExternalSpec, LoginOutcome, LoginUi, NotifyLevel, PROTOCOL};
use spidair_provider::{Auth, CacheOptions, provider_with_cache};
use spidair_types::{
    AssistantEvent, CancelToken, ContentBlock, Message, Model, Provider, Secret, StopReason, StreamRequest,
    ThinkingLevel, ToolResultMessage, UserMessage,
};

fn node_available() -> bool {
    std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

macro_rules! need_node {
    () => {
        if !node_available() {
            // Without node these tests check nothing: fine on a bare machine, not in CI, which installs it.
            assert!(std::env::var_os("CI").is_none(), "CI without node on PATH");
            eprintln!("skipped: node is not on PATH");
            return;
        }
    };
}

/// A scratch directory removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "spidair-ext-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn script() -> String {
    format!(
        "{}/../../tools/fake-external-provider.mjs",
        &*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned())
    )
}

/// The fake as a provider named `name`, logging received messages to `received.log` and stderr to `stderr.log`.
fn fake(name: &str, dir: &Scratch) -> ExternalSpec {
    let mut spec = ExternalSpec::new(name, "node");
    spec.args = vec![script()];
    spec.env.insert(
        "FAKE_PROVIDER_LOG".into(),
        dir.file("received.log").to_string_lossy().into_owned(),
    );
    spec.log_file = Some(dir.file("stderr.log"));
    spec
}

fn model(provider: &str) -> Model {
    Model {
        id: "echo".into(),
        name: "Echo".into(),
        api: external::EXTERNAL_API.into(),
        provider: provider.into(),
        reasoning: true,
        context_window: 32000,
        max_tokens: 4096,
        ..Model::default()
    }
}

fn ask(provider: &str, messages: Vec<Message>) -> StreamRequest {
    let mut req = StreamRequest::new(model(provider));
    req.messages = messages;
    req
}

fn prompt(provider: &str, text: &str) -> StreamRequest {
    ask(provider, vec![UserMessage::new(text).into()])
}

/// All events until the channel closes; fails after 30 s.
async fn collect(mut rx: tokio::sync::mpsc::Receiver<AssistantEvent>) -> Vec<AssistantEvent> {
    let mut events = Vec::new();
    tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }
    })
    .await
    .expect("stream did not end");
    events
}

async fn run(p: &ExternalProvider, req: StreamRequest) -> Vec<AssistantEvent> {
    collect(p.stream(req, CancelToken::new())).await
}

fn terminals(events: &[AssistantEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, AssistantEvent::Done { .. } | AssistantEvent::Error { .. }))
        .count()
}

fn done(events: &[AssistantEvent]) -> &spidair_types::AssistantMessage {
    assert_eq!(terminals(events), 1, "{events:?}");
    match events.last() {
        Some(AssistantEvent::Done { message, .. }) => message,
        other => panic!("not done: {other:?}"),
    }
}

async fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..200 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
async fn handshake_reports_name_and_capabilities() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    assert!(!p.is_running());
    let hello = p.hello().await.unwrap();
    assert_eq!(hello.protocol, PROTOCOL);
    assert_eq!(hello.name, "fake");
    let c = hello.capabilities;
    assert!(c.login && c.list_models && c.images && c.reasoning);
    assert!(p.is_running());
    p.shutdown().await;
    assert!(!p.is_running());
}

#[tokio::test]
async fn known_capabilities_are_cached_from_the_hello() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    assert_eq!(p.known_capabilities(), None);
    let caps = p.hello().await.unwrap().capabilities;
    p.shutdown().await;
    assert_eq!(p.known_capabilities(), Some(caps));
    assert!(caps.login);
}

#[tokio::test]
async fn lenient_usage_and_unparsed_lines_are_logged() {
    need_node!();
    let dir = Scratch::new();
    let js = r"
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
require('readline').createInterface({input: process.stdin}).on('line', (l) => {
  const m = JSON.parse(l);
  if (m.type === 'hello') send({type:'response',id:m.id,command:'hello',success:true,data:{protocol:1,name:'x',capabilities:{}}});
  if (m.type === 'stream') {
    const r = m.requestId;
    send({type:'text_delta',contentIndex:'bad',requestId:r});
    send({type:'usage',usage:{input:3},requestId:r});
    send({type:'done',reason:'stop',requestId:r});
  }
});";
    let mut spec = ExternalSpec::new("lenient", "node");
    spec.args = vec!["-e".into(), js.into()];
    spec.log_file = Some(dir.file("stderr.log"));
    let p = ExternalProvider::new(spec);
    let events = run(&p, prompt("lenient", "hi")).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AssistantEvent::Usage { usage } if usage.input == 3))
    );
    assert_eq!(terminals(&events), 1);
    let log = std::fs::read_to_string(dir.file("stderr.log")).unwrap_or_default();
    assert!(log.contains("external lenient: stream line not understood"), "{log}");
    p.shutdown().await;
}

#[tokio::test]
async fn hello_name_comes_from_the_environment() {
    need_node!();
    let dir = Scratch::new();
    let mut spec = fake("named", &dir);
    spec.env.insert("FAKE_PROVIDER_NAME".into(), "other".into());
    let p = ExternalProvider::new(spec);
    assert_eq!(p.hello().await.unwrap().name, "other");
    p.shutdown().await;
}

#[tokio::test]
async fn protocol_mismatch_names_both_versions() {
    need_node!();
    let line = r"console.log(JSON.stringify({type:'response',id:'r1',command:'hello',success:true,data:{protocol:2,name:'x',capabilities:{}}})); setInterval(()=>{},1000)";
    let mut spec = ExternalSpec::new("old", "node");
    spec.args = vec!["-e".into(), line.into()];
    let p = ExternalProvider::new(spec);
    let err = p.hello().await.unwrap_err().to_string();
    assert!(err.contains("protocol 2") && err.contains("protocol 1"), "{err}");
    p.shutdown().await;
}

#[tokio::test]
async fn missing_command_is_an_error() {
    let p = ExternalProvider::new(ExternalSpec::new("nope", "spidair-no-such-program-xyz"));
    let err = p.hello().await.unwrap_err().to_string();
    assert!(err.contains("nope") && err.contains("cannot start"), "{err}");
}

#[tokio::test]
async fn list_models_returns_the_raw_entries() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    let models = p.list_models().await.unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0]["id"], "echo");
    assert_eq!(models[0]["thinkingLevels"], json!(["low", "medium", "high"]));
    assert_eq!(models[1]["id"], "echo-vision");
    assert_eq!(models[1]["input"], json!(["text", "image"]));
    p.shutdown().await;
}

#[tokio::test]
async fn text_streams_in_deltas_and_ends_with_one_done() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    let events = run(&p, prompt("fake", "hi there")).await;
    assert!(matches!(events[0], AssistantEvent::Start));
    let deltas = events
        .iter()
        .filter(|e| matches!(e, AssistantEvent::TextDelta { .. }))
        .count();
    assert!(deltas >= 2, "{events:?}");
    let msg = done(&events);
    assert_eq!(msg.text(), "echo: hi there");
    assert_eq!(msg.stop_reason, StopReason::Stop);
    assert_eq!(msg.provider, "fake");
    assert_eq!(msg.usage.total_tokens, 15);
    p.shutdown().await;
}

#[tokio::test]
async fn reasoning_adds_a_thinking_block_unless_off() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    let mut req = prompt("fake", "hi");
    req.thinking = ThinkingLevel::Medium;
    let events = run(&p, req).await;
    let msg = done(&events);
    assert!(
        matches!(&msg.content[0], ContentBlock::Thinking(t) if t.thinking == "thinking about: hi"),
        "{msg:?}"
    );
    assert_eq!(msg.text(), "echo: hi");

    let events = run(&p, prompt("fake", "hi")).await;
    let msg = done(&events);
    assert!(msg.content.iter().all(|b| !matches!(b, ContentBlock::Thinking(_))));
    p.shutdown().await;
}

#[tokio::test]
async fn tool_call_round_trip() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    let events = run(&p, prompt("fake", r#"call read {"path":"a.txt"}"#)).await;
    let msg = done(&events);
    assert_eq!(msg.stop_reason, StopReason::ToolUse);
    let call = msg.tool_calls().next().expect("a tool call");
    assert_eq!(call.name, "read");
    assert_eq!(call.arguments, json!({"path": "a.txt"}));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AssistantEvent::ToolCallDelta { .. }))
            .count(),
        2
    );

    let result = ToolResultMessage {
        tool_call_id: call.id.clone(),
        tool_name: "read".into(),
        content: vec![ContentBlock::text("file body")],
        ..ToolResultMessage::default()
    };
    let history = vec![
        UserMessage::new("go").into(),
        Message::Assistant(msg.clone()),
        Message::ToolResult(result),
    ];
    let events = run(&p, ask("fake", history)).await;
    let msg = done(&events);
    assert_eq!(msg.text(), "tool result: file body");
    assert_eq!(msg.stop_reason, StopReason::Stop);
    p.shutdown().await;
}

#[tokio::test]
async fn failure_ends_with_one_error() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    let events = run(&p, prompt("fake", "fail")).await;
    assert_eq!(terminals(&events), 1);
    match events.last() {
        Some(AssistantEvent::Error {
            reason,
            message,
            retryable,
        }) => {
            assert_eq!(*reason, StopReason::Error);
            assert!(!retryable);
            assert_eq!(message.error_message.as_deref(), Some("fake failure"));
            assert_eq!(message.text(), "partial");
        }
        other => panic!("{other:?}"),
    }
    p.shutdown().await;
}

#[tokio::test]
async fn cancel_mid_stream_aborts_and_tells_the_process() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    let cancel = CancelToken::new();
    let mut rx = p.stream(prompt("fake", "slow"), cancel.clone());
    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        let first_text = matches!(ev, AssistantEvent::TextDelta { .. });
        events.push(ev);
        if first_text {
            cancel.cancel();
            break;
        }
    }
    events.extend(collect(rx).await);
    assert_eq!(terminals(&events), 1, "{events:?}");
    assert!(
        matches!(
            events.last(),
            Some(AssistantEvent::Error {
                reason: StopReason::Aborted,
                ..
            })
        ),
        "{events:?}"
    );
    let log = dir.file("received.log");
    wait_until("the cancel line", || {
        std::fs::read_to_string(&log).is_ok_and(|t| t.lines().any(|l| l.starts_with("cancel s")))
    })
    .await;
    // The program is still usable.
    let events = run(&p, prompt("fake", "after")).await;
    assert_eq!(done(&events).text(), "echo: after");
    p.shutdown().await;
}

#[tokio::test]
async fn already_cancelled_request_never_starts_the_program() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    let cancel = CancelToken::new();
    cancel.cancel();
    let events = collect(p.stream(prompt("fake", "hi"), cancel)).await;
    assert!(matches!(
        events.last(),
        Some(AssistantEvent::Error {
            reason: StopReason::Aborted,
            ..
        })
    ));
    assert!(!p.is_running());
}

#[tokio::test]
async fn crash_fails_the_stream_and_the_next_request_restarts() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    let events = run(&p, prompt("fake", "crash")).await;
    assert_eq!(terminals(&events), 1);
    match events.last() {
        Some(AssistantEvent::Error { retryable, message, .. }) => {
            assert!(retryable);
            let text = message.error_message.clone().unwrap();
            assert!(text.contains("fake") && text.contains("exit"), "{text}");
            assert!(text.contains('3'), "status missing: {text}");
        }
        other => panic!("{other:?}"),
    }
    let events = run(&p, prompt("fake", "again")).await;
    assert_eq!(done(&events).text(), "echo: again");
    p.shutdown().await;
}

#[tokio::test]
async fn repeated_crashes_stop_the_restarts() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    let mut last = String::new();
    for _ in 0..6 {
        let events = run(&p, prompt("fake", "crash")).await;
        if let Some(AssistantEvent::Error { message, .. }) = events.last() {
            last = message.error_message.clone().unwrap_or_default();
        }
        if last.contains("times in 60 s") {
            break;
        }
    }
    assert!(last.contains("times in 60 s"), "{last}");
}

/// `idleTimeoutSecs: 0` means the program is stopped as soon as nothing is in flight, never during its own request.
#[tokio::test]
async fn an_idle_timeout_of_zero_still_answers_requests() {
    need_node!();
    let dir = Scratch::new();
    let mut spec = fake("fake", &dir);
    spec.idle_timeout = Duration::ZERO;
    let p = ExternalProvider::new(spec);
    let hello = p.hello().await.unwrap();
    assert_eq!(hello.name, "fake");
    let events = run(&p, prompt("fake", "back")).await;
    assert_eq!(done(&events).text(), "echo: back");
    p.shutdown().await;
}

/// A stream that sends a little for several seconds is a working stream: the idle timeout (for a program with nothing
/// in flight) does not cut it.
#[tokio::test]
async fn a_slow_stream_is_not_cut_by_the_idle_timeout() {
    need_node!();
    let dir = Scratch::new();
    let mut spec = fake("fake", &dir);
    // The fake streams 50 deltas, 100 ms apart: every gap is longer than the 50 ms idle timeout.
    spec.idle_timeout = Duration::from_millis(50);
    spec.stream_silence = Duration::from_secs(10);
    let p = ExternalProvider::new(spec);
    let events = run(&p, prompt("fake", "slow")).await;
    let msg = done(&events);
    let text = msg.text();
    assert!(
        text.contains("tick 0") && text.contains("tick 49"),
        "the stream was cut: {}",
        &text[..text.len().min(120)]
    );
    p.shutdown().await;
}

/// A reader that goes while the program is silent (it sends nothing at all, as a model thinking): the program is told
/// to cancel, so it stops generating an answer nobody reads.
#[tokio::test]
async fn a_dropped_reader_cancels_a_silent_program() {
    need_node!();
    let dir = Scratch::new();
    let log = dir.file("quiet.log");
    let js = r"
const fs = require('fs');
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
require('readline').createInterface({input: process.stdin}).on('line', (l) => {
  const m = JSON.parse(l);
  fs.appendFileSync(process.env.QUIET_LOG, m.type + ' ' + (m.requestId || m.id || '') + '\n');
  if (m.type === 'hello') send({type:'response',id:m.id,command:'hello',success:true,data:{protocol:1,name:'quiet',capabilities:{}}});
});
";
    let mut spec = ExternalSpec::new("quiet", "node");
    spec.args = vec!["-e".into(), js.into()];
    spec.env.insert("QUIET_LOG".into(), log.to_string_lossy().into_owned());
    spec.log_file = Some(dir.file("stderr.log"));
    let p = ExternalProvider::new(spec);
    let mut rx = p.stream(prompt("quiet", "think"), CancelToken::new());
    while let Some(ev) = rx.recv().await {
        if matches!(ev, AssistantEvent::Start) {
            break;
        }
    }
    // Let the program receive the stream request before the reader goes, so the silence is what ends it.
    wait_until("the stream request", || {
        std::fs::read_to_string(&log).is_ok_and(|t| t.lines().any(|l| l.starts_with("stream")))
    })
    .await;
    drop(rx);
    wait_until("the cancel line", || {
        std::fs::read_to_string(&log).is_ok_and(|t| t.lines().any(|l| l.starts_with("cancel")))
    })
    .await;
    p.shutdown().await;
}

/// A program the idle timeout already stopped is gone: the shutdown waits for nothing (the close is kept even after
/// the watcher that reads it has gone).
#[tokio::test]
async fn shutdown_after_an_idle_stop_returns_at_once() {
    need_node!();
    let dir = Scratch::new();
    let mut spec = fake("fake", &dir);
    spec.idle_timeout = Duration::from_secs(1);
    let p = ExternalProvider::new(spec);
    p.hello().await.unwrap();
    // The idle stop comes after a second and the program exits; nothing asks `is_running` meanwhile (that would clear the
    // slot and hide whether the close was recorded).
    tokio::time::sleep(Duration::from_secs(4)).await;
    let started = std::time::Instant::now();
    p.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the shutdown of a stopped program waited {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn idle_program_is_stopped_and_started_again_on_demand() {
    need_node!();
    let dir = Scratch::new();
    let mut spec = fake("fake", &dir);
    spec.idle_timeout = Duration::from_secs(1);
    let p = ExternalProvider::new(spec);
    p.hello().await.unwrap();
    assert!(p.is_running());
    wait_until("the idle stop", || !p.is_running()).await;
    let events = run(&p, prompt("fake", "back")).await;
    assert_eq!(done(&events).text(), "echo: back");
    p.shutdown().await;
}

#[tokio::test]
async fn a_program_silent_after_accepting_a_stream_ends_it_as_a_retryable_stall() {
    need_node!();
    let dir = Scratch::new();
    let mut spec = fake("fake", &dir);
    // The stream's own silence limit, not the idle timeout (which stops a program with nothing in flight).
    spec.stream_silence = Duration::from_millis(500);
    let p = ExternalProvider::new(spec);
    let events = run(&p, prompt("fake", "silent")).await;
    assert_eq!(terminals(&events), 1, "{events:?}");
    match events.last() {
        Some(AssistantEvent::Error {
            reason,
            message,
            retryable,
        }) => {
            assert_eq!(*reason, StopReason::Error);
            assert!(retryable, "a stall may be sent again");
            let text = message.error_message.clone().unwrap_or_default();
            assert!(text.contains("stalled"), "{text}");
        }
        other => panic!("expected the stall to end the stream, got {other:?}"),
    }
    let log = dir.file("received.log");
    wait_until("the cancel line", || {
        std::fs::read_to_string(&log).is_ok_and(|t| t.lines().any(|l| l.starts_with("cancel s")))
    })
    .await;
    p.shutdown().await;
}

#[tokio::test]
async fn a_shutdown_closes_the_programs_input_and_waits_until_it_has_ended() {
    need_node!();
    let dir = Scratch::new();
    let js = r"
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const rl = require('readline').createInterface({input: process.stdin});
rl.on('line', (l) => {
  const m = JSON.parse(l);
  if (m.type === 'hello') send({type:'response',id:m.id,command:'hello',success:true,data:{protocol:1,name:'x',capabilities:{}}});
});
rl.on('close', () => { require('fs').writeFileSync(process.argv[1], 'saved'); process.exit(0); });";
    let saved = dir.file("saved.txt");
    let mut spec = ExternalSpec::new("saver", "node");
    spec.args = vec!["-e".into(), js.into(), saved.to_string_lossy().into_owned()];
    let p = ExternalProvider::new(spec);
    p.hello().await.unwrap();
    assert!(!saved.exists(), "it runs on until it is asked to stop");
    p.shutdown().await;
    assert_eq!(std::fs::read_to_string(&saved).unwrap_or_default(), "saved");
}

/// A login UI that answers from a script and records what it was asked.
struct Script {
    answers: Mutex<VecDeque<Option<String>>>,
    seen: Mutex<Vec<String>>,
}

impl Script {
    fn new(answers: &[Option<&str>]) -> Arc<Self> {
        let answers = answers.iter().map(|a| a.map(str::to_owned)).collect();
        Arc::new(Self {
            answers: Mutex::new(answers),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn next(&self, what: String) -> Option<String> {
        self.seen.lock().unwrap().push(what);
        self.answers.lock().unwrap().pop_front().flatten()
    }
}

impl LoginUi for Script {
    fn select(&self, title: String, options: Vec<String>) -> external::BoxFuture<Option<String>> {
        let answer = self.next(format!("select {title} {options:?}"));
        Box::pin(async move { answer })
    }

    fn input(&self, title: String, placeholder: Option<String>, masked: bool) -> external::BoxFuture<Option<String>> {
        let answer = self.next(format!("input {title} {placeholder:?} masked={masked}"));
        Box::pin(async move { answer })
    }

    fn open_url(&self, url: String, _title: Option<String>) {
        self.seen.lock().unwrap().push(format!("url {url}"));
    }

    fn notify(&self, message: String, level: NotifyLevel) {
        self.seen.lock().unwrap().push(format!("notify {message} {level:?}"));
    }
}

#[tokio::test]
async fn login_asks_one_select_and_one_input() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    let ui = Script::new(&[Some("work"), Some("secret-token")]);
    let outcome = p.login(ui.clone()).await.unwrap();
    assert_eq!(
        outcome,
        LoginOutcome {
            ok: true,
            message: "Signed in as work".into()
        }
    );
    let seen = ui.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert_eq!(seen[0], r#"select Pick an account ["work", "personal"]"#);
    assert_eq!(seen[1], r#"input Enter a token Some("token") masked=true"#);
    assert_eq!(seen[2], "notify fake: signed in Info");
    p.shutdown().await;
}

#[tokio::test]
async fn cancelled_login_reports_not_ok() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    let outcome = p.login(Script::new(&[None])).await.unwrap();
    assert_eq!(
        outcome,
        LoginOutcome {
            ok: false,
            message: "cancelled".into()
        }
    );
    let outcome = p.login(Script::new(&[Some("work"), None])).await.unwrap();
    assert!(!outcome.ok);
    // A login that is over leaves the program usable.
    let events = run(&p, prompt("fake", "hi")).await;
    done(&events);
    p.shutdown().await;
}

#[tokio::test]
async fn stderr_goes_to_the_log_file() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    p.hello().await.unwrap();
    let log = dir.file("stderr.log");
    wait_until("the stderr line", || {
        std::fs::read_to_string(&log).is_ok_and(|t| {
            t.lines()
                .any(|l| l.contains("] external fake: fake provider started pid "))
        })
    })
    .await;
    p.shutdown().await;
}

#[tokio::test]
async fn concurrent_streams_do_not_mix() {
    need_node!();
    let dir = Scratch::new();
    let p = ExternalProvider::new(fake("fake", &dir));
    let a = p.stream(prompt("fake", "one"), CancelToken::new());
    let b = p.stream(prompt("fake", "two"), CancelToken::new());
    let (a, b) = tokio::join!(collect(a), collect(b));
    assert_eq!(done(&a).text(), "echo: one");
    assert_eq!(done(&b).text(), "echo: two");
    p.shutdown().await;
}

#[tokio::test]
async fn provider_with_cache_serves_registered_external_providers() {
    need_node!();
    let dir = Scratch::new();
    let name = "fake-registered";
    let auth = || Auth::ApiKey(Secret("unused".into()));
    let missing = provider_with_cache(&model(name), auth(), CacheOptions::default());
    let err = missing.err().expect("not registered").to_string();
    assert!(err.contains("is not set up") && err.contains(name), "{err}");

    external::register(ExternalProvider::new(fake(name, &dir)));
    assert!(external::names().contains(&name.to_owned()));
    assert!(external::get(name).is_some());
    let provider = provider_with_cache(&model(name), auth(), CacheOptions::default()).unwrap();
    let events = collect(provider.stream(prompt(name, "via registry"), CancelToken::new())).await;
    assert_eq!(done(&events).text(), "echo: via registry");
    external::shutdown_all().await;
    assert!(!external::get(name).unwrap().is_running());
}

/// A provider that writes a Latin-1 byte (`0xE9`) on both pipes before its answers, as a program that prints in the
/// system's code page does. `r1` and `s2` are the engine's first two request ids.
#[cfg(unix)]
const LATIN_1_PROVIDER: &str = r#"
while IFS= read -r line; do
  case "$line" in
    *'"type":"hello"'*)
      printf '\351t\351 ready\n' >&2
      printf '\351t\351 ready\n'
      printf 'after the byte\n' >&2
      printf '%s\n' '{"type":"response","id":"r1","success":true,"data":{"protocol":1,"name":"latin"}}' ;;
    *'"type":"stream"'*)
      printf '\351t\351\n'
      printf '%s\n' '{"type":"text_start","requestId":"s2","contentIndex":0}'
      printf '%s\n' '{"type":"text_delta","requestId":"s2","contentIndex":0,"delta":"ok"}'
      printf '%s\n' '{"type":"done","requestId":"s2","reason":"stop"}' ;;
  esac
done
"#;

#[cfg(unix)]
#[tokio::test]
async fn a_byte_that_is_not_utf_8_on_a_pipe_does_not_end_the_reading_of_it() {
    let dir = Scratch::new();
    let mut spec = ExternalSpec::new("latin", "sh");
    spec.args = vec!["-c".into(), LATIN_1_PROVIDER.into()];
    spec.log_file = Some(dir.file("stderr.log"));
    let provider = ExternalProvider::new(spec);
    let events = run(&provider, prompt("latin", "hi")).await;
    assert_eq!(done(&events).text(), "ok");
    let log = || std::fs::read_to_string(dir.file("stderr.log")).unwrap_or_default();
    wait_until("the stderr line after the byte", || log().contains("after the byte")).await;
    assert!(log().contains("\u{fffd}t\u{fffd} ready"), "{}", log());
    provider.shutdown().await;
}
