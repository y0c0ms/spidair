//! One running program: pipes, reader/writer tasks, request and stream tables, UI bridge, exit handling.

use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use spidair_proctree::ProcessTree;
use spidair_types::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::log::ProgramLog;
use super::wire::{expand_home, expand_path, str_of, ui_response};
use super::{ExternalSpec, LoginUi, NotifyLevel, platform};

/// How long the program gets to exit after its stdin closed, before its tree is killed.
const GRACE: Duration = Duration::from_secs(2);

/// Crash times of one provider, shared by its successive programs.
pub(super) type Crashes = Arc<Mutex<VecDeque<Instant>>>;

/// Why a request could not be made on this program.
pub(super) enum Failure {
    /// The program is stopping or gone; start another one.
    Gone,
    /// The request failed.
    Failed(Error),
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Self::Failed(e)
    }
}

#[derive(Default)]
struct Tables {
    closed: bool,
    stopping: bool,
    last: Option<Instant>,
    pending: HashMap<String, oneshot::Sender<Value>>,
    streams: HashMap<String, mpsc::UnboundedSender<Value>>,
    login_ui: Option<Arc<dyn LoginUi>>,
    exit: Option<String>,
}

/// How long the end of a program waits for the rest of its stderr. Only a helper that keeps the pipe open takes all of it.
const LAST_WORDS: Duration = Duration::from_secs(3);

/// The shared side of a running program.
pub(super) struct Shared {
    pub(super) log: ProgramLog,
    tables: Mutex<Tables>,
    tx: mpsc::UnboundedSender<String>,
    stop: watch::Sender<bool>,
    closed: watch::Sender<bool>,
    ids: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// A fresh request id with `prefix`.
    pub(super) fn next_id(&self, prefix: &str) -> String {
        format!("{prefix}{}", self.ids.fetch_add(1, Ordering::Relaxed) + 1)
    }

    /// Sends one line; false when the program is gone.
    pub(super) fn send(&self, msg: &Value) -> bool {
        self.tx.send(format!("{msg}\n")).is_ok()
    }

    /// True while new requests can be made.
    pub(super) fn usable(&self) -> bool {
        let t = lock(&self.tables);
        !t.closed && !t.stopping
    }

    /// Why the program ended (`exited unexpectedly (...)` or `was stopped`).
    pub(super) fn exit_text(&self) -> String {
        lock(&self.tables)
            .exit
            .clone()
            .unwrap_or_else(|| "is not running".into())
    }

    /// The error for a program that went away.
    pub(super) fn exited_error(&self, retryable: bool) -> Error {
        Error::provider(
            None,
            format!("external provider {} {}", self.log.name, self.exit_text()),
            retryable,
        )
    }

    /// Asks the program to stop: stdin closes, then its tree is killed after the grace period.
    pub(super) fn request_stop(&self) {
        lock(&self.tables).stopping = true;
        self.stop.send_replace(true);
    }

    /// Resolves when the program has exited and its tables are cleared.
    pub(super) async fn wait_closed(&self, limit: Duration) {
        let mut rx = self.closed.subscribe();
        let _ = tokio::time::timeout(limit, rx.wait_for(|c| *c)).await;
    }

    /// Registers a request id; the guard forgets it.
    fn add_pending(self: &Arc<Self>, id: &str) -> Result<(oneshot::Receiver<Value>, Forget), Failure> {
        let (tx, rx) = oneshot::channel();
        let mut t = lock(&self.tables);
        if t.closed || t.stopping {
            return Err(Failure::Gone);
        }
        t.pending.insert(id.to_owned(), tx);
        t.last = Some(Instant::now());
        Ok((
            rx,
            Forget {
                shared: self.clone(),
                id: id.to_owned(),
                stream: false,
            },
        ))
    }

