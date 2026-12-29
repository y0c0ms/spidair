//! Integration tests of the `spidair-types` crate, one binary (`cargo nextest run -p spidair-types`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

mod roundtrip;
mod settings_file;
mod user_text;
mod verify_mutants;
