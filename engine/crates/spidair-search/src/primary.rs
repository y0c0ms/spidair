//! The order of a web search's hits: the official and primary sources first, the known aggregators last, the rest in the
//! engine's order. Nothing is fetched, and no list of primary domains is kept. A hit is primary when the query names its
//! owner (the domain or docs site of the entity the query names, or the GitHub owner it names), when its domain is an
//! official one (`.gov`, `.edu`, `.int`, or their country forms such as `gov.uk`), or when it is a paper host. Only the
//! aggregators are a list (`AGGREGATORS`).

use reqwest::Url;

use crate::Hit;

/// Hosts that republish other sites' answers (question sites, course and tutorial farms). A hit on one of them is listed
/// after the others. Short on purpose: a host is added only with a comparison result that shows it.
const AGGREGATORS: &[&str] = &[
    "labex.io",
    "geeksforgeeks.org",
    "tutorialspoint.com",
    "javatpoint.com",
    "w3schools.com",
];

/// Hosts whose pages are the papers themselves.
const PAPER_HOSTS: &[&str] = &["arxiv.org", "doi.org"];

/// Query words that name no entity; they are not matched against a domain.
const COMMON_WORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "what",
    "which",
    "when",
    "where",
    "who",
    "how",
    "was",
    "were",
    "did",
    "does",
    "are",
    "from",
    "with",
    "that",
    "this",
    "into",
    "its",
    "their",
    "give",
    "answer",
    "command",
    "version",
    "release",
    "year",
    "author",
    "work",
    "origin",
    "quote",
    "introduced",
    "about",
    "than",
    "more",
];

/// The rank of a hit, lowest first: an aggregator, then an ordinary hit, then a primary source.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    Aggregator,
    Plain,
    Primary,
}

/// Puts `hits` in source order. The sort is stable, so the engine's order holds within each rank.
pub(crate) fn order(query: &str, hits: &mut [Hit]) {
    let words = query_words(query);
    hits.sort_by_key(|hit| std::cmp::Reverse(rank(&words, &hit.url)));
}

/// The words of `query` that can name an entity: at least three letters or digits, not a common word.
fn query_words(query: &str) -> Vec<String> {
    query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 3)
        .map(str::to_lowercase)
        .filter(|word| !COMMON_WORDS.contains(&word.as_str()))
        .collect()
}

fn rank(words: &[String], url: &str) -> Source {
    let Ok(url) = Url::parse(url) else {
        return Source::Plain;
    };
    let Some(host) = url.host_str() else {
        return Source::Plain;
    };
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if AGGREGATORS.iter().any(|domain| under(host, domain)) {
        Source::Aggregator
    } else if PAPER_HOSTS.iter().any(|domain| under(host, domain)) || official(host) || owns(words, host, &url) {
        Source::Primary
    } else {
        Source::Plain
    }
}

/// True when `host` is `domain` or a subdomain of it.
fn under(host: &str, domain: &str) -> bool {
    host == domain || host.strip_suffix(domain).is_some_and(|rest| rest.ends_with('.'))
}

/// True for a government or university domain: its last label is `int`, `gov` or `edu`, or its second-to-last label is
/// `gov` or `edu` (`gov.uk`, `edu.au`).
fn official(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    let last = labels[labels.len() - 1];
    let before_last = labels.len().checked_sub(2).map(|i| labels[i]);
    matches!(last, "gov" | "edu" | "int") || matches!(before_last, Some("gov" | "edu"))
}

