//! The updater against a fake release server: a good release installed and rolled back, then the ways a bad one is
//! refused (tampered archive, tampered manifest, another key, a wrong preflight).

#![expect(clippy::unwrap_used, reason = "tests fail loudly")]

use semver::Version;
use spidair_update::{Check, Layout, ReleaseClient, ReleaseTrust, UpdateConfig, check, install, release_key, rollback};
use wiremock::MockServer;

use crate::server::{
    TestKey, asset_name, hidden_release, layout_with, mount_bytes, mount_json, release_json, sha384_hex, sums_manifest,
    tar_gz, tar_gz_files, test_key,
};

/// A release the test server serves: signed by its own key.
struct Fixture {
    key: TestKey,
    version: Version,
    notes: String,
    archive: Vec<u8>,
    manifest: String,
    signature: String,
}

impl Fixture {
    fn new(version: &str, notes: &str) -> Self {
        let key = test_key(7);
        let version = Version::parse(version).unwrap();
        let archive = tar_gz(
            "spidair",
            super::server::engine_script(&version.to_string(), "deadbeef").as_bytes(),
        );
        let manifest = sums_manifest(&[(asset_name(&version).as_str(), &archive)]);
        let signature = release_key::sign(&key.seed, manifest.as_bytes()).unwrap();
        Self {
            key,
            version,
            notes: notes.to_owned(),
            archive,
            manifest,
            signature,
        }
    }

    /// Serves the release, with the given archive/manifest/signature bytes (the tampering tests pass their own).
    async fn serve(&self, archive: &[u8], manifest: &str, signature: &str) -> MockServer {
        let server = MockServer::start().await;
        let base = server.uri();
        let release = release_json(&base, &self.version, &self.notes);
        mount_json(
            &server,
            "/api/v1/repos/y0c0ms/spidair/releases",
            serde_json::json!([release, hidden_release(&base)]),
        )
        .await;
        let tag = format!("v{}", self.version);
        mount_bytes(
            &server,
            &format!("/download/{tag}/{}", asset_name(&self.version)),
            archive.to_vec(),
        )
        .await;
        mount_bytes(
            &server,
            &format!("/download/{tag}/SHA384SUMS"),
            manifest.as_bytes().to_vec(),
        )
        .await;
        mount_bytes(
            &server,
            &format!("/download/{tag}/SHA384SUMS.mldsa"),
            signature.as_bytes().to_vec(),
        )
        .await;
        server
    }

    fn trust(&self) -> ReleaseTrust {
        ReleaseTrust::from_public_key_hex(&self.key.public).unwrap()
    }
}

fn client(server: &MockServer, token: Option<&str>) -> ReleaseClient {
    ReleaseClient::new(UpdateConfig::new(
        server.uri(),
        "y0c0ms/spidair",
        token.map(str::to_owned),
    ))
    .unwrap()
}

fn home() -> (tempfile::TempDir, Layout) {
    let home = tempfile::tempdir().unwrap();
    let layout = layout_with(home.path(), &Version::new(0, 1, 0));
    (home, layout)
}

#[tokio::test]
async fn installs_a_verified_release_and_rolls_back() {
    let fixture = Fixture::new("0.1.1", "Release notes for 0.1.1");
    let server = fixture
        .serve(&fixture.archive, &fixture.manifest, &fixture.signature)
        .await;
    let client = client(&server, None);
    let trust = fixture.trust();
    let (_home, layout) = home();
    let current = Version::new(0, 1, 0);

    let found = check(&client, &current).await.unwrap();
    assert_eq!(
        found,
        Check::Available {
            current: current.clone(),
            version: fixture.version.clone(),
            notes: fixture.notes.clone()
        }
    );

    let outcome = install(&client, &layout, &trust, None, &current).await.unwrap();
    assert_eq!(outcome.version, fixture.version);
    assert_eq!(outcome.previous, Some(current.clone()));
    assert_eq!(outcome.commit.as_deref(), Some("deadbeef"));
    assert!(
        !outcome.restart,
        "a binary without --restart-preflight is still installed"
    );
    assert_eq!(layout.current().unwrap(), Some(fixture.version.clone()));
    assert_eq!(layout.previous().unwrap(), Some(current.clone()));
    assert!(
        !layout.version_dir(&fixture.version).join("spidair-pdf").exists(),
        "an archive without the PDF helper installs without one"
    );
    let output = std::process::Command::new(layout.binary(&fixture.version))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("0.1.1"));

    assert_eq!(
        check(&client, &fixture.version).await.unwrap(),
        Check::UpToDate {
            current: fixture.version.clone()
        }
    );

    assert_eq!(rollback(&layout).unwrap(), (fixture.version.clone(), current.clone()));
    assert_eq!(layout.current().unwrap(), Some(current));
    assert_eq!(layout.previous().unwrap(), Some(fixture.version));
}

