//! Integration tests of the `spidair-browser-view` crate, one binary (`cargo nextest run -p spidair-browser-view`): each
//! former `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

mod common;

mod client;
mod daemon;
