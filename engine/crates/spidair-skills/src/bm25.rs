//! BM25 over a skill's name (weight 3), triggers (2) and description (1), as in the Node `match.ts`.
//! The score is absolute, so the threshold is a BM25 score.

use std::collections::{HashMap, HashSet};

const K1: f64 = 1.2;
const B: f64 = 0.75;
const NAME_WEIGHT: f64 = 3.0;
const TRIGGER_WEIGHT: f64 = 2.0;
const DESCRIPTION_WEIGHT: f64 = 1.0;
/// Top scores below this are no match.
pub(crate) const THRESHOLD: f64 = 8.0;
const STOP: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "can", "do", "for", "from", "how", "in", "is", "it", "of", "on",
    "or", "the", "this", "to", "use", "when", "with", "you", "your", "via", "i", "me", "my", "we", "our", "its",
    "that", "these", "those", "not", "no", "so", "if", "then", "than", "just", "please", "into", "over", "about",
    "which", "what", "should", "could", "would", "need", "want", "new",
];

/// The searchable fields of one skill.
pub(crate) struct Doc<'a> {
    pub(crate) name: &'a str,
    pub(crate) description: &'a str,
    pub(crate) triggers: &'a [String],
}

struct Entry {
    term_weights: HashMap<String, f64>,
    len: f64,
}

/// An index over the docs, in the order given. Postings map a term to (doc index, weight sum).
pub(crate) struct Index {
    entries: Vec<Entry>,
    postings: HashMap<String, Vec<(usize, f64)>>,
    avg: f64,
}

/// Lowercase alphanumeric runs, minus stopwords and one-letter tokens, with a naive plural strip.
/// A count as f64. Counts here are far below 2^32 (skills, terms per skill).
fn as_f64(n: usize) -> f64 {
    f64::from(u32::try_from(n).unwrap_or(u32::MAX))
}

pub(crate) fn tokenize(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|raw| raw.len() >= 2 && !STOP.contains(raw))
        .map(|raw| {
            if raw.len() > 3 && raw.ends_with('s') && !raw.ends_with("ss") {
                raw[..raw.len() - 1].to_string()
            } else {
                raw.to_string()
            }
        })
        .collect()
}

pub(crate) fn build(docs: &[Doc<'_>]) -> Index {
    let entries: Vec<Entry> = docs
        .iter()
        .map(|doc| {
            let mut term_weights = HashMap::new();
            let mut len = 0.0;
            let fields = [
                (doc.name.to_string(), NAME_WEIGHT),
                (doc.triggers.join(" "), TRIGGER_WEIGHT),
                (doc.description.to_string(), DESCRIPTION_WEIGHT),
            ];
            for (text, weight) in fields {
                for term in tokenize(&text) {
                    *term_weights.entry(term).or_insert(0.0) += weight;
                    len += weight;
                }
            }
            Entry { term_weights, len }
        })
        .collect();
    let total: f64 = entries.iter().map(|e| e.len).sum();
    let avg = total / as_f64(entries.len().max(1));
    let mut postings: HashMap<String, Vec<(usize, f64)>> = HashMap::new();
    for (i, entry) in entries.iter().enumerate() {
        for (term, weight) in &entry.term_weights {
            postings.entry(term.clone()).or_default().push((i, *weight));
        }
    }
    Index { entries, postings, avg }
}

/// The docs with a positive score for the query, best first (ties keep the input order).
pub(crate) fn search(index: &Index, query: &str) -> Vec<(usize, f64)> {
    let mut scores = vec![0.0; index.entries.len()];
    let terms: HashSet<String> = tokenize(query).into_iter().collect();
    let n = as_f64(index.entries.len());
    for term in &terms {
        let Some(list) = index.postings.get(term) else {
            continue;
        };
        let df = as_f64(list.len());
        let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
        for &(i, weight) in list {
            let norm = K1 * (1.0 - B + B * index.entries[i].len / index.avg);
            scores[i] += idf * (weight * (K1 + 1.0)) / (weight + norm);
        }
    }
    let mut hits: Vec<(usize, f64)> = scores.into_iter().enumerate().filter(|&(_, s)| s > 0.0).collect();
    hits.sort_by(|a, b| b.1.total_cmp(&a.1));
    hits
}

/// The top hit when its score reaches [`THRESHOLD`].
pub(crate) fn top_above_threshold(hits: &[(usize, f64)]) -> Option<usize> {
    hits.first().filter(|(_, score)| *score >= THRESHOLD).map(|(i, _)| *i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_drops_stopwords_and_short_tokens_and_strips_plurals() {
        assert_eq!(tokenize("The pods, of a k3s!"), vec!["pod", "k3s"]);
        assert_eq!(tokenize("access class glass"), vec!["access", "class", "glass"]);
        assert_eq!(tokenize("Deploys apps"), vec!["deploy", "app"]);
    }

    #[test]
    fn name_outweighs_description_and_threshold_gates_the_top_hit() {
        let triggers = vec!["kubectl".to_string()];
        let docs = [
            Doc {
                name: "cluster-access",
                description: "Reach nodes.",
                triggers: &triggers,
            },
            Doc {
                name: "other",
                description: "kubectl and cluster access notes about nodes",
                triggers: &[],
            },
        ];
        let index = build(&docs);
        let hits = search(&index, "cluster access kubectl");
        assert_eq!(hits.first().map(|h| h.0), Some(0));
        assert_eq!(
            top_above_threshold(&hits),
            None,
            "two docs: idf too low to reach the threshold"
        );
        assert_eq!(top_above_threshold(&[(3, 8.0), (1, 2.0)]), Some(3));
        assert_eq!(top_above_threshold(&[(3, 7.99)]), None);
        assert_eq!(search(&index, "zzz"), Vec::new());
        // Only the weights decide here: one word in the name (3) beats two in the description (1 each).
        let pair = [
            Doc {
                name: "cluster",
                description: "reach",
                triggers: &[],
            },
            Doc {
                name: "other",
                description: "cluster cluster",
                triggers: &[],
            },
        ];
        let hits = search(&build(&pair), "cluster");
        assert_eq!(hits.iter().map(|h| h.0).collect::<Vec<_>>(), [0, 1]);
    }

    #[test]
    fn empty_corpus_has_no_hits() {
        let index = build(&[]);
        assert_eq!(search(&index, "anything"), Vec::new());
    }
}
