//! Provider usage: the quota windows and balances of the connected providers, for `/usage`, the status footer and
//! usage-wait. A port of the Node usage extension core (`extensions/usage/providers.ts`, `format.ts`).
//!
//! Connected providers come from `<agent dir>/auth.json` (an entry's `access`, else `key`; a value shaped like an env
//! var name is read from the environment, as Pi does) with fallbacks `ANTHROPIC_OAUTH_TOKEN`, `ANTHROPIC_API_KEY` and
//! `OPENCODE_API_KEY`. The Google Antigravity login is connected by its stored access token, and read with the token
//! the host refreshes ([`AntigravityLogin`]). Unconnected providers are omitted. The environment and the agent dir are parameters, so tests
//! run hermetically. Every fetch has a 6 s timeout; a failed live fetch serves the last good result from the cache
//! file `<agent dir>/usage-cache.json`, with `cached_at_ms` and the error.
//!
//! usage-wait (the agent's resume) takes its reset time from [`latest_exhausted_reset`]: the latest reset among the
//! windows at 99 % or more (or `rate-limited`) that report one; the agent adds its own margin and fallbacks.
//!
//! Credentials are never printed or put into an error text; a credential that appears in an HTTP error body is
//! replaced by `***`.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

pub mod activity;
mod anthropic;
mod antigravity;
mod auth;
mod cache;
mod fetch;
mod format;
mod opencode;
mod service;
mod time;
mod types;
mod util;

pub use antigravity::{AntigravityCredential, AntigravityLogin};
pub use auth::{AuthStore, Connected, connected, load_auth};
pub use cache::read_cache;
pub use fetch::{Endpoints, Usage};
pub use format::{cached_age, footer_text, format_report, progress_bar, reset_countdown};
pub use service::UsageService;
pub use time::latest_exhausted_reset;
pub use types::{Cache, CacheEntry, ProviderId, ProviderUsage, Status, UsageWindow};