/// A version that is already on disk (the rollback target, or one another session installed) is made active again
/// after its preflight, with nothing downloaded: updating forward from a rollback works.
#[tokio::test]
async fn an_installed_version_is_activated_again_without_download() {
    let fixture = Fixture::new("0.1.1", "Release notes for 0.1.1");
    let server = fixture
        .serve(&fixture.archive, &fixture.manifest, &fixture.signature)
        .await;
    let client = client(&server, None);
    let trust = fixture.trust();
    let (_home, layout) = home();
    let current = Version::new(0, 1, 0);
    install(&client, &layout, &trust, None, &current).await.unwrap();
    assert_eq!(rollback(&layout).unwrap(), (fixture.version.clone(), current.clone()));
    let downloads = |requests: &[wiremock::Request]| {
        requests
            .iter()
            .filter(|r| r.url.path().starts_with("/download/"))
            .count()
    };
    let before = downloads(&server.received_requests().await.unwrap());

    let outcome = install(&client, &layout, &trust, None, &current).await.unwrap();
    assert_eq!(outcome.version, fixture.version);
    assert!(!outcome.replaced_broken, "the copy on disk passed its preflight");
    assert_eq!(layout.current().unwrap(), Some(fixture.version.clone()));
    assert_eq!(layout.previous().unwrap(), Some(current));
    let after = downloads(&server.received_requests().await.unwrap());
    assert_eq!(after, before, "nothing was downloaded: the binary on disk was used");
}

/// A copy of the version that is on disk broken (a cut binary, a wrong file) fails its preflight: it is replaced by the
/// verified download and installed.
#[tokio::test]
async fn a_broken_copy_on_disk_is_replaced_by_the_download() {
    let fixture = Fixture::new("0.1.1", "");
    let server = fixture
        .serve(&fixture.archive, &fixture.manifest, &fixture.signature)
        .await;
    let client = client(&server, None);
    let (_home, layout) = home();
    std::fs::create_dir_all(layout.version_dir(&fixture.version)).unwrap();
    std::fs::write(layout.binary(&fixture.version), "not a binary").unwrap();
    let outcome = install(&client, &layout, &fixture.trust(), None, &Version::new(0, 1, 0))
        .await
        .unwrap();
    assert_eq!(outcome.version, fixture.version);
    assert!(
        outcome.replaced_broken,
        "the broken copy on disk was replaced by the download"
    );
    assert_eq!(layout.current().unwrap(), Some(fixture.version.clone()));
    let output = std::process::Command::new(layout.binary(&fixture.version))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success());
}

/// When the archive of the version that would replace a broken copy is itself bad, nothing is changed: the old
/// version stays active and the directory on disk is left as it was.
#[tokio::test]
async fn a_bad_archive_leaves_a_broken_copy_on_disk_alone() {
    let fixture = Fixture::new("0.1.1", "");
    // The archive reports another version, so its preflight fails.
    let wrong = super::server::engine_script("0.2.0", "deadbeef");
    let archive = tar_gz("spidair", wrong.as_bytes());
    let manifest = sums_manifest(&[(asset_name(&fixture.version).as_str(), &archive)]);
    let signature = release_key::sign(&fixture.key.seed, manifest.as_bytes()).unwrap();
    let server = fixture.serve(&archive, &manifest, &signature).await;
    let client = client(&server, None);
    let (_home, layout) = home();
    std::fs::create_dir_all(layout.version_dir(&fixture.version)).unwrap();
    std::fs::write(layout.binary(&fixture.version), "not a binary").unwrap();
    let current = Version::new(0, 1, 0);
    assert!(
        install(&client, &layout, &fixture.trust(), None, &current)
            .await
            .is_err()
    );
    assert_eq!(layout.current().unwrap(), Some(current), "the old version stays active");
    assert_eq!(
        std::fs::read_to_string(layout.binary(&fixture.version)).unwrap(),
        "not a binary",
        "the directory on disk is left as it was"
    );
    let leftovers: Vec<_> = std::fs::read_dir(layout.versions())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
        .collect();
    assert!(leftovers.is_empty(), "no staging left: {leftovers:?}");
}