    /// Registers a stream; events of `request_id` arrive on the receiver until the guard drops.
    pub(super) fn add_stream(
        self: &Arc<Self>,
        request_id: &str,
    ) -> Result<(mpsc::UnboundedReceiver<Value>, Forget), Failure> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut t = lock(&self.tables);
        if t.closed || t.stopping {
            return Err(Failure::Gone);
        }
        t.streams.insert(request_id.to_owned(), tx);
        t.last = Some(Instant::now());
        Ok((
            rx,
            Forget {
                shared: self.clone(),
                id: request_id.to_owned(),
                stream: true,
            },
        ))
    }

    /// Sends `{type: kind, id, ..extra}` and waits for the answer line (a `response` or `login_done`).
    pub(super) async fn request(
        self: &Arc<Self>,
        kind: &str,
        extra: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, Failure> {
        let id = self.next_id("r");
        let (rx, _forget) = self.add_pending(&id)?;
        let mut msg = Map::new();
        msg.insert("type".into(), json!(kind));
        msg.insert("id".into(), json!(id));
        if let Value::Object(more) = extra {
            msg.extend(more);
        }
        if !self.send(&Value::Object(msg)) {
            return Err(Failure::Gone);
        }
        let answer = match timeout {
            Some(limit) => {
                let Ok(a) = tokio::time::timeout(limit, rx).await else {
                    let secs = limit.as_secs();
                    let msg = format!(
                        "external provider {} gave no answer to {kind} within {secs} s",
                        self.log.name
                    );
                    return Err(Error::provider(None, msg, false).into());
                };
                a
            }
            None => rx.await,
        };
        answer.map_err(|_| Failure::Failed(self.exited_error(false)))
    }

    /// Makes `ui` the target of the program's dialog requests until the guard drops; one sign-in at a time.
    pub(super) fn begin_login(self: &Arc<Self>, ui: Arc<dyn LoginUi>) -> Result<LoginGuard, Error> {
        let mut t = lock(&self.tables);
        if t.login_ui.is_some() {
            return Err(Error::provider(
                None,
                format!("{} already has a login in progress", self.log.name),
                false,
            ));
        }
        t.login_ui = Some(ui);
        Ok(LoginGuard(self.clone()))
    }

    fn take_pending(&self, id: &str) -> Option<oneshot::Sender<Value>> {
        let mut t = lock(&self.tables);
        t.last = Some(Instant::now());
        t.pending.remove(id)
    }

    fn route(&self, request_id: &str, line: Value) -> bool {
        lock(&self.tables)
            .streams
            .get(request_id)
            .is_some_and(|tx| tx.send(line).is_ok())
    }

    /// Marks the program gone and drops everything waiting on it.
    fn finish(&self, exit: String) {
        {
            let mut t = lock(&self.tables);
            t.closed = true;
            t.exit = Some(exit);
            t.pending.clear();
            t.streams.clear();
            t.login_ui = None;
        }
        self.closed.send_replace(true);
    }

    /// Stops the program when nothing was in flight for `idle`. Returns the time to wait before checking again.
    fn idle_check(&self, idle: Duration) -> Option<Duration> {
        let mut t = lock(&self.tables);
        if t.closed || t.stopping {
            return None;
        }
        let busy = !t.pending.is_empty() || !t.streams.is_empty();
        if busy {
            // A request or stream in flight is never idle, whatever the timeout says (a timeout of 0 stops the program
            // as soon as nothing is in flight, never during its own request); asked again soon.
            return Some(idle.max(Duration::from_millis(50)));
        }
        let left = match t.last {
            Some(last) => idle.saturating_sub(last.elapsed()),
            None => idle,
        };
        if left.is_zero() {
            t.stopping = true;
            drop(t);
            self.stop.send_replace(true);
            return None;
        }
        Some(left)
    }
}

/// Forgets a pending request or a stream when dropped.
pub(super) struct Forget {
    shared: Arc<Shared>,
    id: String,
    stream: bool,
}

