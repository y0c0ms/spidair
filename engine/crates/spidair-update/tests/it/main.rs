//! Integration tests of `spidair-update`, one binary (`cargo nextest run -p spidair-update`).

mod api;
mod client;
#[cfg(unix)]
mod install;
#[cfg(unix)]
mod local;
#[cfg(unix)]
mod release_key_cli;
mod server;
mod verify;
