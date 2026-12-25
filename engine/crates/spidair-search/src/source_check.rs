//! `source_check`: whether the pages a claim cites say it, and the passage each one says it in.
//!
//! It is a lexical check. Each page is fetched (readable markdown, the same path as `fetch_content`); the passage that
//! shares the most of the claim's words is the quote, and the claim's numbers must appear in it for `supported`. A page
//! that shares some words is `unclear`: the quote is what the reader judges. It cannot tell a contradiction, so
//! `contradicted` is never returned: the agent reads the quote for that.

use std::fmt::Write as _;
use std::sync::Arc;

use serde_json::{Value, json};
use spidair_types::{BoxFuture, CancelToken, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use crate::fetch::{self, Page};
use crate::tool_common::{def, error, parse_args};
use crate::{Cidr, SearchError};

const NAME: &str = "source_check";
/// The most pages one check reads.
const MAX_URLS: usize = 5;
/// The longest quote shown, in chars.
const QUOTE_CHARS: usize = 500;
/// A passage has to be at least this long to be a quote (shorter fragments are headings and labels).
const MIN_PASSAGE_CHARS: usize = 20;
/// The percentage of the claim's words a passage must hold to be `supported` (with the claim's numbers).
const SUPPORTED_PERCENT: usize = 75;
/// The percentage of the claim's words a passage must hold to be `unclear` rather than no evidence.
const UNCLEAR_PERCENT: usize = 40;
/// Words that carry no meaning for a match.
const STOP_WORDS: [&str; 25] = [
    "the", "and", "for", "with", "that", "this", "from", "are", "was", "were", "has", "have", "had", "its", "not",
    "but", "which", "their", "into", "over", "than", "also", "they", "will", "been",
];

/// What the passage says about the claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    Supported,
    Unclear,
    MissingEvidence,
}

impl Verdict {
    fn as_str(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Unclear => "unclear",
            Self::MissingEvidence => "missing-evidence",
        }
    }
}

/// The best passage of one page for a claim.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Match {
    pub verdict: Verdict,
    /// The passage (the whole of it, cut at [`QUOTE_CHARS`] by the caller); empty when no passage shares a word.
    pub quote: String,
}

/// The words of `text` that matter for a match: lowercase, at least three characters or a digit (so `3` and `13` of
/// `3.13` count), no stop word, each once.
fn terms(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        let word = word.to_lowercase();
        let meaningful = word.chars().count() >= 3 || word.chars().any(|c| c.is_ascii_digit());
        if meaningful && !STOP_WORDS.contains(&word.as_str()) && !out.contains(&word) {
            out.push(word);
        }
    }
    out
}

/// The words with a digit in them: a claim's numbers and dates, which a passage must repeat.
fn numbers(terms: &[String]) -> Vec<&String> {
    terms.iter().filter(|t| t.chars().any(|c| c.is_ascii_digit())).collect()
}

/// The passages of `text`: its lines, each split into sentences.
fn passages(text: &str) -> Vec<&str> {
    text.lines()
        .flat_map(|line| line.split(". "))
        .map(str::trim)
        .filter(|p| p.chars().count() >= MIN_PASSAGE_CHARS)
        .collect()
}

/// The verdict for `claim` on a page whose text is `text`, with the passage that gave it.
pub(crate) fn check(claim: &str, text: &str) -> Match {
    let words = terms(claim);
    if words.is_empty() {
        return Match {
            verdict: Verdict::MissingEvidence,
            quote: String::new(),
        };
    }
    let wanted_numbers = numbers(&words);
    let mut best: Option<(usize, bool, &str)> = None;
    for passage in passages(text) {
        let held = terms(passage);
        let shared = words.iter().filter(|w| held.contains(w)).count();
        let numbers_held = wanted_numbers.iter().all(|n| held.contains(n));
        // The best passage: the most words shared, then the one holding the claim's numbers.
        if best.is_none_or(|(s, n, _)| shared > s || (shared == s && numbers_held && !n)) {
            best = Some((shared, numbers_held, passage));
        }
    }
    // Shares as percentages of the claim's words, in integers: `shared * 100 >= words * percent`.
    let percent = |shared: usize| shared * 100 / words.len();
    match best {
        Some((shared, numbers_held, quote)) if percent(shared) >= SUPPORTED_PERCENT && numbers_held => Match {
            verdict: Verdict::Supported,
            quote: quote.to_owned(),
        },
        Some((shared, _, quote)) if percent(shared) >= UNCLEAR_PERCENT => Match {
            verdict: Verdict::Unclear,
            quote: quote.to_owned(),
        },
        _ => Match {
            verdict: Verdict::MissingEvidence,
            quote: String::new(),
        },
    }
}