impl Drop for Forget {
    fn drop(&mut self) {
        let mut t = lock(&self.shared.tables);
        t.last = Some(Instant::now());
        if self.stream {
            t.streams.remove(&self.id);
        } else {
            t.pending.remove(&self.id);
        }
    }
}

/// Ends a sign-in's claim on the UI when dropped.
pub(super) struct LoginGuard(Arc<Shared>);

impl Drop for LoginGuard {
    fn drop(&mut self) {
        lock(&self.0.tables).login_ui = None;
    }
}

/// Starts the program of `spec`. Nothing is sent yet.
pub(super) fn spawn(spec: &ExternalSpec, crashes: Crashes) -> Result<Arc<Shared>, Error> {
    let mut cmd = Command::new(expand_home(&spec.command));
    cmd.args(spec.args.iter().map(|a| expand_home(a)))
        .envs(&spec.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(cwd) = &spec.cwd {
        cmd.current_dir(expand_path(cwd));
    }
    platform::prepare(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| {
        Error::provider(
            None,
            format!("external provider {}: cannot start {:?}: {e}", spec.name, spec.command),
            false,
        )
    })?;
    let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(Error::provider(
            None,
            format!("external provider {}: no pipes", spec.name),
            false,
        ));
    };
    // Right after the spawn, with no await between them: the tree owns the child.
    let tree = ProcessTree::assign(child.id());
    // The host's redactor compiles its rules at its first text: beside the start of the program, not at its first line.
    let redact = spec.redact;
    tokio::task::spawn_blocking(move || drop(redact("")));
    let (tx, rx) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared {
        log: ProgramLog {
            name: spec.name.clone(),
            file: spec.log_file.as_deref().map(expand_path),
            redact: spec.redact,
            minute: Mutex::default(),
        },
        tables: Mutex::new(Tables::default()),
        tx,
        stop: watch::channel(false).0,
        closed: watch::channel(false).0,
        ids: AtomicU64::new(0),
    });
    tokio::spawn(write_stdin(rx, stdin, shared.stop.subscribe()));
    let reader = tokio::spawn(read_stdout(shared.clone(), stdout));
    let errors = tokio::spawn(read_stderr(shared.clone(), stderr));
    tokio::spawn(wait_exit(child, tree, shared.clone(), reader, errors, crashes));
    tokio::spawn(watch_idle(shared.clone(), spec.idle_timeout));
    Ok(shared)
}

async fn write_stdin(mut rx: mpsc::UnboundedReceiver<String>, mut stdin: ChildStdin, mut stop: watch::Receiver<bool>) {
    loop {
        tokio::select! {
            line = rx.recv() => {
                let Some(line) = line else { break };
                if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
            _ = stop.changed() => break,
        }
    }
}

async fn read_stdout(shared: Arc<Shared>, stdout: ChildStdout) {
    let mut reader = BufReader::new(stdout);
    while let Some(line) = next_line(&mut reader).await {
        dispatch(&shared, line.trim());
    }
}

async fn read_stderr(shared: Arc<Shared>, stderr: ChildStderr) {
    let mut reader = BufReader::new(stderr);
    while let Some(line) = next_line(&mut reader).await {
        shared.log.output(&line);
    }
}

/// The next line of a program's output without its line end; `None` at the end of the pipe. Bytes that are not UTF-8 are
/// a message in the system's code page: `AsyncBufReadExt::lines` fails on them, which ended the reading for good while the
/// program ran on.
async fn next_line(reader: &mut (impl AsyncBufRead + Unpin)) -> Option<String> {
    let mut line = Vec::new();
    let read = reader.read_until(b'\n', &mut line).await.ok()?;
    (read > 0).then(|| {
        spidair_proctree::output::decode(&line)
            .trim_end_matches(['\r', '\n'])
            .to_owned()
    })
}

fn dispatch(shared: &Arc<Shared>, line: &str) {
    if line.is_empty() {
        return;
    }
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) else {
        shared.log.output(&format!("stdout is not protocol: {line}"));
        return;
    };
    let id = |key: &str| obj.get(key).and_then(Value::as_str).map(str::to_owned);
    match obj.get("type").and_then(Value::as_str) {
        Some("response" | "login_done") => {
            if let Some(tx) = id("id").and_then(|i| shared.take_pending(&i)) {
                let _ = tx.send(Value::Object(obj));
            }
        }
        Some("extension_ui_request") => ui_request(shared, &obj),
        _ => match id("requestId") {
            // Events of a cancelled or unknown request find no stream and are dropped.
            Some(rid) => {
                shared.route(&rid, Value::Object(obj));
            }
            None => shared.log.output(&format!("stdout is not protocol: {line}")),
        },
    }
}

