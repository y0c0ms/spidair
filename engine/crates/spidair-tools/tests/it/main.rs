//! Integration tests of the `spidair-tools` crate, one binary (`cargo nextest run -p spidair-tools`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

mod bash;
mod bash_leftovers_on_windows;
mod control_chars;
mod tmp_on_windows;
mod verify_mutants_bash;
mod verify_mutants_edit;
mod verify_mutants_misc;
mod verify_mutants_names_on_windows;
mod verify_mutants_read;
mod windows_output;
