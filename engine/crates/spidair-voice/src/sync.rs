//! The mutex of the question state: std's, or loom's under the `loom` feature (the race tests explore its interleavings).

#[cfg(feature = "loom")]
pub(crate) use loom::sync::Mutex;
#[cfg(not(feature = "loom"))]
pub(crate) use std::sync::Mutex;
