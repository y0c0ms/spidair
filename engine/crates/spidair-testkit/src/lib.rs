//! Dev-only test support for the spidair engine, shared by the crates' integration tests and the interactive pty tests.
//!
//! Not published (`publish = false`). [`mock_anthropic`] is a scripted Anthropic Messages API over plain HTTP; [`hostile`] is the hostile-text strategy for property tests.

pub mod hostile;
pub mod mock_anthropic;
