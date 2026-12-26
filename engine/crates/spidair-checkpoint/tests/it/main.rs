//! Integration tests of the `spidair-checkpoint` crate, one binary (`cargo nextest run -p spidair-checkpoint`):
//! each former `tests/<name>.rs` is module `<name>`.

mod git;
mod hook;
mod panes;
mod store;
