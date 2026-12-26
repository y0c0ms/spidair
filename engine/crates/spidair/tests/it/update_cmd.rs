//! `spidair update --to <version>`: the named release is the target, even when it is older than the running version
//! (a downgrade, which the docs promise). Nothing here installs: the mock server has no checksum manifest, so the run
//! ends at the download, after it has said which version it is after.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::json;
use wiremock::MockServer;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

/// The running engine's version, as the copied binary reports it.
const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// One stable release as the Forgejo API sends it, with the three assets the updater looks for.
fn release(base: &str, version: &str, notes: &str) -> serde_json::Value {
    let tag = format!("v{version}");
    let asset = |file: &str| {
        json!({
            "name": file,
            "size": 1234,
            "browser_download_url": format!("{base}/download/{tag}/{file}"),
        })
    };
    json!({
        "id": 1,
        "tag_name": tag,
        "name": format!("spidair {version}"),
        "body": notes,
        "draft": false,
        "prerelease": false,
        "assets": [
            asset(&format!("spidair-{version}-x86_64-unknown-linux-gnu.tar.gz")),
            asset("SHA384SUMS"),
            asset("SHA384SUMS.mldsa"),
        ],
    })
}

#[tokio::test]
async fn update_to_an_older_release_does_not_stop_at_up_to_date() {
    // The newest stable release is the running version; the operator asks for an older one.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/y0c0ms/spidair/releases"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            release(&server.uri(), CURRENT, "the running version"),
            release(&server.uri(), "0.0.9", "an older release"),
        ])))
        .mount(&server)
        .await;

    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let home = scratch.join("home");
    let root = home.join(".local").join("lib").join("spidair");
    let version_dir = root.join("versions").join(CURRENT);
    std::fs::create_dir_all(&version_dir).unwrap();
    // `/update` only replaces a release install: run the binary from the layout's versions directory, so its
    // `current_exe()` is under `$HOME/.local/lib/spidair`.
    let exe = version_dir.join(if cfg!(windows) { "spidair.exe" } else { "spidair" });
    let built = std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from);
    std::fs::copy(&built, &exe).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let agent = scratch.join("agent");
    std::fs::create_dir_all(&agent).unwrap();

    let out = Command::new(&exe)
        .args(["update", "--to", "0.0.9", "--yes"])
        .current_dir(&scratch)
        .env("HOME", &home)
        .env("SPIDAIR_AGENT_DIR", &agent)
        .env("SPIDAIR_UPDATE_URL", server.uri())
        .env("SPIDAIR_UPDATE_REPO", "y0c0ms/spidair")
        .env_remove("SPIDAIR_UPDATE_TOKEN")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let said = format!("stdout={stdout:?} stderr={stderr:?}");
    assert!(
        !stdout.contains("is up to date"),
        "the named downgrade was skipped as up to date: {said}"
    );
    assert!(
        stdout.contains("target:  0.0.9"),
        "the run names the version it is after: {said}"
    );
    // No checksum manifest is served: the install fails at the download, after the target is named.
    assert!(!out.status.success(), "the run should not have succeeded: {said}");
}
