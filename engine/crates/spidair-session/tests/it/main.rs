//! Integration tests of the `spidair-session` crate, one binary (`cargo nextest run -p spidair-session`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

mod common;

mod context_edit;
mod image_resume;
mod inbox;
mod pi_compat;
mod random_use;
mod saver;
mod session;
mod session_cmds;
mod session_files;
mod tolerance;
