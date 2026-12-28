//! Integration tests of the `spidair-lazy` crate, one binary (`cargo nextest run -p spidair-lazy`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

mod support;

mod dispatch;
mod registry;
mod triggers;