/// Answers or forwards one `extension_ui_request`.
fn ui_request(shared: &Arc<Shared>, req: &Map<String, Value>) {
    let (Some(id), Some(method)) = (str_of(req, "id"), str_of(req, "method")) else {
        shared.log.say("extension_ui_request without id or method");
        return;
    };
    let ui = lock(&shared.tables).login_ui.clone();
    let title = str_of(req, "title").unwrap_or_default();
    let Some(ui) = ui else {
        if matches!(method.as_str(), "select" | "input") {
            shared.send(&ui_response(&id, None));
        }
        return;
    };
    let shared = shared.clone();
    match method.as_str() {
        "select" => {
            let options = match req.get("options") {
                Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
                _ => Vec::new(),
            };
            tokio::spawn(async move {
                let answer = ui.select(title, options).await;
                shared.send(&ui_response(&id, answer));
            });
        }
        "input" => {
            let placeholder = str_of(req, "placeholder");
            let masked = req.get("masked").and_then(Value::as_bool).unwrap_or(false);
            tokio::spawn(async move {
                let answer = ui.input(title, placeholder, masked).await;
                shared.send(&ui_response(&id, answer));
            });
        }
        "open_url" => ui.open_url(str_of(req, "url").unwrap_or_default(), str_of(req, "title")),
        "notify" => {
            let level = match str_of(req, "notifyType").as_deref() {
                Some("warning") => NotifyLevel::Warning,
                Some("error") => NotifyLevel::Error,
                _ => NotifyLevel::Info,
            };
            ui.notify(str_of(req, "message").unwrap_or_default(), level);
        }
        other => shared.log.say(&format!("unknown ui method {other}")),
    }
}

/// Waits for the child to exit; after a stop request it gets [`GRACE`], then its tree is killed.
async fn reap(child: &mut Child, tree: &ProcessTree, shared: &Shared) -> String {
    let pid = child.id();
    let mut stop = shared.stop.subscribe();
    let status = tokio::select! {
        s = child.wait() => s,
        _ = stop.changed() => {
            let graceful = tokio::time::timeout(GRACE, child.wait()).await;
            if let Ok(s) = graceful {
                s
            } else {
                if let Some(pid) = pid {
                    platform::kill_tree(pid, tree).await;
                }
                child.wait().await
            }
        },
    };
    status.map_or_else(|e| e.to_string(), |s| s.to_string())
}

