//! Fixtures: a host with a fixed catalogue, an agent wired to a provider, `serve` over an in-memory pipe, and a line
//! client that reads Pi's output lines as JSON.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use std::sync::Mutex;

use serde_json::Value;
use spidair_agent::{Agent, AgentConfig};
use spidair_ask::AskRequest;
use spidair_provider::Auth;
use spidair_rpc::{Host, ServeInfo, serve};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use spidair_types::{
    AssistantAccumulator, AssistantEvent, BoxFuture, CancelToken, Model, Provider, Secret, StopReason, StreamRequest,
    ThinkingLevel,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// The provider name of the mock models.
pub(crate) const PROVIDER: &str = "anthropic";
/// The reasoning model the agent starts with.
pub(crate) const MODEL: &str = "mock-model";
/// A model without reasoning, on the same provider.
pub(crate) const PLAIN: &str = "plain-model";
/// A reasoning model whose level map drops `low` and offers `xhigh` only.
pub(crate) const MAPPED: &str = "mapped-model";
/// A model on another provider with the same API (`set_model` switches to it).
pub(crate) const OTHER_PROVIDER: &str = "anthropic-b";
/// A model whose provider cannot be built (no credentials).
pub(crate) const NO_CREDENTIALS: &str = "no-credentials";

/// The catalogue of the tests, all pointing at `base_url`.
pub(crate) fn catalogue(base_url: &str) -> Vec<Model> {
    let base = |id: &str, provider: &str, api: &str, reasoning: bool| Model {
        id: id.into(),
        name: id.into(),
        api: api.into(),
        provider: provider.into(),
        base_url: base_url.into(),
        reasoning,
        context_window: 200_000,
        max_tokens: 8_192,
        ..Model::default()
    };
    let mut mapped = base(MAPPED, PROVIDER, "anthropic-messages", true);
    mapped.thinking_level_map = Some(
        [("low".to_owned(), None), ("xhigh".to_owned(), Some("x".to_owned()))]
            .into_iter()
            .collect(),
    );
    vec![
        base(MODEL, PROVIDER, "anthropic-messages", true),
        base(PLAIN, PROVIDER, "anthropic-messages", false),
        mapped,
        base(OTHER_PROVIDER, OTHER_PROVIDER, "anthropic-messages", false),
        base(NO_CREDENTIALS, "openai", "openai-completions", false),
    ]
}

/// The mock-backed model the agent starts with.
pub(crate) fn start_model(base_url: &str) -> Model {
    catalogue(base_url).remove(0)
}

/// A provider for `model` with the test key (the real Anthropic provider, pointed at the mock).
pub(crate) fn real_provider(model: &Model) -> Arc<dyn Provider> {
    spidair_provider::provider_for(model, Auth::ApiKey(Secret("test-key".into()))).expect("anthropic provider")
}

/// A provider whose run stays open until it is aborted; then it ends with an `aborted` error.
pub(crate) struct Hang;

impl Provider for Hang {
    fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(async move {
            cancel.cancelled().await;
            let mut acc = AssistantAccumulator::new(&req.model);
            acc.message_mut().stop_reason = StopReason::Aborted;
            let event = AssistantEvent::Error {
                reason: StopReason::Aborted,
                message: Box::new(acc.into_message()),
                retryable: false,
            };
            let _ = tx.send(event).await;
        });
        rx
    }
}

/// The host of the tests: a fixed catalogue; providers exist only for the `anthropic-messages` API.
pub(crate) struct Catalogue(Vec<Model>);

impl Host for Catalogue {
    fn available_models(&self) -> Vec<Model> {
        self.0.clone()
    }

    fn provider_for(&self, model: &Model) -> Result<Arc<dyn Provider>, String> {
        if model.api == "anthropic-messages" {
            spidair_provider::provider_for(model, Auth::ApiKey(Secret("test-key".into()))).map_err(|e| e.to_string())
        } else {
            Err(format!("no credentials for {}", model.provider))
        }
    }
}

/// The session id a [`Recording`] host starts new sessions with (a UUID v7, as the saver makes them).
pub(crate) const NEW_SESSION: &str = "0196a1b2-3c4d-7e5f-8a9b-0c1d2e3f4a5b";