#[tokio::test]
async fn an_archive_with_the_pdf_helper_installs_the_helper_beside_the_engine() {
    let fixture = Fixture::new("0.1.1", "");
    let engine = super::server::engine_script("0.1.1", "deadbeef");
    let archive = tar_gz_files(&[("spidair", engine.as_bytes()), ("spidair-pdf", b"#!/bin/sh\nexit 0\n")]);
    let manifest = sums_manifest(&[(asset_name(&fixture.version).as_str(), &archive)]);
    let signature = release_key::sign(&fixture.key.seed, manifest.as_bytes()).unwrap();
    let server = fixture.serve(&archive, &manifest, &signature).await;
    let client = client(&server, None);
    let (_home, layout) = home();

    install(&client, &layout, &fixture.trust(), None, &Version::new(0, 1, 0))
        .await
        .unwrap();
    let dir = layout.version_dir(&fixture.version);
    assert_eq!(std::fs::read(dir.join("spidair-pdf")).unwrap(), b"#!/bin/sh\nexit 0\n");
    assert!(layout.binary(&fixture.version).is_file());
}

/// What an update made by 0.2.11 leaves: the new engine without its helpers. `--to` the running version adds them, from a verified
/// archive only, and leaves the engine and the links alone; with nothing missing it is refused as before.
#[tokio::test]
async fn the_helpers_an_old_updater_left_out_are_added_to_the_running_version() {
    let fixture = Fixture::new("0.1.0", "");
    let engine = super::server::engine_script("0.1.0", "deadbeef");
    let archive = tar_gz_files(&[
        ("spidair", engine.as_bytes()),
        ("spidair-pdf", b"pdf"),
        ("spidair-voice-io", b"voice"),
    ]);
    let manifest = sums_manifest(&[(asset_name(&fixture.version).as_str(), &archive)]);
    let signature = release_key::sign(&fixture.key.seed, manifest.as_bytes()).unwrap();
    let running = fixture.version.clone();
    let (_home, layout) = home();
    let dir = layout.version_dir(&running);
    let old_engine = std::fs::read(layout.binary(&running)).unwrap();
    let names = || {
        let mut names: Vec<_> = std::fs::read_dir(layout.versions())
            .unwrap()
            .chain(std::fs::read_dir(&dir).unwrap())
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };

    let mut broken = archive.clone();
    broken[20] ^= 0xff;
    let server = fixture.serve(&broken, &manifest, &signature).await;
    let error = install(
        &client(&server, None),
        &layout,
        &fixture.trust(),
        Some(&running),
        &running,
    )
    .await
    .err()
    .unwrap()
    .to_string();
    assert!(error.contains("SHA-384"), "{error}");
    assert_eq!(names(), ["0.1.0", "spidair"]);

    let server = fixture.serve(&archive, &manifest, &signature).await;
    let client = client(&server, None);
    let outcome = install(&client, &layout, &fixture.trust(), Some(&running), &running)
        .await
        .unwrap();
    assert_eq!((&outcome.version, &outcome.previous), (&running, &None));
    assert_eq!(names(), ["0.1.0", "spidair", "spidair-pdf", "spidair-voice-io"]);
    assert_eq!(std::fs::read(dir.join("spidair-pdf")).unwrap(), b"pdf");
    assert_eq!(std::fs::read(layout.binary(&running)).unwrap(), old_engine);
    assert_eq!(layout.current().unwrap(), Some(running.clone()));

    let again = install(&client, &layout, &fixture.trust(), Some(&running), &running).await;
    assert!(again.err().unwrap().to_string().contains("is the running version"));
}

#[tokio::test]
async fn a_tampered_archive_is_not_installed() {
    let fixture = Fixture::new("0.1.1", "");
    let mut archive = fixture.archive.clone();
    let last = archive.len() - 1;
    archive[last] ^= 0xff;
    let server = fixture.serve(&archive, &fixture.manifest, &fixture.signature).await;
    let client = client(&server, None);
    let (_home, layout) = home();
    let current = Version::new(0, 1, 0);

    let error = install(&client, &layout, &fixture.trust(), None, &current)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("SHA-384"), "{error}");
    assert_eq!(layout.current().unwrap(), Some(current));
    assert!(!layout.version_dir(&fixture.version).exists());
}

/// A properly signed manifest that names only another target's archive, with the digest of the archive served: there is
/// no line to check the download against, so nothing is installed.
#[tokio::test]
async fn a_signed_manifest_without_the_archives_line_is_not_installed() {
    let fixture = Fixture::new("0.1.1", "");
    let manifest = sums_manifest(&[("spidair-0.1.1-aarch64-unknown-linux-gnu.tar.gz", &fixture.archive)]);
    let signature = release_key::sign(&fixture.key.seed, manifest.as_bytes()).unwrap();
    let server = fixture.serve(&fixture.archive, &manifest, &signature).await;
    let client = client(&server, None);
    let (_home, layout) = home();
    let current = Version::new(0, 1, 0);

    let error = install(&client, &layout, &fixture.trust(), None, &current)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("has no line for"), "{error}");
    assert_eq!(layout.current().unwrap(), Some(current));
    assert!(!layout.version_dir(&fixture.version).exists());
}

