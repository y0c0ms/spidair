//! The release client's response size limits (`src/client.rs`): a list of exactly the limit is read, one byte more is
//! refused, and so is an archive that announces more than its limit.

#![expect(clippy::unwrap_used, reason = "tests fail loudly")]

use spidair_update::{ReleaseClient, UpdateConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The limit of the releases list. Must equal `MAX_LIST_BYTES` in `src/client.rs`.
const LIST_LIMIT: usize = 8 * 1024 * 1024;

const RELEASES_ROUTE: &str = "/api/v1/repos/y0c0ms/spidair/releases";

async fn serve(body: Vec<u8>) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(RELEASES_ROUTE))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
        .mount(&server)
        .await;
    server
}

fn client(server: &MockServer) -> ReleaseClient {
    ReleaseClient::new(UpdateConfig::new(server.uri(), "y0c0ms/spidair", None)).unwrap()
}

/// An empty JSON array padded with spaces to exactly `len` bytes.
fn padded_list(len: usize) -> Vec<u8> {
    let mut body = Vec::with_capacity(len);
    body.push(b'[');
    body.resize(len - 1, b' ');
    body.push(b']');
    body
}

#[tokio::test]
async fn a_list_of_exactly_the_limit_is_read() {
    let server = serve(padded_list(LIST_LIMIT)).await;
    let releases = client(&server).releases().await.unwrap();
    assert!(releases.is_empty());
}

#[tokio::test]
async fn a_list_one_byte_over_the_limit_is_refused() {
    let server = serve(padded_list(LIST_LIMIT + 1)).await;
    let err = client(&server).releases().await.unwrap_err().to_string();
    assert!(err.contains("larger than"), "{err}");
}

/// An archive that announces more than 96 MiB is refused on its `Content-Length`, before any of the body is read.
#[tokio::test]
async fn an_archive_over_the_limit_is_refused() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 4096];
        let _ = stream.read(&mut request).await.unwrap();
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            96 * 1024 * 1024 + 1
        );
        stream.write_all(head.as_bytes()).await.unwrap();
    });
    let client = ReleaseClient::new(UpdateConfig::new(base.as_str(), "y0c0ms/spidair", None)).unwrap();
    let error = client.asset(&format!("{base}/archive")).await.unwrap_err().to_string();
    server.await.unwrap();
    assert!(error.contains("larger than"), "{error}");
}

/// One connection: a JSON body of two bytes 200 ms apart, or silence when `silent`.
async fn answer(mut stream: tokio::net::TcpStream, silent: bool) {
    let mut request = [0; 4096];
    let _ = stream.read(&mut request).await;
    if silent {
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        return;
    }
    let head = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n";
    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    for byte in b"[]" {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        if stream.write_all(&[*byte]).await.is_err() {
            return;
        }
    }
}

/// Answers every connection on `listener` as [`answer`] does.
async fn serve_each(listener: std::sync::Arc<tokio::net::TcpListener>, silent: bool) {
    while let Ok((stream, _)) = listener.accept().await {
        tokio::spawn(answer(stream, silent));
    }
}

/// A link that keeps sending lasts as long as it takes: a small total deadline cuts a slow-but-steady download, while
/// a client with no total deadline (what the updater uses) reads it; a server that goes silent fails on the read
/// timeout.
#[tokio::test]
async fn a_slow_but_steady_download_is_not_cut_and_a_silent_server_fails() {
    let listener = std::sync::Arc::new(tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap());
    let base = format!("http://{}", listener.local_addr().unwrap());
    let steady = tokio::spawn(serve_each(std::sync::Arc::clone(&listener), false));
    let config = || UpdateConfig::new(base.clone(), "y0c0ms/spidair", None);
    // The whole request takes 400 ms: a 200 ms total deadline cuts it; with none and a 300 ms read timeout it is read.
    let cut = ReleaseClient::with_limits(
        config(),
        Some(std::time::Duration::from_millis(200)),
        std::time::Duration::from_millis(300),
    )
    .unwrap();
    assert!(cut.releases().await.is_err(), "a total deadline cuts it");
    let client = ReleaseClient::with_limits(config(), None, std::time::Duration::from_millis(300)).unwrap();
    assert!(client.releases().await.unwrap().is_empty());
    steady.abort();

    // A server that accepts and then sends nothing fails after the read timeout.
    let listener = std::sync::Arc::new(tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap());
    let base = format!("http://{}", listener.local_addr().unwrap());
    let silent = tokio::spawn(serve_each(std::sync::Arc::clone(&listener), true));
    let client = ReleaseClient::with_limits(
        UpdateConfig::new(base, "y0c0ms/spidair", None),
        None,
        std::time::Duration::from_millis(200),
    )
    .unwrap();
    assert!(client.releases().await.is_err(), "silence fails on the read timeout");
    silent.abort();
}
