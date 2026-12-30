//! Integration tests of the `spidair-ext` crate, one binary (`cargo nextest run -p spidair-ext`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

mod effect;
mod effect_shape;
mod event;
mod flags;
mod gates;
mod input;
mod markdown;
mod panic;
mod registry;
mod ui_state;