#[tokio::test]
async fn a_tampered_manifest_is_not_installed() {
    let fixture = Fixture::new("0.1.1", "");
    let manifest = fixture.manifest.replace("  spidair-", "  spidair-0.0.0-");
    let server = fixture.serve(&fixture.archive, &manifest, &fixture.signature).await;
    let client = client(&server, None);
    let (_home, layout) = home();
    let current = Version::new(0, 1, 0);

    let error = install(&client, &layout, &fixture.trust(), None, &current)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("not signed by the spidair release key"), "{error}");
    assert_eq!(layout.current().unwrap(), Some(current));
}

#[tokio::test]
async fn a_release_signed_by_another_key_is_not_installed() {
    let fixture = Fixture::new("0.1.1", "");
    let other = test_key(9);
    let signature = release_key::sign(&other.seed, fixture.manifest.as_bytes()).unwrap();
    let server = fixture.serve(&fixture.archive, &fixture.manifest, &signature).await;
    let client = client(&server, None);
    let (_home, layout) = home();
    let current = Version::new(0, 1, 0);

    let error = install(&client, &layout, &fixture.trust(), None, &current)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("not signed by the spidair release key"), "{error}");
    assert_eq!(layout.current().unwrap(), Some(current));
}

#[tokio::test]
async fn a_binary_that_reports_another_version_is_not_swapped_in() {
    let fixture = Fixture::new("0.1.1", "");
    let impostor = tar_gz("spidair", super::server::engine_script("0.0.9", "badc0de").as_bytes());
    let manifest = sums_manifest(&[(asset_name(&fixture.version).as_str(), &impostor)]);
    let signature = release_key::sign(&fixture.key.seed, manifest.as_bytes()).unwrap();
    let server = fixture.serve(&impostor, &manifest, &signature).await;
    let client = client(&server, None);
    let (_home, layout) = home();
    let current = Version::new(0, 1, 0);

    let error = install(&client, &layout, &fixture.trust(), None, &current)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("preflight") && error.contains("0.0.9"), "{error}");
    assert_eq!(layout.current().unwrap(), Some(current));
    assert!(!layout.version_dir(&fixture.version).exists());
    // The staging directory is gone too: nothing half-installed is left.
    let leftovers: Vec<String> = std::fs::read_dir(layout.versions())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with('.'))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[tokio::test]
async fn a_binary_that_passes_the_restart_preflight_reports_it() {
    let fixture = Fixture::new("0.1.1", "");
    let script = super::server::engine_script_with_preflight("0.1.1", "cafebabe", 0);
    let archive = tar_gz("spidair", script.as_bytes());
    let manifest = sums_manifest(&[(asset_name(&fixture.version).as_str(), &archive)]);
    let signature = release_key::sign(&fixture.key.seed, manifest.as_bytes()).unwrap();
    let server = fixture.serve(&archive, &manifest, &signature).await;
    let client = client(&server, None);
    let (_home, layout) = home();

    let outcome = install(&client, &layout, &fixture.trust(), None, &Version::new(0, 1, 0))
        .await
        .unwrap();
    assert!(outcome.restart);
    assert_eq!(outcome.commit.as_deref(), Some("cafebabe"));
}

#[tokio::test]
async fn a_failing_restart_preflight_blocks_the_install() {
    let fixture = Fixture::new("0.1.1", "");
    let script = super::server::engine_script_with_preflight("0.1.1", "cafebabe", 1);
    let archive = tar_gz("spidair", script.as_bytes());
    let manifest = sums_manifest(&[(asset_name(&fixture.version).as_str(), &archive)]);
    let signature = release_key::sign(&fixture.key.seed, manifest.as_bytes()).unwrap();
    let server = fixture.serve(&archive, &manifest, &signature).await;
    let client = client(&server, None);
    let (_home, layout) = home();

    let error = install(&client, &layout, &fixture.trust(), None, &Version::new(0, 1, 0))
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("--restart-preflight failed"), "{error}");
    assert_eq!(layout.current().unwrap(), Some(Version::new(0, 1, 0)));
}

