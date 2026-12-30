//! Integration tests of the `spidair-guard` crate, one binary (`cargo nextest run -p spidair-guard`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

mod attack;
mod command;
mod findings;
mod kill;
mod learned;
mod lists;
mod redaction;
mod redteam;
mod referenced;
mod remote;
mod rescue;
mod settings;
mod spec_b13;
mod suite;
mod windows_paths;