/// Owns the child: reaps it, then fails everything still waiting on it.
async fn wait_exit(
    mut child: Child,
    mut tree: ProcessTree,
    shared: Arc<Shared>,
    mut reader: JoinHandle<()>,
    errors: JoinHandle<()>,
    crashes: Crashes,
) {
    let pid = child.id();
    let status = reap(&mut child, &tree, &shared).await;
    // The child ended on its own (no stop request was issued): release the tree so a provider that exited leaving
    // helpers behind keeps them running, exactly as on unix (nothing fires killpg then). The stop request and the
    // leftover-pipe kill below own the tree's end instead and do not release it.
    if !lock(&shared.tables).stopping {
        tree.release();
    }
    // A grandchild may keep the pipe open: end the tree, then stop reading.
    if tokio::time::timeout(Duration::from_millis(500), &mut reader)
        .await
        .is_err()
    {
        if let Some(pid) = pid {
            platform::kill_tree(pid, &tree).await;
        }
        reader.abort();
    }
    // Its last words say why it ended. The first line of a run waits for the redactor to be ready.
    let _ = tokio::time::timeout(LAST_WORDS, errors).await;
    if lock(&shared.tables).stopping {
        shared.finish("was stopped".into());
        return;
    }
    let now = Instant::now();
    let mut c = lock(&crashes);
    c.push_back(now);
    c.retain(|t| now.duration_since(*t) < Duration::from_mins(1));
    drop(c);
    shared.log.say(&format!("exited unexpectedly ({status})"));
    shared.finish(format!("exited unexpectedly ({status})"));
}

