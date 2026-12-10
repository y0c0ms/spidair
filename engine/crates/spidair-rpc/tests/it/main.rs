//! Integration tests of the `spidair-rpc` crate, one binary (`cargo nextest run -p spidair-rpc`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

mod mock_anthropic_selftest;
mod rpc;
