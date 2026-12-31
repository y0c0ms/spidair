//! The daemon file (`~/.browsermcp/daemon.json`): the view port and token, read after a permission check.

use std::fmt;
use std::path::Path;

use serde::Deserialize;

use crate::{Error, Result, platform};

/// Port and view token of the running `BrowserMCP` daemon.
#[derive(Clone, PartialEq, Eq)]
pub struct DaemonInfo {
    /// Localhost port of the view endpoint.
    pub port: u16,
    /// Token that authorises the view connection. Never printed: `Debug` redacts it.
    pub token: String,
}

impl fmt::Debug for DaemonInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonInfo")
            .field("port", &self.port)
            .field("token", &"<redacted>")
            .finish()
    }
}

#[derive(Deserialize)]
struct DaemonWire {
    port: Option<u16>,
    #[serde(rename = "viewToken")]
    view_token: Option<String>,
}

/// Reads port and token from the daemon file. Refuses the file unless its mode is 0600 (no group or other
/// access), and refuses a file without a usable port or token. The token is not logged or put in errors.
pub fn read_daemon_info(path: impl AsRef<Path>) -> Result<DaemonInfo> {
    let path = path.as_ref();
    let shown = path.display().to_string();
    let mut file = std::fs::File::open(path)?;
    platform::check_private(&file, &shown)?;
    let text = std::io::read_to_string(&mut file)?;
    parse_daemon_info(&text)
}

fn parse_daemon_info(text: &str) -> Result<DaemonInfo> {
    let wire: DaemonWire = serde_json::from_str(text)?;
    match (wire.port, wire.view_token) {
        (Some(port), Some(token)) if !token.is_empty() => Ok(DaemonInfo { port, token }),
        _ => Err(Error::BadDaemonFile),
    }
}