/// A host that keeps the session changes it is asked for, so a test can see them: the model switches (with the
/// thinking change, when there was one), and new sessions get [`NEW_SESSION`]. `refuse` makes it refuse the switches.
pub(crate) struct Recording {
    catalogue: Catalogue,
    /// `(provider, model id, thinking change)` of each recorded switch.
    pub(crate) switches: Mutex<Vec<(String, String, Option<ThinkingLevel>)>>,
    /// Each recorded thinking level change.
    pub(crate) levels: Mutex<Vec<ThinkingLevel>>,
    pub(crate) refuse: bool,
    /// Set by a test to make the level records fail from then on.
    pub(crate) refuse_level: std::sync::atomic::AtomicBool,
}

impl Recording {
    /// A recording host over the test catalogue.
    pub(crate) fn new(base_url: &str) -> Self {
        Self {
            catalogue: Catalogue(catalogue(base_url)),
            switches: Mutex::new(Vec::new()),
            levels: Mutex::new(Vec::new()),
            refuse: false,
            refuse_level: false.into(),
        }
    }
}

impl Recording {
    /// A recording host that refuses every switch.
    pub(crate) fn refusing(base_url: &str) -> Self {
        Self {
            refuse: true,
            ..Self::new(base_url)
        }
    }
}

impl Host for Recording {
    fn available_models(&self) -> Vec<Model> {
        self.catalogue.available_models()
    }

    fn provider_for(&self, model: &Model) -> Result<Arc<dyn Provider>, String> {
        self.catalogue.provider_for(model)
    }

    fn new_session(&self) -> BoxFuture<'_, Result<ServeInfo, String>> {
        Box::pin(async {
            Ok(ServeInfo {
                session_id: NEW_SESSION.into(),
                session_file: None,
                session_name: None,
            })
        })
    }

    fn record_thinking(&self, level: ThinkingLevel) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            if self.refuse_level.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("the session refused the level".into());
            }
            self.levels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(level);
            Ok(())
        })
    }

    fn record_model(
        &self,
        provider: &str,
        model_id: &str,
        thinking: Option<ThinkingLevel>,
    ) -> BoxFuture<'_, Result<(), String>> {
        let switch = (provider.to_owned(), model_id.to_owned(), thinking);
        Box::pin(async move {
            if self.refuse {
                return Err("the session refused the switch".into());
            }
            self.switches
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(switch);
            Ok(())
        })
    }
}

/// A running `serve` and its client end of the pipe.
pub(crate) struct Rig {
    pub(crate) client: Client,
    pub(crate) agent: Agent,
    pub(crate) serve: JoinHandle<io::Result<()>>,
}

/// Starts `serve` on `agent` with the test catalogue. `session_file` is reported by `get_state`.
pub(crate) fn start(agent: Agent, base_url: &str, session_file: Option<PathBuf>) -> Rig {
    let host: Arc<dyn Host> = Arc::new(Catalogue(catalogue(base_url)));
    start_with_host(agent, host, session_file)
}

/// Starts `serve` on `agent` with `host` (a test may bring its own catalogue and providers). No questions come in.
pub(crate) fn start_with_host(agent: Agent, host: Arc<dyn Host>, session_file: Option<PathBuf>) -> Rig {
    // The sender is dropped here: the channel is closed, so `serve` has no questions to wait for.
    start_serving(agent, host, session_file, mpsc::unbounded_channel().1)
}

/// Starts `serve` on `agent` on the test catalogue (models on `base_url`), answering the questions `asks` carries
/// (the session's `ask_user_question`).
pub(crate) fn start_asking(
    agent: Agent,
    base_url: &str,
    session_file: Option<PathBuf>,
    asks: mpsc::UnboundedReceiver<AskRequest>,
) -> Rig {
    let host: Arc<dyn Host> = Arc::new(Catalogue(catalogue(base_url)));
    start_serving(agent, host, session_file, asks)
}

fn start_serving(
    agent: Agent,
    host: Arc<dyn Host>,
    session_file: Option<PathBuf>,
    asks: mpsc::UnboundedReceiver<AskRequest>,
) -> Rig {
    let (client_end, server_end) = tokio::io::duplex(1 << 16);
    let (server_read, server_write) = tokio::io::split(server_end);
    let (client_read, client_write) = tokio::io::split(client_end);
    let info = ServeInfo {
        session_id: "test-session".into(),
        session_file,
        session_name: None,
    };
    let task = tokio::spawn(serve(
        agent.clone(),
        info,
        host,
        asks,
        BufReader::new(server_read),
        server_write,
    ));
    Rig {
        client: Client::new(client_read, client_write),
        agent,
        serve: task,
    }
}