/// A short stable fingerprint of a page's text (FNV-1a, 64 bits), so a later check can say it read the same page.
fn content_hash(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

/// One page's result: the URL, the verdict, its quote, and what was read (or why it could not be read).
struct Checked {
    url: String,
    title: String,
    verdict: Verdict,
    quote: String,
    hash: String,
    /// Why the page could not be read, when it could not.
    failed: Option<String>,
}

impl Checked {
    fn failed(url: &str, e: &SearchError) -> Self {
        Self {
            url: url.to_owned(),
            title: String::new(),
            verdict: Verdict::MissingEvidence,
            quote: String::new(),
            hash: String::new(),
            failed: Some(e.to_string()),
        }
    }

    fn read(claim: &str, page: &Page) -> Self {
        let found = check(claim, &page.text);
        Self {
            url: page.url.clone(),
            title: page.title.clone(),
            verdict: found.verdict,
            quote: found.quote.chars().take(QUOTE_CHARS).collect(),
            hash: content_hash(&page.text),
            failed: None,
        }
    }
}

/// `source_check`: the shared fetch client (built with the SSRF guard) and its allowed ranges.
pub(crate) struct SourceCheck {
    client: Result<reqwest::Client, String>,
    ssrf_allow: Vec<Cidr>,
}

impl SourceCheck {
    pub(crate) fn new(client: Result<reqwest::Client, String>, ssrf_allow: Vec<Cidr>) -> Self {
        Self { client, ssrf_allow }
    }

    async fn run(&self, args: Value, cancel: CancelToken) -> spidair_types::Result<ToolOutcome> {
        let args: CheckArgs = match parse_args(NAME, args) {
            Ok(args) => args,
            Err(out) => return Ok(ToolOutcome::Done(out)),
        };
        if let Err(problem) = args.check() {
            return Ok(ToolOutcome::Done(error(NAME, problem)));
        }
        let client = match &self.client {
            Ok(client) => client,
            Err(e) => return Ok(ToolOutcome::Done(error(NAME, format!("http client: {e}")))),
        };
        let claim = args.claim.as_str();
        let fetches = args.urls.iter().map(|url| async move {
            match fetch::fetch_page(client, &self.ssrf_allow, url, fetch::Mode::Readable).await {
                Ok(page) => Checked::read(claim, &page),
                Err(e) => Checked::failed(url, &e),
            }
        });
        let results = tokio::select! {
            () = cancel.cancelled() => return Ok(ToolOutcome::Done(ToolOutput::error(format!("{NAME} cancelled")))),
            results = futures::future::join_all(fetches) => results,
        };
        Ok(ToolOutcome::Done(output(&args.claim, &results)))
    }
}

#[derive(Debug, serde::Deserialize)]
struct CheckArgs {
    claim: String,
    urls: Vec<String>,
}

impl CheckArgs {
    fn check(&self) -> Result<(), String> {
        if self.claim.trim().is_empty() {
            return Err("claim is empty".to_owned());
        }
        if !(1..=MAX_URLS).contains(&self.urls.len()) {
            return Err(format!("urls takes 1 to {MAX_URLS} URLs, not {}", self.urls.len()));
        }
        Ok(())
    }
}

/// The report: one entry per page with its verdict, the quote with its URL, and the content hash.
fn output(claim: &str, results: &[Checked]) -> ToolOutput {
    let mut text = format!("Source check for: {claim}\n");
    for (i, r) in results.iter().enumerate() {
        let _ = write!(text, "\n{}. {} - {}\n", i + 1, r.verdict.as_str(), r.url);
        if let Some(reason) = &r.failed {
            let _ = writeln!(text, "   not read: {reason}");
            continue;
        }
        let _ = writeln!(text, "   title: {}", r.title);
        if r.quote.is_empty() {
            let _ = writeln!(text, "   quote: none (no passage shares the claim's words)");
        } else {
            let _ = writeln!(text, "   quote: \"{}\"", r.quote);
        }
        let _ = writeln!(text, "   content: fnv1a {}", r.hash);
    }
    let details: Vec<Value> = results
        .iter()
        .map(|r| {
            json!({
                "url": r.url, "title": r.title, "verdict": r.verdict.as_str(), "quote": r.quote,
                "contentHash": r.hash, "failed": r.failed,
            })
        })
        .collect();
    ToolOutput::text(text.trim_end().to_owned()).with_details(json!({"claim": claim, "checks": details}))
}

impl Tool for SourceCheck {
    fn definition(&self) -> ToolDef {
        def(
            NAME,
            "Check a claim against the pages that cite it. Give the claim and 1 to 5 source URLs: each page is fetched and \
             the passage that shares the claim's words is quoted, with its URL. verdict supported: a passage holds most of \
             the claim's words and its numbers. unclear: a passage shares some words; read the quote. missing-evidence: no \
             passage shares them, or the page could not be read. The check does not judge direction, so it never says a \
             source contradicts the claim: read the quote for that.",
            json!({
                "type": "object",
                "properties": {
                    "claim": {"type": "string", "description": "The claim, as the answer states it."},
                    "urls": {
                        "type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": MAX_URLS,
                        "description": "1 to 5 http or https URLs of the pages that cite the claim."
                    }
                },
                "required": ["claim", "urls"],
                "additionalProperties": false
            }),
        )
    }

    fn execute(
        &self,
        _call_id: String,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'_, spidair_types::Result<ToolOutcome>> {
        Box::pin(self.run(args, ctx.cancel))
    }
}

/// The shared handle the tool set is built from.
pub(crate) fn tool(client: Result<reqwest::Client, String>, ssrf_allow: Vec<Cidr>) -> Arc<dyn Tool> {
    Arc::new(SourceCheck::new(client, ssrf_allow))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    const CLAIM: &str = "Python 3.13 removes the deprecated cgi module";

    #[test]
    fn a_passage_with_the_claims_words_and_numbers_is_supported() {
        let text =
            "Intro.\nPython 3.13 removes the deprecated cgi module, as announced in PEP 594. Other news follows here.";
        let found = check(CLAIM, text);
        assert_eq!(found.verdict, Verdict::Supported);
        assert!(
            found.quote.starts_with("Python 3.13 removes the deprecated cgi module"),
            "{}",
            found.quote
        );
    }

    #[test]
    fn a_passage_missing_the_claims_number_is_unclear_not_supported() {
        let text = "Python removes the deprecated cgi module in the newest release of the language.";
        let found = check(CLAIM, text);
        assert_eq!(found.verdict, Verdict::Unclear);
        assert!(found.quote.contains("cgi module"));
    }

    #[test]
    fn a_page_sharing_no_words_is_missing_evidence_without_a_quote() {
        let found = check(
            CLAIM,
            "Recipes for sourdough bread and a note about the weather in Lisbon today.",
        );
        assert_eq!(
            found,
            Match {
                verdict: Verdict::MissingEvidence,
                quote: String::new()
            }
        );
    }

    #[test]
    fn a_claim_of_stop_words_has_nothing_to_check() {
        assert_eq!(
            check("the and for", "the and for the and for everything").verdict,
            Verdict::MissingEvidence
        );
    }

    #[test]
    fn the_best_passage_is_the_one_sharing_most_words() {
        let text = "The cgi module was discussed in a mailing list thread last year.\n\
                    Python 3.13 removes the deprecated cgi module from the standard library.";
        let found = check(CLAIM, text);
        assert_eq!(found.verdict, Verdict::Supported);
        assert!(found.quote.contains("3.13"), "{}", found.quote);
    }

    #[test]
    fn content_hash_is_stable_and_tells_pages_apart() {
        assert_eq!(content_hash("a"), content_hash("a"));
        assert_ne!(content_hash("a"), content_hash("b"));
        assert_eq!(content_hash("a").len(), 16);
    }

    #[test]
    fn arguments_need_a_claim_and_one_to_five_urls() {
        let args = |claim: &str, urls: usize| CheckArgs {
            claim: claim.to_owned(),
            urls: (0..urls).map(|i| format!("https://a.test/{i}")).collect(),
        };
        assert!(args(CLAIM, 1).check().is_ok());
        assert!(args(" ", 1).check().unwrap_err().contains("claim is empty"));
        assert!(args(CLAIM, 0).check().unwrap_err().contains("1 to 5"));
        assert!(args(CLAIM, 6).check().unwrap_err().contains("1 to 5"));
    }

    #[tokio::test]
    async fn a_fetched_page_is_checked_and_an_unreadable_one_is_named() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/release"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                "<html><body><article><p>Python 3.13 removes the deprecated cgi module, as announced in PEP 594.</p></article></body></html>",
                "text/html",
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/gone"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let allow = vec![Cidr::from_str("127.0.0.1/32").unwrap()];
        let tool = SourceCheck::new(
            Ok(crate::ssrf::guarded_client(&allow, |builder| builder).unwrap()),
            allow,
        );
        let args =
            json!({"claim": CLAIM, "urls": [format!("{}/release", server.uri()), format!("{}/gone", server.uri())]});
        let ToolOutcome::Done(out) = tool.run(args, CancelToken::new()).await.unwrap() else {
            panic!("source_check answers at once");
        };
        let text = spidair_types::blocks_text(&out.content);
        assert!(text.contains("1. supported - "), "{text}");
        assert!(
            text.contains("quote: \"Python 3.13 removes the deprecated cgi module"),
            "{text}"
        );
        assert!(text.contains("2. missing-evidence - "), "{text}");
        assert!(text.contains("not read: "), "{text}");
    }
}
