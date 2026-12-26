//! `source_check`: whether the pages a claim cites say it, and the passage each one says it in.
//!
//! It is a lexical check. Each page is fetched (readable markdown, the same path as `fetch_content`); the passage that
//! shares the most of the claim's words is the quote, and the claim's numbers must appear in it for `supported`. A page
//! that shares some words is `unclear`: the quote is what the reader judges. It cannot tell a contradiction, so
//! `contradicted` is never returned: the agent reads the quote for that.

use std::collections::HashSet;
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
/// The longest passage judged, in chars (the same as the quote, so the judged text is shown).
const PASSAGE_CHARS: usize = QUOTE_CHARS;
/// Chars a following chunk repeats from the one before it, so a phrase across a cut is still in one passage.
const PASSAGE_OVERLAP: usize = 100;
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

/// The words of `text`, with a decimal or thousands separator kept inside a number (`2.5`, `3.13`, `10,000`).
fn tokens(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_alphanumeric() {
            i += 1;
            continue;
        }
        let mut token = String::new();
        while i < chars.len() {
            let c = chars[i];
            if c.is_alphanumeric() {
                token.extend(c.to_lowercase());
                i += 1;
            } else if matches!(c, '.' | ',')
                && i + 1 < chars.len()
                && chars[i - 1].is_ascii_digit()
                && chars[i + 1].is_ascii_digit()
            {
                token.push(c);
                i += 1;
            } else {
                break;
            }
        }
        if is_grouped(&token) {
            token.retain(|c| c != ',');
        }
        out.push(token);
    }
    out
}

/// True for a number with thousands separators (`10,000`); a decimal comma (`2,5`) is kept, so it is not read as 25.
fn is_grouped(token: &str) -> bool {
    let mut groups = token.split(',');
    let digits = |g: &str| g.chars().all(|c| c.is_ascii_digit());
    let first = groups.next().unwrap_or_default();
    let mut rest = groups.peekable();
    first.len() <= 3 && digits(first) && rest.peek().is_some() && rest.all(|g| g.len() == 3 && digits(g))
}

/// The words of `text` that matter for a match: lowercase, at least three characters or a digit (so `3` and `13` of
/// `3.13` count), no stop word, each once.
fn terms(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for word in tokens(text) {
        let meaningful = word.chars().count() >= 3 || word.chars().any(|c| c.is_ascii_digit());
        if meaningful && !STOP_WORDS.contains(&word.as_str()) && seen.insert(word.clone()) {
            out.push(word);
        }
    }
    out
}

/// The words with a digit in them: a claim's numbers and dates, which a passage must repeat.
fn numbers(terms: &[String]) -> Vec<&String> {
    terms.iter().filter(|t| t.chars().any(|c| c.is_ascii_digit())).collect()
}

/// The sentences of one line, split at `.`, `?`, `!` and `。`.
fn sentences(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = line.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let end = match c {
            '?' | '!' | '。' => i + c.len_utf8(),
            '.' if chars.peek().is_none_or(|(_, next)| next.is_whitespace()) => i + 1,
            _ => continue,
        };
        out.push(&line[start..end]);
        start = end;
    }
    if start < line.len() {
        out.push(&line[start..]);
    }
    out
}

/// A passage longer than [`PASSAGE_CHARS`] is cut into chunks of that length, each repeating [`PASSAGE_OVERLAP`]
/// chars of the one before it.
fn chunks(sentence: &str) -> Vec<String> {
    let chars: Vec<char> = sentence.chars().collect();
    if chars.len() <= PASSAGE_CHARS {
        return vec![sentence.to_owned()];
    }
    let mut out = Vec::new();
    let mut start = 0;
    loop {
        let mut end = (start + PASSAGE_CHARS).min(chars.len());
        if end < chars.len() {
            // Cut at a space: half of `13.5` would read as another number. Text without spaces is cut anywhere.
            end = (start + PASSAGE_CHARS - PASSAGE_OVERLAP..end)
                .rev()
                .find(|&i| chars[i].is_whitespace())
                .unwrap_or(end);
        }
        out.push(chars[start..end].iter().collect());
        if end == chars.len() {
            break;
        }
        let overlap = end - PASSAGE_OVERLAP;
        start = (overlap..end).find(|&i| chars[i].is_whitespace()).unwrap_or(overlap);
    }
    out
}

