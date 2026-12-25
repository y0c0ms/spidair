//! Test fixture: the smallest converted extension, with the `extension()` entry point.

use serde_json::Value;
use spidair_ext::event::{EventName, HostEvent};
use spidair_ext::registry::{Cx, Extension};

/// Handles no events and answers nothing.
#[derive(Default)]
pub struct Fixture;

impl Extension for Fixture {
    fn name(&self) -> &str {
        "fixture-ext"
    }

    fn handles(&self, _name: EventName) -> bool {
        false
    }

    fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
        Value::Null
    }
}

/// The entry point the generated workspace calls.
pub fn extension() -> Box<dyn Extension> {
    Box::new(Fixture)
}
