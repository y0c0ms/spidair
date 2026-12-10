//! The release client's response size limit (`src/client.rs`): a list of exactly the limit is read, one byte more is refused.

#![expect(clippy::unwrap_used, reason = "tests fail loudly")]

use spidair_update::{ReleaseClient, UpdateConfig};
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
