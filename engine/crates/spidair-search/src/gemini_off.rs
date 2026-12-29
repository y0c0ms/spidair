//! Stand-in for the Gemini pool in a build without the `gemini` feature. Every question fails with a note that names the
//! feature, so `answer` and `repos` fall back to web search the same way they do when the browser is missing.

use std::future::Future;

use spidair_types::CancelToken;

use crate::{SearchConfig, SearchError, Source};

/// Why every question fails in this build.
const NOTE: &str = "built without the gemini feature (build spidair with --features gemini)";

/// An answer. Only the `gemini` feature builds one.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Answer {
    /// Answer text (markdown).
    pub text: String,
    /// The pages the answer was grounded in; empty when the answer cited none.
    pub sources: Vec<Source>,
    /// Seconds the answer took.
    pub secs: f64,
    /// True when it came from the answer cache.
    pub cached: bool,
}

/// The Gemini pool of a build without the `gemini` feature: it starts nothing and always fails.
#[derive(Debug)]
pub(crate) struct GeminiPool {
    note: &'static str,
}

impl GeminiPool {
    /// A pool for `cfg`; without the feature it ignores the settings.
    pub(crate) fn new(_cfg: &SearchConfig) -> Self {
        Self { note: NOTE }
    }

    /// A build without the feature can never ask Gemini.
    #[expect(clippy::unused_self, reason = "same call shape as the gemini feature pool")]
    pub(crate) fn available(&self) -> bool {
        false
    }

    /// Always fails with [`NOTE`]: this build has no browser.
    pub(crate) fn ask(
        &self,
        _question: &str,
        _cancel: &CancelToken,
    ) -> impl Future<Output = Result<Answer, SearchError>> {
        std::future::ready(Err(SearchError::Unavailable(self.note.into())))
    }
}
