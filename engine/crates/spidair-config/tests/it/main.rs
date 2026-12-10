//! Integration tests of the `spidair-config` crate, one binary (`cargo nextest run -p spidair-config`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

mod config;
mod external;
mod google;
mod llama_swap;
mod models_dev;
