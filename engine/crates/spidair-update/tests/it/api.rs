//! The releases API against the response the LAN Forgejo actually sent (recorded 2026-12-04), and the URL rewrite that
//! keeps downloads on the configured network.

#![expect(clippy::expect_used, reason = "tests fail loudly")]

use semver::Version;
use spidair_update::{Check, Release, ReleaseClient, UpdateConfig, check, check_version};
use wiremock::MockServer;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

/// The recorded `GET /api/v1/repos/y0c0ms/spidair/releases?limit=5` answer (public data; no token, no secrets).
const RECORDED: &str = include_str!("../fixtures/releases-forgejo-2026-12-04.json");

fn recorded() -> Vec<Release> {
    serde_json::from_str(RECORDED).expect("the recorded Forgejo answer parses")
}

#[test]
fn the_recorded_forgejo_answer_parses() {
    let releases = recorded();
    assert_eq!(releases.len(), 5);
    assert!(releases.iter().all(|release| !release.assets.is_empty()));
    assert!(releases.iter().any(|release| release.draft));
    assert!(releases.iter().any(|release| release.prerelease));
    // No recorded tag is a version, so nothing there is installable. A recorded draft and a recorded prerelease stay so
    // under a version tag.
    let current = Version::new(0, 1, 0);
    assert!(spidair_update::newest(&releases, &current).is_none());
    for unfinished in [
        releases.iter().find(|release| release.draft),
        releases.iter().find(|release| release.prerelease),
    ] {
        let mut tagged = unfinished.expect("recorded").clone();
        tagged.tag_name = "v9.9.9".into();
        assert_eq!(tagged.stable_version(), None);
        // The draft and prerelease flags are all that refuses it.
        (tagged.draft, tagged.prerelease) = (false, false);
        assert_eq!(tagged.stable_version(), Some(Version::new(9, 9, 9)));
    }
}

#[test]
fn an_api_answer_with_new_fields_still_parses() {
    let json = r#"[{"tag_name":"v0.1.1","body":"x","draft":false,"prerelease":false,
        "assets":[{"name":"SHA384SUMS","browser_download_url":"https://h/r/releases/download/v0.1.1/SHA384SUMS","size":9}],
        "something_new":{"nested":[1,2,3]},"pin_order":[]}]"#;
    let releases: Vec<Release> = serde_json::from_str(json).unwrap();
    assert_eq!(releases[0].tag_name, "v0.1.1");
    assert_eq!(releases[0].assets[0].name, "SHA384SUMS");
}

#[test]
fn downloads_go_to_the_configured_base_url_not_the_recorded_root_url() {
    let releases = recorded();
    let release = &releases[0];
    let asset = &release.assets[0];
    // Forgejo answered with its ROOT_URL host, although the API was asked on the LAN.
    assert!(
        asset.browser_download_url.starts_with("https://forge.example.test/"),
        "{}",
        asset.browser_download_url
    );
    let config = UpdateConfig::new("http://192.0.2.178:30080", "y0c0ms/spidair", None);
    assert_eq!(
        config.download_url(&asset.browser_download_url),
        format!(
            "http://192.0.2.178:30080/y0c0ms/spidair/releases/download/{}/{}",
            release.tag_name, asset.name
        )
    );
}

#[tokio::test]
async fn a_named_older_release_is_planned_even_when_the_running_version_is_up_to_date() {
    // The normal downgrade: v0.1.0 is the newest stable release, and the operator asks for v0.0.9.
    let server = MockServer::start().await;
    let release = |version: &str, notes: &str| {
        serde_json::json!({
            "tag_name": format!("v{version}"),
            "name": format!("spidair {version}"),
            "body": notes,
            "draft": false,
            "prerelease": false,
            "assets": [],
        })
    };
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/y0c0ms/spidair/releases"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            release("0.1.0", "the running version"),
            release("0.0.9", "an older release"),
        ])))
        .mount(&server)
        .await;
    let client = ReleaseClient::new(UpdateConfig::new(server.uri(), "y0c0ms/spidair", None)).unwrap();
    let current = Version::new(0, 1, 0);
    // Nothing newer is waiting, so the newest-release check says up to date...
    assert_eq!(
        check(&client, &current).await.unwrap(),
        Check::UpToDate {
            current: current.clone()
        }
    );
    // ...but the version `--to` named is the target, with its own notes.
    assert_eq!(
        check_version(&client, &current, &Version::new(0, 0, 9)).await.unwrap(),
        Check::Available {
            current: current.clone(),
            version: Version::new(0, 0, 9),
            notes: "an older release".to_owned(),
        }
    );
    // A version that is not a stable release is refused, and the error names it.
    let error = check_version(&client, &current, &Version::new(0, 0, 8))
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("there is no stable release v0.0.8"), "{error}");
}

#[tokio::test]
async fn a_manifest_body_of_exactly_the_cap_is_accepted_and_one_byte_more_is_refused() {
    // `MAX_MANIFEST_BYTES` (client.rs) is 64 KiB and the cap is "larger than", not "at least": a checksum manifest
    // that is exactly the cap is a valid manifest, one byte more is not read at all.
    const CAP: usize = 64 * 1024;
    let server = MockServer::start().await;
    let body = "a".repeat(CAP);
    Mock::given(method("GET"))
        .and(path("/sums"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;
    let body = "a".repeat(CAP + 1);
    Mock::given(method("GET"))
        .and(path("/too-big"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;
    let client = ReleaseClient::new(UpdateConfig::new(server.uri(), "y0c0ms/spidair", None)).unwrap();

    let body = client.sums(&format!("{}/sums", server.uri())).await.unwrap();
    assert_eq!(body.len(), CAP);
    let error = client
        .sums(&format!("{}/too-big", server.uri()))
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("larger than"), "{error}");
}

/// Writes 8 KiB chunks until the client hangs up: a chunked body that never ends.
async fn endless_chunks(socket: &mut tokio::net::TcpStream) {
    use std::time::Duration;
    use tokio::io::AsyncWriteExt as _;
    let chunk = "a".repeat(8 * 1024);
    let frame = format!("{:x}\r\n{chunk}\r\n", chunk.len());
    while socket.write_all(frame.as_bytes()).await.is_ok() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_chunked_body_is_refused_at_the_cap_while_it_is_read() {
    // A server that sends no `Content-Length` and never ends the body: reading it all (as `bytes()` does) would hold
    // an unbounded answer in memory, so the refusal must come from the cap while the body is read.
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let mut head = [0u8; 1024];
        let _ = socket.read(&mut head).await;
        if socket
            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
            .await
            .is_err()
        {
            return;
        }
        endless_chunks(&mut socket).await;
    });
    let base = format!("http://{addr}");
    let client = ReleaseClient::new(UpdateConfig::new(base.clone(), "y0c0ms/spidair", None)).unwrap();
    let started = Instant::now();
    let answer = tokio::time::timeout(Duration::from_secs(3), client.sums(&format!("{base}/sums"))).await;
    server.abort();
    let error = answer
        .expect("the client must stop at the cap, not wait for a body that never ends")
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("larger than"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(3));
}