/// A rig on the mock Anthropic server with a scripted reply list; the agent starts on [`MODEL`].
pub(crate) async fn mock_rig(replies: Vec<Reply>) -> (Rig, MockAnthropic) {
    let mock = MockAnthropic::start(replies).await;
    let model = start_model(&mock.base_url());
    let agent = Agent::new(AgentConfig::new(real_provider(&model), model));
    let rig = start(agent, &mock.base_url(), None);
    (rig, mock)
}

/// A rig whose agent uses [`Hang`] (runs stay open until aborted), on the [`MODEL`] model.
pub(crate) fn hang_rig() -> Rig {
    let model = start_model("http://unused.invalid");
    let agent = Agent::new(AgentConfig::new(Arc::new(Hang), model));
    start(agent, "http://unused.invalid", None)
}

/// Writes command lines and reads output lines as JSON. Reads time out after 10 seconds.
pub(crate) struct Client {
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    write: WriteHalf<DuplexStream>,
}

impl Client {
    fn new(read: ReadHalf<DuplexStream>, write: WriteHalf<DuplexStream>) -> Self {
        Self {
            lines: BufReader::new(read).lines(),
            write,
        }
    }

    /// Writes `bytes` as they are.
    pub(crate) async fn send_bytes(&mut self, bytes: &[u8]) {
        self.write.write_all(bytes).await.expect("write");
        self.write.flush().await.expect("flush");
    }

    /// Writes one command line (a newline is added).
    pub(crate) async fn send(&mut self, line: &str) {
        self.write
            .write_all(format!("{line}\n").as_bytes())
            .await
            .expect("write command");
    }

    /// The next output line as JSON.
    pub(crate) async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(10), self.lines.next_line())
            .await
            .expect("output line within 10s")
            .expect("read output")
            .expect("output line (not EOF)");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("output is not JSON ({e}): {line}"))
    }

    /// Reads lines up to and including the first one `done` accepts.
    pub(crate) async fn read_until(&mut self, done: impl Fn(&Value) -> bool) -> Vec<Value> {
        let mut seen = Vec::new();
        loop {
            let line = self.next().await;
            let stop = done(&line);
            seen.push(line);
            if stop {
                return seen;
            }
        }
    }

    /// Reads up to and including the `agent_settled` line of the run.
    pub(crate) async fn until_settled(&mut self) -> Vec<Value> {
        self.read_until(|v| v["type"] == "agent_settled").await
    }

    /// Sends one command and returns the next line; for commands with no events in flight.
    pub(crate) async fn call(&mut self, line: &str) -> Value {
        self.send(line).await;
        // A queued steer or follow-up also emits `queue_update` (Pi's event, Node parity); the caller wants the reply.
        loop {
            let out = self.next().await;
            if out["type"] != "queue_update" {
                return out;
            }
        }
    }

    /// Sends one command that starts a run, then reads its lines up to and including `agent_settled`.
    pub(crate) async fn call_until_settled(&mut self, line: &str) -> Vec<Value> {
        self.send(line).await;
        self.until_settled().await
    }

    /// Ends the input (EOF), then reads every remaining output line.
    pub(crate) async fn close(&mut self) -> Vec<Value> {
        self.write.shutdown().await.expect("shutdown input");
        let mut rest = Vec::new();
        while let Some(line) = tokio::time::timeout(Duration::from_secs(10), self.lines.next_line())
            .await
            .expect("output ends within 10s")
            .expect("read output")
        {
            rest.push(serde_json::from_str(&line).expect("output line is JSON"));
        }
        rest
    }
}

/// The response line answering `id` among `lines`.
pub(crate) fn response<'a>(lines: &'a [Value], id: &str) -> &'a Value {
    lines
        .iter()
        .find(|v| v["type"] == "response" && v["id"] == id)
        .unwrap_or_else(|| panic!("no response for {id} in {lines:#?}"))
}

/// The event types of `lines`, in order, without `message_update` (streaming detail).
pub(crate) fn kinds(lines: &[Value]) -> Vec<&str> {
    lines
        .iter()
        .filter_map(|v| v["type"].as_str())
        .filter(|t| *t != "message_update")
        .collect()
}
