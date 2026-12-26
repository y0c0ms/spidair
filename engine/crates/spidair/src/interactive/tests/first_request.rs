//! What comes before a request that costs much, whoever starts it, and what the extensions hear of the model.

use clap::Parser as _;

use super::*;

/// The model of a conversation whose last request had other fixed settings than this build sends.
fn changed_model() -> Model {
    Model {
        provider: "anthropic".into(),
        id: "claude-haiku-5-5".into(),
        api: "anthropic-messages".into(),
        compat: Some(json!({"supportsMidConvoEffort": true})),
        ..Model::default()
    }
}

/// `/loop` as the first message of a session resumed after an update re-wrote the whole cached prompt without the question a
/// typed prompt gets.
#[tokio::test]
async fn a_loop_asks_before_its_first_request_rewrites_the_prompt() {
    let model = changed_model();
    let answer = AssistantMessage {
        provider: model.provider.clone(),
        model: model.id.clone(),
        timestamp: 10,
        usage: spidair_types::Usage {
            cache_read: 50_000,
            ..spidair_types::Usage::default()
        },
        request_settings: Some("mid-convo-effort-1/0000000000000000".into()),
        ..AssistantMessage::default()
    };
    for (choice, sent) in [(Some(0), 1), (None, 0)] {
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let agent = Agent::new(AgentConfig::new(Arc::new(Gated { gate, started }), model.clone()));
        agent.replace_messages(vec![UserMessage::new("hi").into(), Message::Assistant(answer.clone())]);
        let (controls, mut ui) = controls(agent, Vec::new());
        let looping = controls.clone();
        let command = tokio::spawn(async move { apply(&controls, AppCommand::Loop("say hi".into())).await });
        let (title, reply) = question(&mut ui).await;
        assert!(title.contains("re-writes about 50000 tokens"), "{title}");
        assert!(requests.try_recv().is_err(), "nothing is sent before the answer");
        reply.send(choice).unwrap();
        command.await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            std::iter::from_fn(|| requests.try_recv().ok()).count(),
            sent,
            "{choice:?}"
        );
        if sent == 0 {
            let shown = drain(&mut ui);
            assert!(
                notices(&shown).iter().any(|(text, _)| text.starts_with("Loop paused")),
                "{shown:?}"
            );
        }
        drop(looping);
    }
}

/// Keeps the models the host names.
struct Models(Arc<Mutex<Vec<Value>>>);

impl Extension for Models {
    fn name(&self) -> &'static str {
        "models"
    }

    fn handles(&self, name: EventName) -> bool {
        name == EventName::ModelSelect
    }

    fn on_event(&mut self, event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
        self.0.lock().unwrap().push(event.payload["model"].clone());
        Value::Null
    }
}

/// herdr showed the model a session was started with after `/model`, and resumed the session on it.
#[tokio::test]
async fn the_extensions_hear_of_a_model_chosen_or_brought_back_by_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut other = Session::create(dir.path(), dir.path()).unwrap();
    chat_as(&mut other, &["elsewhere", "ok"], "p", "a");
    let path = other.path().to_owned();
    drop(other);
    let mut third = Session::create(dir.path(), dir.path()).unwrap();
    chat_as(&mut third, &["on the same model", "ok"], "p", "a");
    let same_model = third.path().to_owned();
    drop(third);
    let here = Session::create(dir.path(), dir.path()).unwrap();
    let (mut controls, _ui, _tx, _commands) = session_controls(dir.path(), Some(here));
    let heard = Arc::new(Mutex::new(Vec::new()));
    controls.ext = host_with(Box::new(Models(Arc::clone(&heard))), controls.ui.clone());
    apply(
        &controls,
        AppCommand::SetModel {
            provider: "p".into(),
            model_id: "b".into(),
        },
    )
    .await;
    controls.switch_to(&path).await;
    let named = |id: &str| json!({"provider": "p", "id": id});
    assert_eq!(*heard.lock().unwrap(), [named("b"), named("a")]);
    controls.switch_to(&same_model).await;
    assert_eq!(
        heard.lock().unwrap().len(),
        2,
        "the model stays, so there is nothing to tell"
    );
}

/// With a list kept from the last start, a model the provider has got since could never be named on the command line: the start
/// ended before anybody asked the provider.
#[test]
fn a_model_the_kept_list_does_not_have_is_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::load(
        AgentDir::new(dir.path()),
        Env::fixed(std::iter::empty::<(&str, &str)>()),
    )
    .unwrap();
    config.register_external("gate", vec![model("gate", "old", false)]);
    let asks = |args: &[&str]| {
        let args = Args::try_parse_from(std::iter::once("spidair").chain(args.iter().copied())).unwrap();
        asks_for_an_unknown_model(&args, &config, "gate")
    };
    assert!(asks(&["--model", "gate/new"]));
    assert!(asks(&["--provider", "gate", "--model", "new"]));
    assert!(!asks(&["--model", "gate/old"]), "known");
    assert!(!asks(&["--model", "gateway/new"]), "another provider");
    assert!(!asks(&[]));
}
