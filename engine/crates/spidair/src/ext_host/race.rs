//! Randomised schedules of the extension host's queue, with `shuttle` (see `spidair_testkit::race`): the timer's tick
//! beside an extension's tool call, on the host itself.

use spidair_ext::registry::Cx;
use spidair_testkit::race;

use super::*;

/// An extension whose tool puts a line in the footer, as away's `afk` does.
struct SaysOn;

impl Extension for SaysOn {
    fn name(&self) -> &'static str {
        "says-on"
    }

    fn handles(&self, _name: EventName) -> bool {
        false
    }

    fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
        Value::Null
    }

    fn tools(&self) -> Vec<Value> {
        vec![json!({"name": "on", "description": "", "parameters": {"type": "object"}})]
    }

    fn call_tool(&mut self, _name: &str, _call: &ExtToolCall<'_>, cx: &mut Cx<'_>) -> Option<Value> {
        cx.effects.push(Effect::SetStatus {
            key: "says-on".into(),
            text: Some("on".into()),
        });
        Some(json!({"text": "on"}))
    }
}

/// The footer lines the mode was asked to show.
#[derive(Default)]
struct Footer(Vec<String>);

impl Output for Footer {
    fn note(&mut self, _line: &str) {}

    fn append_entry(&mut self, _entry_type: &str, _data: Value) -> Result<()> {
        Ok(())
    }

    fn set_status(&mut self, _key: &str, text: Option<&str>) {
        self.0.extend(text.map(str::to_owned));
    }
}

/// The timer ticks between a tool call and the moment the mode applies what the call queued: the line still arrives.
async fn a_tick_beside_a_call(tick: fn(&ExtHost, &Agent)) {
    let extension: Box<dyn Extension> = Box::new(SaysOn);
    let host = Arc::new(ExtHost::for_tui(
        Arc::new(spidair_agent::HookChain::default()),
        &ext_builtin::DEFAULT_ON.map(str::to_owned),
        vec![extension],
    ));
    let agent = Agent::new(spidair_agent::AgentConfig::new(
        Arc::new(tests::Silent),
        spidair_types::Model::default(),
    ));
    let (ticking, ticked) = (Arc::clone(&host), agent.clone());
    let timer = race::spawn(async move { tick(&ticking, &ticked) });
    host.call_tool("says-on", "on", &Value::Null, "/")
        .expect("the extension's tool");
    let mut footer = Footer::default();
    host.apply(&agent, &mut footer);
    timer.await.expect("the timer");
    host.apply(&agent, &mut footer);
    assert_eq!(footer.0, ["on"], "the tick took a line that was not its own");
}

#[test]
fn a_tick_leaves_the_effects_of_others_to_the_mode() {
    race::explore(|| a_tick_beside_a_call(ExtHost::tick));
}

/// The tick as it was: it applied the whole queue, and dropped what it cannot show.
#[test]
#[should_panic(expected = "the tick took a line that was not its own")]
fn a_tick_that_applies_the_whole_queue_is_found_by_exploration() {
    race::find(|| a_tick_beside_a_call(|host, agent| host.apply(agent, &mut Ticking)));
}
