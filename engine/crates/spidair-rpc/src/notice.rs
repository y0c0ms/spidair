//! The hidden notice an engine tells its agent: a custom message of the notice type that no screen shows.

use spidair_ext::effect::SYSTEM_NOTICE_TYPE;
use spidair_types::{CustomMessage, Extra, Message, UserContent};

/// The message of a notice `text`: a custom message of [`SYSTEM_NOTICE_TYPE`] that the screen does not show. The agent
/// reads its text like any message (see `Agent::tell`).
pub fn system_notice(text: String) -> Message {
    Message::Custom(CustomMessage {
        custom_type: SYSTEM_NOTICE_TYPE.to_owned(),
        content: UserContent::Text(text),
        display: false,
        details: None,
        timestamp: spidair_types::ids::now_ms(),
        extra: Extra::new(),
    })
}
