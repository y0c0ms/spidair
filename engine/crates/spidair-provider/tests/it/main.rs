//! Integration tests of the `spidair-provider` crate, one binary (`cargo nextest run -p spidair-provider`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

mod common;

mod cache;
mod external;
mod google;
mod google_routes;
mod google_wire;
mod images;
mod import;
mod responses;
mod stream;
mod strict;
mod wait;
