//! The fixtures of the integration tests: a key of their own, a fake engine binary, archives, a checksum manifest, and
//! a wiremock release server. The release private key is not in the repository, so every test signs with a test key and
//! hands its public key to `ReleaseTrust::from_public_key_hex`.
//!
//! The end-to-end tests (the `install` module) run a fake engine, so they are Unix only; the wiremock helpers below are
//! gated with them.

#![expect(clippy::expect_used, reason = "test fixtures fail the test on misuse")]

use std::fmt::Write as _;
use std::io::Write as _;

#[cfg(unix)]
use semver::Version;
use spidair_update::release_key;

#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use wiremock::matchers::{method, path};
#[cfg(unix)]
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A deterministic test key: the seed is `fill` repeated, so the public key and every signature are reproducible.
pub(crate) struct TestKey {
    /// The private seed, hex.
    pub(crate) seed: String,
    /// The public key, hex (what the trust anchor is built from).
    pub(crate) public: String,
}

/// A test key with all seed bytes set to `fill`.
pub(crate) fn test_key(fill: u8) -> TestKey {
    let seed = format!("{fill:02x}").repeat(32);
    TestKey {
        public: release_key::public_key(&seed).expect("test key"),
        seed,
    }
}

/// A fake engine binary (a shell script) that reports `version` and does not know `--restart-preflight`, like a build
/// from before `engine/restart`.
pub(crate) fn engine_script(version: &str, commit: &str) -> String {
    format!(
        "#!/bin/sh\n\
         case \"$1\" in\n\
           --version) echo \"spidair {version} ({commit})\"; exit 0;;\n\
           --restart-preflight) echo \"error: unexpected argument '--restart-preflight' found\" >&2; exit 2;;\n\
           *) exit 0;;\n\
         esac\n"
    )
}

/// A fake engine binary that supports `--restart-preflight` and exits with `preflight_code`.
#[cfg(unix)]
pub(crate) fn engine_script_with_preflight(version: &str, commit: &str, preflight_code: i32) -> String {
    format!(
        "#!/bin/sh\n\
         case \"$1\" in\n\
           --version) echo \"spidair {version} ({commit})\"; exit 0;;\n\
           --restart-preflight) echo preflight ran; exit {preflight_code};;\n\
           *) exit 0;;\n\
         esac\n"
    )
}

/// A `.tar.gz` holding one file (the engine) at the archive root.
pub(crate) fn tar_gz(name: &str, body: &[u8]) -> Vec<u8> {
    tar_gz_files(&[(name, body)])
}

/// A `.tar.gz` holding the given files at the archive root (the engine, and the PDF helper when a test adds it).
pub(crate) fn tar_gz_files(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, body) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder.append_data(&mut header, name, *body).expect("tar entry");
    }
    let tar = builder.into_inner().expect("tar");
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&tar).expect("gzip");
    encoder.finish().expect("gzip")
}

/// The SHA-384 of `bytes`.
pub(crate) fn digest(bytes: &[u8]) -> [u8; 48] {
    use sha2::{Digest as _, Sha384};
    let digest = Sha384::digest(bytes);
    let mut out = [0u8; 48];
    out.copy_from_slice(&digest);
    out
}

/// The SHA-384 (hex) of `bytes`, as `sha384sum` prints it.
pub(crate) fn sha384_hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(96);
    for byte in &digest(bytes) {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// A `SHA384SUMS` manifest: `<sha384>  <name>` per archive.
pub(crate) fn sums_manifest(entries: &[(&str, &[u8])]) -> String {
    let mut text = String::new();
    for (name, body) in entries {
        text.push_str(&sha384_hex(body));
        text.push_str("  ");
        text.push_str(name);
        text.push('\n');
    }
    text
}

/// The engine asset name of a version on the test platform.
#[cfg(unix)]
pub(crate) fn asset_name(version: &Version) -> String {
    format!("spidair-{version}-x86_64-unknown-linux-gnu.tar.gz")
}

/// One release object as the Forgejo API sends it, with the three assets pointing at `server`.
#[cfg(unix)]
pub(crate) fn release_json(server: &str, version: &Version, notes: &str) -> serde_json::Value {
    let name = asset_name(version);
    let tag = format!("v{version}");
    let asset = |file: &str| {
        serde_json::json!({
            "name": file,
            "size": 1234,
            "browser_download_url": format!("{server}/download/{tag}/{file}"),
        })
    };
    serde_json::json!({
        "id": 1,
        "tag_name": tag,
        "name": format!("spidair {version}"),
        "body": notes,
        "draft": false,
        "prerelease": false,
        "assets": [asset(&name), asset("SHA384SUMS"), asset("SHA384SUMS.mldsa")],
    })
}

/// A release the updater must not take: a draft.
#[cfg(unix)]
pub(crate) fn hidden_release(server: &str) -> serde_json::Value {
    let mut release = release_json(server, &Version::new(9, 9, 9), "not for the stable channel");
    release["draft"] = serde_json::json!(true);
    release
}

/// Mounts a JSON answer at `route`.
#[cfg(unix)]
pub(crate) async fn mount_json(server: &MockServer, route: &str, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(route.to_owned()))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

/// Mounts a byte answer at `route`.
#[cfg(unix)]
pub(crate) async fn mount_bytes(server: &MockServer, route: &str, body: Vec<u8>) {
    Mock::given(method("GET"))
        .and(path(route.to_owned()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
        .mount(server)
        .await;
}

/// A layout under a temp home with `version` installed and active (a real shell script as its binary).
#[cfg(unix)]
pub(crate) fn layout_with(home: &Path, version: &Version) -> spidair_update::Layout {
    let layout = spidair_update::Layout::for_home(home);
    let dir = layout.version_dir(version);
    std::fs::create_dir_all(&dir).expect("version dir");
    std::fs::write(dir.join("spidair"), engine_script(&version.to_string(), "old")).expect("old binary");
    layout.swap_to(version).expect("swap");
    layout
}