/// The passages of `text`: its lines, each split into sentences, and long sentences into overlapping chunks.
fn passages(text: &str) -> Vec<String> {
    text.lines()
        .flat_map(sentences)
        .flat_map(chunks)
        .map(|chunk| chunk.trim().to_owned())
        .filter(|passage| passage.chars().count() >= MIN_PASSAGE_CHARS)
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
    let mut best: Option<(usize, bool, String)> = None;
    for passage in passages(text) {
        let held: HashSet<String> = terms(&passage).into_iter().collect();
        let shared = words.iter().filter(|w| held.contains(*w)).count();
        let numbers_held = wanted_numbers.iter().all(|n| held.contains(*n));
        // The best passage: the most words shared, then the one holding the claim's numbers.
        if best
            .as_ref()
            .is_none_or(|(s, n, _)| shared > *s || (shared == *s && numbers_held && !*n))
        {
            best = Some((shared, numbers_held, passage));
        }
    }
    // Shares as percentages of the claim's words, in integers: `shared * 100 >= words * percent`.
    let percent = |shared: usize| shared * 100 / words.len();
    match best {
        Some((shared, numbers_held, quote)) if percent(shared) >= SUPPORTED_PERCENT && numbers_held => Match {
            verdict: Verdict::Supported,
            quote,
        },
        Some((shared, _, quote)) if percent(shared) >= UNCLEAR_PERCENT => Match {
            verdict: Verdict::Unclear,
            quote,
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
                Ok(page) => {
                    let claim = claim.to_owned();
                    let url = url.clone();
                    match tokio::task::spawn_blocking(move || Checked::read(&claim, &page)).await {
                        Ok(checked) => checked,
                        Err(_) => Checked::failed(&url, &SearchError::Unavailable("check stopped".into())),
                    }
                }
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
                    Python 3.13 removes the deprecated cgi module from the standard library.\n\
                    A later note on the cgi module says nothing else.";
        let found = check(CLAIM, text);
        assert_eq!(found.verdict, Verdict::Supported);
        assert_eq!(
            found.quote,
            "Python 3.13 removes the deprecated cgi module from the standard library."
        );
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
        assert!(args(CLAIM, 5).check().is_ok());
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
    #[test]
    fn a_number_is_matched_as_a_whole_token_not_as_its_digits() {
        let found = check(
            "Inflation was 2.5 percent in October 2026",
            "Inflation was 5.2 percent in October 2026, the office said.",
        );
        assert_eq!(found.verdict, Verdict::Unclear, "{found:?}");
        let found = check(
            "Python 3.13 removes the cgi module",
            "Python 13.3 removes the cgi module.",
        );
        assert_eq!(found.verdict, Verdict::Unclear, "{found:?}");
        let found = check(
            "The budget was 10,000 dollars in 2026",
            "The budget was 10000 dollars in 2026.",
        );
        assert_eq!(found.verdict, Verdict::Supported, "{found:?}");
    }

    #[test]
    fn a_decimal_comma_is_not_a_thousands_separator() {
        let found = check(
            "Inflation was 25 percent in October 2026",
            "Inflation was 2,5 percent in October 2026, the office said.",
        );
        assert_eq!(found.verdict, Verdict::Unclear, "{found:?}");
    }

    #[test]
    fn a_chunk_never_holds_part_of_a_number() {
        // The number sits across each place a chunk could start or end.
        for pad in 300..520 {
            let text = format!("{}13579 {}", "a ".repeat(pad), "b ".repeat(300));
            for passage in passages(&text) {
                let part = terms(&passage)
                    .into_iter()
                    .find(|t| t.chars().any(|c| c.is_ascii_digit()) && t != "13579");
                assert_eq!(part, None, "pad {pad}: {passage}");
            }
        }
    }

    #[test]
    fn a_long_line_is_chunked_so_the_quote_holds_the_matched_words() {
        let filler = "x ".repeat(1600);
        let text = format!("Python 3.13 was mentioned at the start.{filler}removes the cgi module at the end.");
        let found = check("Python 3.13 removes the cgi module", &text);
        assert_ne!(
            found.verdict,
            Verdict::Supported,
            "the matched words are in different chunks"
        );
        let found = check("cgi module at the end", &text);
        assert_eq!(found.verdict, Verdict::Supported);
        assert!(found.quote.contains("cgi module at the end"), "{}", found.quote);
        for passage in passages(&"a".repeat(1200)) {
            assert!(passage.chars().count() <= PASSAGE_CHARS);
        }
    }

    #[test]
    fn a_huge_line_of_different_words_ends_quickly() {
        let line: String = (0..200_000).map(|i| format!("w{i}")).collect::<Vec<_>>().join(" ");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(check("nothing here matches", &line).verdict);
        });
        let verdict = rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("checking a 200,000 word line did not end in time");
        assert_eq!(verdict, Verdict::MissingEvidence);
    }

    #[test]
    fn a_separator_stays_in_a_word_only_between_two_digits() {
        for (text, want) in [
            ("Python 3.13", &["python", "3.13"][..]),
            ("v.5 or 5.x", &["v", "5", "or", "5", "x"]),
            ("pay 10,000 now", &["pay", "10000", "now"]),
            ("2,5 and 7.", &["2,5", "and", "7"]),
        ] {
            assert_eq!(tokens(text), want, "{text}");
        }
    }

    #[test]
    fn a_line_is_split_after_its_sentence_marks() {
        for (line, want) in [
            (
                "One here. Two? Three! Four。Five. In 3.13 too.",
                &["One here.", " Two?", " Three!", " Four。", "Five.", " In 3.13 too."][..],
            ),
            ("No mark at all", &["No mark at all"]),
            ("Ends. Then a tail", &["Ends.", " Then a tail"]),
        ] {
            assert_eq!(sentences(line), want, "{line}");
        }
    }

    #[test]
    fn a_long_sentence_is_cut_at_a_space_near_the_limit_with_an_overlap() {
        let x = |n: usize| "x".repeat(n);
        for (sentence, want) in [
            // No space: cut at 500, each next chunk repeats 100.
            (x(1000), vec![x(500), x(500), x(200)]),
            // A space far before the limit is not a place to cut.
            (
                format!("{} {}", x(10), x(592)),
                vec![format!("{} {}", x(10), x(489)), x(203)],
            ),
            // The last chunk is kept whole, also with a space in its last 100 characters.
            (
                format!("{} {}", x(850), x(39)),
                vec![x(500), format!("{} {}", x(450), x(39))],
            ),
        ] {
            assert_eq!(chunks(&sentence), want, "{} chars", sentence.len());
        }
    }

    #[test]
    fn of_two_passages_the_one_sharing_more_words_wins_then_the_one_with_the_numbers() {
        const BARE: &str = "The cgi module was removed, they say.";
        const BARE_TOO: &str = "Again: the cgi module was removed.";
        const NUMBERED: &str = "The cgi module in 3.13, they say.";
        const NUMBERED_TOO: &str = "Again: the cgi module in 3.13.";
        const FEWER: &str = "The module in 3.13 is another one.";
        for (first, second, want) in [
            (BARE, NUMBERED, NUMBERED),
            (NUMBERED, BARE, NUMBERED),
            (NUMBERED, NUMBERED_TOO, NUMBERED),
            (BARE, BARE_TOO, BARE),
            (BARE, FEWER, BARE),
        ] {
            let found = check("cgi module removed 3.13", &format!("{first}\n{second}"));
            assert_eq!(found.quote, want, "{first} / {second}");
        }
    }
}