#[tokio::test]
async fn an_install_of_the_running_version_is_refused() {
    let fixture = Fixture::new("0.1.1", "");
    let server = fixture
        .serve(&fixture.archive, &fixture.manifest, &fixture.signature)
        .await;
    let client = client(&server, None);
    let (_home, layout) = home();
    let error = install(
        &client,
        &layout,
        &fixture.trust(),
        Some(&fixture.version),
        &fixture.version,
    )
    .await
    .err()
    .unwrap()
    .to_string();
    assert!(error.contains("is the running version"), "{error}");
}

#[tokio::test]
async fn a_token_is_sent_but_never_required_by_the_default_server() {
    // A private repository needs the header on every request: the list, the manifest, the signature and the archive.
    let fixture = Fixture::new("0.1.1", "");
    let server = fixture
        .serve(&fixture.archive, &fixture.manifest, &fixture.signature)
        .await;
    let client = client(&server, Some("secret-token"));
    let (_home, layout) = home();
    install(&client, &layout, &fixture.trust(), None, &Version::new(0, 1, 0))
        .await
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4);
    for request in requests {
        let sent = request.headers.get("authorization").and_then(|v| v.to_str().ok());
        assert_eq!(sent, Some("token secret-token"), "{}", request.url);
    }
}

#[tokio::test]
async fn an_unreachable_server_is_a_network_error() {
    let fixture = Fixture::new("0.1.1", "");
    let client = ReleaseClient::new(UpdateConfig::new("http://127.0.0.1:9", "y0c0ms/spidair", None)).unwrap();
    let error = check(&client, &Version::new(0, 1, 0)).await.err().unwrap().to_string();
    assert!(error.starts_with("network:"), "{error}");
    let _ = fixture;
}

#[tokio::test]
async fn a_release_without_the_archive_for_this_target_is_refused() {
    let fixture = Fixture::new("0.1.1", "");
    let server = MockServer::start().await;
    let base = server.uri();
    let mut release = release_json(&base, &fixture.version, "");
    release["assets"] = serde_json::json!([]);
    mount_json(
        &server,
        "/api/v1/repos/y0c0ms/spidair/releases",
        serde_json::json!([release]),
    )
    .await;
    let client = client(&server, None);
    let (_home, layout) = home();
    let current = Version::new(0, 1, 0);
    // It is not offered as an update, and naming it says what is missing.
    assert_eq!(
        check(&client, &current).await.unwrap(),
        Check::UpToDate {
            current: current.clone()
        }
    );
    let error = install(&client, &layout, &fixture.trust(), Some(&fixture.version), &current)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("has no spidair-0.1.1"), "{error}");
    // The digest helper is what the manifest holds for the real archive.
    assert_eq!(sha384_hex(&fixture.archive).len(), 96);
}

/// A candidate binary (a script the preflight runs directly) that exits 2 from `--restart-preflight` for a reason of
/// its own, not because the flag is unknown: the install must stop, not take "exit 2" for "a binary from before the
/// flag" and swap it in unproven.
#[tokio::test]
async fn a_restart_preflight_that_exits_2_for_another_reason_blocks_the_install() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("spidair");
    std::fs::write(
        &exe,
        "#!/bin/sh\n\
         case \"$1\" in\n\
           --version) echo \"spidair 0.1.1 (abc123)\"; exit 0;;\n\
           --restart-preflight) echo \"error: the agent dir could not be read\" >&2; exit 2;;\n\
           *) exit 0;;\n\
         esac\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let error = spidair_update::preflight(&exe, &Version::new(0, 1, 1))
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("--restart-preflight failed"), "{error}");
}

/// The reason is the end of what the new engine wrote, on one line: the start of a long output says little.
#[tokio::test]
async fn a_failed_restart_preflight_shows_the_last_lines_of_its_error() {
    let fixture = Fixture::new("0.1.1", "");
    let script = "#!/bin/sh\n\
                  case \"$1\" in\n\
                    --version) echo 'spidair 0.1.1 (cafebabe)';;\n\
                    --restart-preflight) printf 'one\\ntwo\\nthree\\nno provider is signed in\\n' >&2; exit 1;;\n\
                  esac\n";
    let archive = tar_gz("spidair", script.as_bytes());
    let manifest = sums_manifest(&[(asset_name(&fixture.version).as_str(), &archive)]);
    let signature = release_key::sign(&fixture.key.seed, manifest.as_bytes()).unwrap();
    let server = fixture.serve(&archive, &manifest, &signature).await;
    let (_home, layout) = home();
    let error = install(
        &client(&server, None),
        &layout,
        &fixture.trust(),
        None,
        &Version::new(0, 1, 0),
    )
    .await
    .err()
    .unwrap()
    .to_string();
    assert!(
        error.ends_with("--restart-preflight failed: two | three | no provider is signed in"),
        "{error}"
    );
}
