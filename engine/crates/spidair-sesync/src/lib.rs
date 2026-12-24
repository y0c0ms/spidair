//! What sesync publishes about the sessions it mirrors, for the `/resume` panel's sesync tab (`/import` opens that
//! tab): [`sessions`] reads sesync's state directory (behind [`sessions::Source`]) and [`convert`] turns one of its
//! sessions into a spidair session file. The engine never runs or installs sesync; it reads what sesync already writes.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

pub mod convert;
pub mod sessions;
