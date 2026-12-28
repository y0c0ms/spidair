//! Integration tests of the `spidair-compact` crate, one binary (`cargo nextest run -p spidair-compact`): each former
//! `tests/<name>.rs` is module `<name>`. The shared helpers stay in `tests/common` (the `replay` example includes them).

#[path = "../common/mod.rs"]
mod common;

mod numbering;
mod replay;
