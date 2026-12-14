//! The engine's HTTP clients. Every `reqwest::Client` is built here, so a machine whose certificate store is empty or
//! unreadable (a minimal container image) cannot stop the engine. When the platform store leaves nothing to verify
//! certificates with, the client is built with the Mozilla roots bundled in the binary (`webpki-root-certs`), and one
//! line says so. The TLS configuration is reqwest's own in both cases, so the hybrid X25519MLKEM768 key exchange is the
//! same. A plain `http://` endpoint needs no roots at all and works in either case.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

use std::error::Error as _;
use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::{Certificate, Client, ClientBuilder};

/// Set once a client needed the bundled roots: later clients go straight to them.
static BUNDLED_ROOTS: AtomicBool = AtomicBool::new(false);

/// A client from the default builder after `configure`. When that build fails (the platform store has no roots), the
/// same configuration is built with the bundled roots instead.
pub fn build_client(configure: impl Fn(ClientBuilder) -> ClientBuilder) -> Result<Client, reqwest::Error> {
    if BUNDLED_ROOTS.load(Ordering::Relaxed) {
        return bundled_client(configure);
    }
    match configure(Client::builder()).build() {
        Ok(client) => Ok(client),
        Err(platform) => {
            let client = bundled_client(configure)?;
            if !BUNDLED_ROOTS.swap(true, Ordering::Relaxed) {
                let reason = platform
                    .source()
                    .map_or_else(|| platform.to_string(), ToString::to_string);
                spidair_types::log_line(&format!(
                    "no usable system CA certificates ({reason}); HTTPS uses the Mozilla roots bundled in this build"
                ));
            }
            Ok(client)
        }
    }
}

/// A client from the default builder with no platform roots: exactly the bundled Mozilla roots.
fn bundled_client(configure: impl Fn(ClientBuilder) -> ClientBuilder) -> Result<Client, reqwest::Error> {
    let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .map(|der| Certificate::from_der(der.as_ref()))
        .collect::<Result<Vec<_>, _>>()?;
    configure(Client::builder()).tls_certs_only(roots).build()
}

/// A client with the default configuration (see [`build_client`]).
pub fn client() -> Result<Client, reqwest::Error> {
    build_client(|builder| builder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_roots_build_a_client() {
        assert!(bundled_client(|builder| builder).is_ok());
    }

    #[test]
    fn client_builds_with_the_platform_or_the_bundled_roots() {
        assert!(client().is_ok());
    }
}
