//! Integration tests of the `spidair-search` crate, one binary (`cargo nextest run -p spidair-search`): each former
//! `tests/<name>.rs` is module `<name>`. The live Gemini test is compiled only with the `gemini` feature.

mod codex_live;
mod live;
mod scout;
mod search_log;
mod tools;

#[cfg(feature = "gemini")]
mod gemini_live;