async fn watch_idle(shared: Arc<Shared>, idle: Duration) {
    let mut closed = shared.closed.subscribe();
    let mut wait = idle;
    loop {
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            _ = closed.changed() => return,
        }
        match shared.idle_check(idle) {
            Some(left) => wait = left,
            None => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::BoxFuture;

    fn ten_seconds_ago() -> Instant {
        Instant::now()
            .checked_sub(Duration::from_secs(10))
            .expect("the monotonic clock is more than ten seconds old")
    }

    fn shared() -> Arc<Shared> {
        let (tx, _rx) = mpsc::unbounded_channel();
        Arc::new(Shared {
            log: ProgramLog {
                name: "test".into(),
                file: None,
                redact: str::to_owned,
                minute: Mutex::default(),
            },
            tables: Mutex::new(Tables::default()),
            tx,
            stop: watch::channel(false).0,
            closed: watch::channel(false).0,
            ids: AtomicU64::new(0),
        })
    }

    #[test]
    fn an_idle_check_asks_nothing_of_a_program_that_is_closed() {
        let sh = shared();
        let stop = sh.stop.subscribe();
        lock(&sh.tables).closed = true;
        assert_eq!(sh.idle_check(Duration::ZERO), None);
        assert!(!*stop.borrow(), "a closed program is not asked to stop");
    }

    #[test]
    fn an_idle_check_does_not_wait_on_for_a_program_that_is_stopping() {
        let sh = shared();
        lock(&sh.tables).stopping = true;
        assert_eq!(sh.idle_check(Duration::from_mins(1)), None);
    }

    #[test]
    fn a_request_is_refused_while_the_program_is_closed_or_stopping() {
        let sh = shared();
        lock(&sh.tables).closed = true;
        assert!(matches!(sh.add_pending("r1"), Err(Failure::Gone)));
        assert!(matches!(sh.add_stream("s1"), Err(Failure::Gone)));
        lock(&sh.tables).closed = false;
        lock(&sh.tables).stopping = true;
        assert!(matches!(sh.add_pending("r2"), Err(Failure::Gone)));
        assert!(matches!(sh.add_stream("s2"), Err(Failure::Gone)));
    }

    #[test]
    fn a_dropped_guard_forgets_its_request_and_its_stream() {
        let sh = shared();
        let Ok((_rx, guard)) = sh.add_pending("r1") else {
            panic!("an open program takes a request");
        };
        assert!(lock(&sh.tables).pending.contains_key("r1"));
        drop(guard);
        assert!(!lock(&sh.tables).pending.contains_key("r1"));
        let Ok((_events, stream)) = sh.add_stream("s1") else {
            panic!("an open program takes a stream");
        };
        assert!(lock(&sh.tables).streams.contains_key("s1"));
        drop(stream);
        assert!(!lock(&sh.tables).streams.contains_key("s1"));
    }

    #[test]
    fn an_idle_program_stops_only_when_nothing_is_in_flight_and_the_idle_time_has_passed() {
        let sh = shared();
        let stop = sh.stop.subscribe();
        lock(&sh.tables).last = Some(Instant::now());
        let left = sh
            .idle_check(Duration::from_secs(60))
            .expect("still within the idle time");
        assert!(
            left > Duration::from_secs(50) && left <= Duration::from_secs(60),
            "{left:?}"
        );

        let Ok((_rx, guard)) = sh.add_pending("r1") else {
            panic!("an open program takes a request");
        };
        lock(&sh.tables).last = Some(ten_seconds_ago());
        assert_eq!(
            sh.idle_check(Duration::from_secs(5)),
            Some(Duration::from_secs(5)),
            "a request in flight does not count as idle"
        );
        assert!(!*stop.borrow());
        drop(guard);

        lock(&sh.tables).last = Some(ten_seconds_ago());
        assert_eq!(sh.idle_check(Duration::from_secs(5)), None);
        assert!(lock(&sh.tables).stopping && *stop.borrow());
    }

    #[test]
    fn a_stream_in_flight_is_not_idle_either() {
        let sh = shared();
        let Ok((_events, _stream)) = sh.add_stream("s1") else {
            panic!("an open program takes a stream");
        };
        lock(&sh.tables).last = Some(ten_seconds_ago());
        assert_eq!(sh.idle_check(Duration::from_secs(5)), Some(Duration::from_secs(5)));
    }

    #[tokio::test]
    async fn an_empty_line_goes_on_and_the_end_of_the_output_ends_the_reading() {
        let mut output = BufReader::new(&b"one\r\n\nlast"[..]);
        assert_eq!(next_line(&mut output).await.as_deref(), Some("one"));
        assert_eq!(next_line(&mut output).await.as_deref(), Some(""));
        assert_eq!(next_line(&mut output).await.as_deref(), Some("last"));
        assert_eq!(next_line(&mut output).await, None, "the program closed its output");
    }

    #[tokio::test]
    async fn wait_closed_waits_for_the_close_or_the_limit() {
        let sh = shared();
        let started = Instant::now();
        sh.wait_closed(Duration::from_millis(200)).await;
        assert!(
            started.elapsed() >= Duration::from_millis(150),
            "returned before the limit"
        );
        sh.closed.send_replace(true);
        let started = Instant::now();
        sh.wait_closed(Duration::from_secs(10)).await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "a closed program returns at once"
        );
    }

    /// Records the level of each notice.
    #[derive(Default)]
    struct Notes(Mutex<Vec<&'static str>>);

    impl LoginUi for Notes {
        fn select(&self, _title: String, _options: Vec<String>) -> BoxFuture<'static, Option<String>> {
            Box::pin(async { None })
        }

        fn input(
            &self,
            _title: String,
            _placeholder: Option<String>,
            _masked: bool,
        ) -> BoxFuture<'static, Option<String>> {
            Box::pin(async { None })
        }

        fn open_url(&self, _url: String, _title: Option<String>) {}

        fn notify(&self, _message: String, level: NotifyLevel) {
            let name = match level {
                NotifyLevel::Info => "info",
                NotifyLevel::Warning => "warning",
                NotifyLevel::Error => "error",
            };
            self.0.lock().unwrap().push(name);
        }
    }

    #[test]
    fn a_notice_keeps_its_warning_or_error_level_and_any_other_is_info() {
        let sh = shared();
        let notes = Arc::new(Notes::default());
        let ui: Arc<dyn LoginUi> = notes.clone();
        lock(&sh.tables).login_ui = Some(ui);
        for kind in ["warning", "error", "other"] {
            let req = json!({"id": "n", "method": "notify", "notifyType": kind, "message": "m"});
            ui_request(&sh, req.as_object().unwrap());
        }
        assert_eq!(*notes.0.lock().unwrap(), ["warning", "error", "info"]);
    }
}