/// True when the query names the host's owner: a label of the domain (or a part of a hyphenated label, `git-scm`) is a
/// query word, or on GitHub the owner of the repository is one. The TLD and `github.com` itself do not count.
fn owns(words: &[String], host: &str, url: &Url) -> bool {
    if host == "github.com" {
        return url
            .path_segments()
            .and_then(|mut segments| segments.next())
            .is_some_and(|owner| words.iter().any(|word| word.as_str() == owner.to_ascii_lowercase()));
    }
    let labels: Vec<&str> = host.split('.').collect();
    labels[..labels.len() - 1]
        .iter()
        .flat_map(|label| label.split('-'))
        .any(|part| words.iter().any(|word| word.as_str() == part))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(url: &str) -> Hit {
        Hit {
            title: url.to_owned(),
            url: url.to_owned(),
            snippet: String::new(),
            engine: "test".to_owned(),
            published: None,
        }
    }

    fn ordered(query: &str, urls: &[&str]) -> Vec<String> {
        let mut hits: Vec<Hit> = urls.iter().map(|url| hit(url)).collect();
        order(query, &mut hits);
        hits.into_iter().map(|hit| hit.url).collect()
    }

    /// Comparison Q16 (2026-12-14): the project's own docs were 2nd and 5th, a question site 1st.
    #[test]
    fn a_projects_own_docs_go_first_and_an_aggregator_last() {
        let got = ordered(
            "git switch command introduced in Git version release year",
            &[
                "https://labex.io/questions/when-was-git-switch-introduced-541882",
                "https://git-scm.com/docs/git-switch/2.23.0",
                "https://www.geeksforgeeks.org/git/how-to-switch-branch-in-git/",
                "https://runbook.academy/courses/git-cicd-gitops/lessons/git-cicd-gitops-xvi-01-the-git-2-23-command-split/",
                "https://git-scm.com/docs/git-switch",
            ],
        );
        assert_eq!(
            got,
            [
                "https://git-scm.com/docs/git-switch/2.23.0",
                "https://git-scm.com/docs/git-switch",
                "https://runbook.academy/courses/git-cicd-gitops/lessons/git-cicd-gitops-xvi-01-the-git-2-23-command-split/",
                "https://labex.io/questions/when-was-git-switch-introduced-541882",
                "https://www.geeksforgeeks.org/git/how-to-switch-branch-in-git/",
            ]
        );
    }

    /// Comparison Q12 (2026-12-14): no hit is on a primary domain, so the engine's order stays.
    #[test]
    fn a_result_set_without_a_primary_source_keeps_its_order() {
        let urls = [
            "https://lawsofsoftwareengineering.com/laws/premature-optimization/",
            "https://thinkpeakstudio.com/blog/quote-explained-premature-optimization-november-2026/",
            "https://www.iankduncan.com/notes/2026-06-10-premature-optimization",
            "https://ongo.blog/laws/knuth?lang=en",
        ];
        assert_eq!(
            ordered(
                "\"premature optimization is the root of all evil\" Knuth origin \"Structured Programming with go to Statements\" 1974",
                &urls,
            ),
            urls
        );
    }

    /// The paper itself (a DOI) goes first for the same query when the engine returns it.
    #[test]
    fn a_paper_host_goes_first_for_a_quote_query() {
        let got = ordered(
            "premature optimization root of all evil Knuth origin",
            &[
                "https://ongo.blog/laws/knuth?lang=en",
                "https://doi.org/10.1145/356635.356640",
            ],
        );
        assert_eq!(
            got,
            [
                "https://doi.org/10.1145/356635.356640",
                "https://ongo.blog/laws/knuth?lang=en"
            ]
        );
    }

    #[test]
    fn an_official_domain_is_primary_and_a_host_name_alone_is_not_on_github() {
        let got = ordered(
            "eurostat inflation figures",
            &[
                "https://example.com/inflation",
                "https://www.statistik.gov.uk/inflation",
                "https://github.com/someone/eurostat-tools",
                "https://github.com/eurostat/tools",
            ],
        );
        assert_eq!(
            got,
            [
                "https://www.statistik.gov.uk/inflation",
                "https://github.com/eurostat/tools",
                "https://example.com/inflation",
                "https://github.com/someone/eurostat-tools",
            ]
        );
    }
}
