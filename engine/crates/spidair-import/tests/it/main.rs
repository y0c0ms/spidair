//! Integration tests of the `spidair-import` crate, one binary: each file is a module.
#![expect(
    clippy::unwrap_used,
    reason = "fixture helpers outside #[test] fns; a failure there is a test failure"
)]

mod claude;
mod google;
mod omp;
mod opencode;
mod paths;
mod pi;
mod plan;
