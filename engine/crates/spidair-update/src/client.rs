//! Reading the release list and downloading artifacts over HTTP(S).
//!
//! The token, when one is configured, goes in the `Authorization` header only: never in a URL, an error or a log
//! line. Answers are size-capped, so a misbehaving server cannot make the updater hold an unbounded body.

use std::time::Duration;

use crate::RUNNING_VERSION;
use crate::config::UpdateConfig;
use crate::error::{Result, UpdateError};
use crate::release::{MAX_ASSET_BYTES, Release};

/// The largest release listing accepted (~50 releases of notes and asset lists).
const MAX_LIST_BYTES: u64 = 8 * 1024 * 1024;

/// The largest checksum manifest and signature accepted.
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

/// Talks to the release server.
#[derive(Debug, Clone)]
pub struct ReleaseClient {
    http: reqwest::Client,
    config: UpdateConfig,
}

impl ReleaseClient {
    /// A client for `config`.
    pub fn new(config: UpdateConfig) -> Result<Self> {
        let http = spidair_http::build_client(|builder| {
            builder
                .user_agent(format!("spidair/{RUNNING_VERSION}"))
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_mins(2))
        })
        .map_err(|e| UpdateError::Network(e.to_string()))?;
        Ok(Self { http, config })
    }

    /// The source this client reads.
    pub fn config(&self) -> &UpdateConfig {
        &self.config
    }

    /// Every release of the repository (newest first, as the API lists them).
    ///
    /// A 404 is turned into the likely reason: the repository is private, so both the API and the assets need a token
    /// (`update.token` in settings, or `SPIDAIR_UPDATE_TOKEN`).
    pub async fn releases(&self) -> Result<Vec<Release>> {
        let url = self.config.releases_url();
        let body = match self.get(&url, MAX_LIST_BYTES).await {
            Ok(body) => body,
            Err(UpdateError::Http { status: 404, .. }) => {
                return Err(UpdateError::Refused(format!(
                    "{url}: no releases API there (is {}, private? set update.token in settings.json or {})",
                    self.config.repo(),
                    crate::TOKEN_VAR
                )));
            }
            Err(error) => return Err(error),
        };
        serde_json::from_slice(&body).map_err(|e| UpdateError::Network(format!("release list: {e}")))
    }

    /// The checksum manifest of a release.
    pub async fn sums(&self, url: &str) -> Result<Vec<u8>> {
        self.get(url, MAX_MANIFEST_BYTES).await
    }

    /// The signature over the checksum manifest.
    pub async fn sums_signature(&self, url: &str) -> Result<String> {
        let body = self.get(url, MAX_MANIFEST_BYTES).await?;
        String::from_utf8(body).map_err(|_| UpdateError::Verify("the signature file is not text".to_owned()))
    }

    /// The engine archive (capped at [`MAX_ASSET_BYTES`]).
    pub async fn asset(&self, url: &str) -> Result<Vec<u8>> {
        self.get(url, MAX_ASSET_BYTES).await
    }

    async fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>> {
        let mut request = self.http.get(url);
        if let Some(token) = self.config.token() {
            request = request.header(reqwest::header::AUTHORIZATION, format!("token {token}"));
        }
        let response = request
            .send()
            .await
            .map_err(|e| UpdateError::Network(format!("{url}: {e}")))?;
        let status = response.status();
        if !status.is_success() {
            return Err(UpdateError::Http {
                status: status.as_u16(),
                url: url.to_owned(),
            });
        }
        if response.content_length().is_some_and(|length| length > limit) {
            return Err(UpdateError::Refused(format!("{url}: larger than {limit} bytes")));
        }
        // Read chunk by chunk and stop at the cap: a body without a length (chunked) was read whole before the check,
        // so a server that never ended it kept the updater reading and growing (found by a test, 2026-12-09).
        let mut response = response;
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| UpdateError::Network(format!("{url}: {e}")))?
        {
            if (body.len() + chunk.len()) as u64 > limit {
                return Err(UpdateError::Refused(format!("{url}: larger than {limit} bytes")));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The caps are what the release sizes allow and what a misbehaving server must not exceed.
    #[test]
    fn the_size_caps_are_the_documented_ones() {
        assert_eq!(MAX_LIST_BYTES, 8 * 1024 * 1024);
        assert_eq!(MAX_MANIFEST_BYTES, 64 * 1024);
        assert_eq!(MAX_ASSET_BYTES, 96 * 1024 * 1024);
    }
}
