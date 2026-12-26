//! Integration tests of the `spidair-budget` crate, one binary (`cargo nextest run -p spidair-budget`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

mod budget;
mod children;
mod hook;
mod limits;
mod meter;
mod parse;
