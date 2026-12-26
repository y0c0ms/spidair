//! Integration tests of the `spidair-plan` crate, one binary (`cargo nextest run -p spidair-plan`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

mod classify;
mod gate;
mod propose;
