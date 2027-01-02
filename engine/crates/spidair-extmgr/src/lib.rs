//! Extension manifests, discovery, settings and state for the spidair engine.
//!
//! An extension is a directory with an `extension.toml` (its manifest) and, when it has user-facing settings, a
//! `settings.schema.json` beside it. The built-in extensions ship the same two files, embedded by `ext-builtin`.
//! This crate reads them, checks them against the host's API version and the user's `extensions` settings, and says
//! for each extension whether it is active, validated, disabled or refused. It is a library: the host calls it at
//! startup. It runs no extension code; the compiled-in set is passed in by the caller.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod config;
mod diagnose;
mod discover;
mod manifest;
mod requires;
mod rows;
mod schema;
mod state;

pub use config::ExtConfig;
pub use diagnose::{Finding, Level, diagnose};
pub use discover::{Loaded, Scanned, builtin_manifests, discover_user};
pub use manifest::{Manifest, check_api};
pub use requires::held_off_by_requires;
pub use rows::{DeclaredKind, DeclaredRow, declared_rows};
pub use schema::validate_settings;
pub use state::{Entry, ExtState, Origin, resolve};
