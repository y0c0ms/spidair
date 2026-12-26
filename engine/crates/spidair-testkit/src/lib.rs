//! Dev-only test support for the spidair engine, shared by the crates' integration tests and the interactive pty tests.
//!
//! Not published (`publish = false`). [`mock_anthropic`] is a scripted Anthropic Messages API over plain HTTP; it checks the
//! prompt-cache invariant of every session ([`cache_invariant`]) and the request-shape rules ([`request_shape`]) on every
//! body it receives. [`hostile`] is the hostile-text strategy for property tests. `console` (Windows only) writes keys
//! into a spidair's console and lists its child processes. `x_program` (Linux only) is a small X program for the tests of the
//! Browser tab's hidden display.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

pub mod cache_invariant;
#[cfg(windows)]
pub mod console;
pub mod hostile;
pub mod mock_anthropic;
mod prefix_cache;
pub mod race;
pub mod repertoire;
pub mod request_shape;
#[cfg(target_os = "linux")]
pub mod x_program;
