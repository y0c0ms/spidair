//! The engine's HTTP clients. Every `reqwest::Client` is built here, so a machine whose certificate store is empty or
//! unreadable (a minimal container image) cannot stop the engine. When the platform store leaves nothing to verify
//! certificates with, the client is built with the Mozilla roots bundled in the binary (`webpki-root-certs`), and one
//! line says so. The TLS configuration is reqwest's own in both cases, so the hybrid X25519MLKEM768 key exchange is the
//! same. On Linux the platform store is files, which reqwest reads and parses for every client; here they are read once and
//! every client gets the same certificates ([`native_client`]). A plain `http://` endpoint needs no roots at all and works in either case.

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
    if let Some(client) = native_client(&configure) {
        return Ok(client);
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

/// A client whose roots are the system's CA certificates as this process first read them. `None` when there are none, or
/// one of them cannot be used: reqwest's own reading of the store then decides, and says why it fails.
#[cfg(target_os = "linux")]
fn native_client(configure: &impl Fn(ClientBuilder) -> ClientBuilder) -> Option<Client> {
    static NATIVE: std::sync::OnceLock<Vec<Certificate>> = std::sync::OnceLock::new();
    let roots = NATIVE.get_or_init(|| {
        let found = rustls_native_certs::load_native_certs().certs;
        found.iter().filter_map(|der| Certificate::from_der(der).ok()).collect()
    });
    if roots.is_empty() {
        return None;
    }
    configure(Client::builder())
        .tls_certs_only(roots.iter().cloned())
        .build()
        .ok()
}

/// Elsewhere the operating system verifies the certificates itself: there is nothing to read.
#[cfg(not(target_os = "linux"))]
fn native_client(_configure: &impl Fn(ClientBuilder) -> ClientBuilder) -> Option<Client> {
    None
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
        if !without_system_roots("tests::bundled_roots_build_a_client") {
            return;
        }
        assert!(bundled_client(|builder| builder).is_ok());
    }

    /// Runs `test` again in its own process with an empty certificate store, where only the bundled roots can build a
    /// client. True in that process, which then makes the test's assertions.
    #[cfg(target_os = "linux")]
    fn without_system_roots(test: &str) -> bool {
        const CHILD: &str = "SPIDAIR_HTTP_NO_ROOTS_CHILD";
        if std::env::var_os(CHILD).is_some() {
            return true;
        }
        let dir = std::env::temp_dir().join(format!("spidair-http-{}-{}", std::process::id(), test.len()));
        let certs = dir.join("certs");
        std::fs::create_dir_all(&certs).unwrap();
        let store = dir.join("roots.pem");
        std::fs::write(&store, "").unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .env(CHILD, "1")
            .env("SSL_CERT_FILE", &store)
            .env("SSL_CERT_DIR", &certs)
            .output()
            .unwrap();
        std::fs::remove_dir_all(&dir).ok();
        let report = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && report.contains("1 passed"), "{report}");
        false
    }

    /// Elsewhere the system's store cannot be taken away: the assertions run in this process.
    #[cfg(not(target_os = "linux"))]
    fn without_system_roots(_test: &str) -> bool {
        true
    }

    /// The second client does not read the CA files again: the store is moved away between the two.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_system_certificates_are_read_once_for_all_clients() {
        // Its own process: the store is read once per process, and the variable that names it is the process's.
        const CHILD: &str = "SPIDAIR_HTTP_ROOTS_CHILD";
        if let Some(store) = std::env::var_os(CHILD) {
            assert!(
                native_client(&|builder| builder).is_some(),
                "the store of the test is read"
            );
            std::fs::remove_file(store).unwrap();
            assert!(
                native_client(&|builder| builder).is_some(),
                "and kept for the next client"
            );
            return;
        }
        let dir = std::env::temp_dir().join(format!("spidair-http-roots-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = dir.join("roots.pem");
        std::fs::write(&store, pem(webpki_root_certs::TLS_SERVER_ROOT_CERTS[0].as_ref())).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::the_system_certificates_are_read_once_for_all_clients",
            ])
            .env(CHILD, &store)
            .env("SSL_CERT_FILE", &store)
            .env_remove("SSL_CERT_DIR")
            .status()
            .unwrap();
        std::fs::remove_dir_all(&dir).ok();
        assert!(status.success());
    }

    /// `der` as a PEM certificate.
    #[cfg(target_os = "linux")]
    fn pem(der: &[u8]) -> String {
        use base64::Engine as _;
        let text = base64::engine::general_purpose::STANDARD.encode(der);
        let lines: Vec<&str> = text
            .as_bytes()
            .chunks(64)
            .map(|l| std::str::from_utf8(l).unwrap())
            .collect();
        format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            lines.join("\n")
        )
    }

    #[test]
    fn client_builds_with_the_platform_or_the_bundled_roots() {
        assert!(client().is_ok());
        if !without_system_roots("tests::client_builds_with_the_platform_or_the_bundled_roots") {
            return;
        }
        assert!(client().is_ok(), "no system roots: the bundled ones are used");
    }
}
