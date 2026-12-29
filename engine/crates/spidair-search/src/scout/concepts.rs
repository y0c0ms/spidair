//! Concepts for role matching: the Rust port of `extensions/reuse-scout/concepts.ts`. Words of a part's role and of a
//! candidate's own text map to shared concept ids, so "parser", "parse" and "parsing" are one concept. Pure.

use super::types::{Candidate, PartSpec};

/// One suffix step of [`stem_of`], with the replacement.
fn strip_of(w: &str) -> Option<String> {
    const RULES: [(&str, &str); 10] = [
        ("ation", ""),
        ("ies", "y"),
        ("ing", ""),
        ("ion", ""),
        ("ed", ""),
        ("es", ""),
        ("er", ""),
        ("or", ""),
        ("e", ""),
        ("s", ""),
    ];
    for (suffix, replacement) in RULES {
        if !w.ends_with(suffix) {
            continue;
        }
        if suffix == "s" && (w.ends_with("ss") || w.ends_with("us") || w.ends_with("is")) {
            continue;
        }
        let stem = format!("{}{replacement}", &w[..w.len() - suffix.len()]);
        if stem.len() >= 4 {
            return Some(stem);
        }
    }
    None
}

/// Stem of a lowercase word: suffixes (ation, ies, ing, ion, ed, es, er, or, e, s) are stripped repeatedly until none
/// applies, and only while the remaining stem keeps at least 4 characters. `s` is not stripped from ss, us, is endings.
pub(crate) fn stem_of(word: &str) -> String {
    let mut w = word.to_lowercase();
    loop {
        match strip_of(&w) {
            Some(next) => w = next,
            None => return w,
        }
    }
}

/// Synonym table: concept id -> words of its family (Node `SYNONYMS`).
const SYNONYMS: [(&str, &[&str]); 14] = [
    (
        "parse",
        &[
            "parse",
            "parser",
            "parsing",
            "ast",
            "syntax",
            "grammar",
            "lexer",
            "lexing",
            "tokenize",
            "tokenizer",
        ],
    ),
    (
        "generate",
        &[
            "generate",
            "generator",
            "generation",
            "emit",
            "emitter",
            "codegen",
            "quasi",
            "quote",
            "template",
        ],
    ),
    (
        "search",
        &[
            "search", "searcher", "scan", "scanner", "grep", "find", "finder", "lookup",
        ],
    ),
    ("match", &["match", "matcher", "matching"]),
    ("fuzzy", &["fuzzy", "typo", "subsequence"]),
    (
        "decode",
        &["decode", "decoder", "decompress", "decompression", "inflate", "deflate"],
    ),
    ("encode", &["encode", "encoder", "encoding"]),
    (
        "walk",
        &[
            "walk",
            "walker",
            "traverse",
            "traversal",
            "recursive",
            "recursion",
            "recursively",
            "glob",
            "globbing",
        ],
    ),
    ("json", &["json"]),
    (
        "serialize",
        &[
            "serialize",
            "serializer",
            "deserialize",
            "deserializer",
            "serialization",
            "serde",
        ],
    ),
    ("http", &["http", "request", "client", "fetch"]),
    ("schedule", &["cron", "schedule", "scheduler"]),
    ("validate", &["validate", "validator", "validation", "schema"]),
    ("regex", &["regex", "regexp", "regular", "expression"]),
];

/// Generic words that match nearly every candidate, dropped from both roles and purpose texts (Node `GENERIC_WORDS`).
const GENERIC_WORDS: &[&str] = &[
    // ecosystem
    "rust",
    "crate",
    "crates",
    "library",
    "libraries",
    "lib",
    "libs",
    "tool",
    "tools",
    "tooling",
    "package",
    "packages",
    "project",
    "projects",
    "code",
    "file",
    "files",
    // part and sentence words
    "part",
    "parts",
    "one",
    "each",
    "must",
    "use",
    "uses",
    "using",
    "that",
    "this",
    "your",
    "our",
    "a",
    "an",
    "the",
    "and",
    "for",
    "with",
    "from",
    "into",
    "its",
    "their",
    "it",
    "as",
    "be",
    "is",
    "are",
    "of",
    "to",
    "in",
    "on",
    "by",
    "all",
    "any",
    "can",
    "will",
    "would",
    "should",
    "may",
    "might",
    "also",
    "both",
    "then",
    "than",
    "when",
    "where",
    "which",
    "what",
    "how",
    "make",
    "give",
    "get",
    "set",
    "out",
    "over",
    "under",
    "every",
    "need",
    "needs",
    "like",
    "such",
    "other",
    "more",
    "most",
    "some",
];

/// Forms under which a table word is stored: the word itself and its stem.
fn forms(word: &str) -> Vec<String> {
    let s = stem_of(word);
    if s == word {
        vec![word.to_owned()]
    } else {
        vec![word.to_owned(), s]
    }
}

/// Concept of one token: the table entry for its word or its stem; otherwise its stem.
fn concept_of(token: &str) -> String {
    let s = stem_of(token);
    for (concept, words) in SYNONYMS {
        if words.iter().any(|word| {
            forms(word)
                .iter()
                .any(|form| form.as_str() == token || form.as_str() == s)
        }) {
            return concept.to_owned();
        }
    }
    s
}

/// True when `token` or its stem is a generic word.
fn is_generic(token: &str) -> bool {
    GENERIC_WORDS
        .iter()
        .any(|word| *word == token || stem_of(word) == stem_of(token))
}

/// Concept ids of a text: tokens (split on non `[a-z0-9]`) of length >= 3, generic words dropped, deduped, in text order.
pub(crate) fn concepts_of(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for token in text.to_lowercase().split(|c: char| !c.is_ascii_alphanumeric()) {
        if token.len() < 3 || is_generic(token) {
            continue;
        }
        let concept = concept_of(token);
        if is_generic(&concept) {
            continue;
        }
        if !out.contains(&concept) {
            out.push(concept);
        }
    }
    out
}

/// Concepts of the part's name.
pub(crate) fn name_concepts(part: &PartSpec) -> Vec<String> {
    concepts_of(&part.name)
}

/// Concepts of the part's role.
pub(crate) fn role_concepts(part: &PartSpec) -> Vec<String> {
    concepts_of(&part.role)
}

/// True for a capability family: the concept ids of the synonym table.
fn is_capability(concept: &str) -> bool {
    SYNONYMS.iter().any(|(id, _)| *id == concept)
}

/// The concepts a candidate is measured on: the role's capabilities plus name concepts the role also has; or the role's
/// concepts when the role names no capability.
pub(crate) fn measured_concepts_of(part: &PartSpec) -> Vec<String> {
    let role = role_concepts(part);
    let caps: Vec<String> = role.iter().filter(|c| is_capability(c)).cloned().collect();
    if caps.is_empty() {
        return role;
    }
    let named: Vec<String> = name_concepts(part).into_iter().filter(|c| role.contains(c)).collect();
    let mut out = caps;
    for concept in named {
        if !out.contains(&concept) {
            out.push(concept);
        }
    }
    out
}

/// The head concept of the part: the last name concept that the role also has.
pub(crate) fn head_concept_of(part: &PartSpec) -> Option<String> {
    let role = role_concepts(part);
    name_concepts(part).into_iter().rfind(|c| role.contains(c))
}

/// Purpose text of a candidate: description, keywords, crates.io categories, name.
pub(crate) fn purpose_text_of(c: &Candidate) -> String {
    let categories: Vec<String> = c
        .facts
        .as_ref()
        .map(|f| {
            f.categories
                .iter()
                .map(|slug| slug.replace("::", " ").replace('-', " "))
                .collect()
        })
        .unwrap_or_default();
    let keywords = c.facts.as_ref().map(|f| f.keywords.clone()).unwrap_or_default();
    let mut parts: Vec<String> = Vec::new();
    if let Some(d) = &c.description {
        parts.push(d.clone());
    }
    parts.extend(keywords);
    parts.extend(categories);
    parts.push(c.name.clone());
    parts.join(" ")
}

/// Splits `CamelCase` and `snake_case` into words, keeping the unsplit item too.
fn words_of_item(item: &str) -> String {
    let mut split = String::with_capacity(item.len() * 2);
    let chars: Vec<char> = item.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '_' {
            split.push(' ');
            continue;
        }
        if i > 0 && ch.is_ascii_uppercase() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
            if prev.is_ascii_lowercase() || prev.is_ascii_digit() || (prev.is_ascii_uppercase() && next_lower) {
                split.push(' ');
            }
        }
        split.push(ch);
    }
    format!("{item} {split}")
}

/// Doc text of a candidate: README first paragraph and docs.rs item names.
pub(crate) fn doc_text_of(c: &Candidate) -> String {
    let facts = c.facts.as_ref();
    let readme = facts.and_then(|f| f.readme.clone()).unwrap_or_default();
    let items: Vec<String> = facts
        .and_then(|f| f.doc_items.clone())
        .unwrap_or_default()
        .iter()
        .map(|item| words_of_item(item))
        .collect();
    let mut parts = vec![readme];
    parts.extend(items);
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(name: &str, role: &str) -> PartSpec {
        PartSpec {
            name: name.into(),
            role: role.into(),
            candidates: None,
        }
    }

    #[test]
    fn stems_meet_plural_and_derived_forms() {
        for w in ["parser", "parse", "parsing", "parses"] {
            assert_eq!(stem_of(w), "pars", "{w}");
        }
        assert_eq!(stem_of("searcher"), "search");
        assert_eq!(stem_of("searching"), "search");
        assert_eq!(stem_of("libraries"), "library");
        assert_eq!(stem_of("matches"), "match");
        assert_eq!(stem_of("extension"), stem_of("extensions"));
        for w in [
            "ast", "cron", "the", "use", "code", "need", "lex", "set", "is", "ring", "string",
        ] {
            assert_eq!(stem_of(w), w, "{w}");
        }
        assert_eq!(stem_of("process"), "process");
        assert_eq!(stem_of("status"), "status");
        assert_eq!(stem_of("analysis"), "analysis");
    }

    #[test]
    fn concepts_drop_generic_words_and_keep_text_order() {
        assert_eq!(
            concepts_of("a rust crate and a library for the tools of this package"),
            Vec::<String>::new()
        );
        assert_eq!(
            concepts_of("walk a directory and scan files for matches"),
            ["walk", "directory", "search", "match"]
        );
        assert_eq!(concepts_of("parse, parser, parsing; parses"), ["parse"]);
        assert_eq!(concepts_of("matches scan parse"), ["match", "search", "parse"]);
        assert_eq!(
            concepts_of("generate Rust code and a plugin scaffold"),
            ["generate", "plugin", "scaffold"]
        );
        assert_eq!(concepts_of("a-b, c.d"), Vec::<String>::new());
        assert_eq!(concepts_of("serde_json/encode"), ["serialize", "json", "encode"]);
        assert_eq!(concepts_of("base64 decoding"), ["base64", "decode"]);
        for (text, concept) in [
            ("grep", "search"),
            ("emitter", "generate"),
            ("typo subsequence", "fuzzy"),
            ("decompress inflate", "decode"),
            ("walker traverse glob", "walk"),
            ("serde serialize", "serialize"),
            ("json", "json"),
            ("fetch request", "http"),
            ("cron scheduler", "schedule"),
            ("schema validation", "validate"),
        ] {
            assert_eq!(concepts_of(text), [concept], "{text}");
        }
    }

    #[test]
    fn measured_concepts_and_head_follow_the_role_capabilities() {
        let p = part(
            "TypeScript source analysis",
            "parse a TypeScript extension file and walk its AST",
        );
        let m = measured_concepts_of(&p);
        assert!(m.contains(&"parse".to_owned()));
        assert!(m.contains(&"walk".to_owned()));
        assert!(m.contains(&"typescript".to_owned()));
        assert!(!m.contains(&"extension".to_owned()));
        assert_eq!(head_concept_of(&p).as_deref(), Some("typescript"));

        let emitter = part(
            "Rust code emitter",
            "generate Rust code and a plugin scaffold from the analysis",
        );
        assert_eq!(measured_concepts_of(&emitter), ["generate"]);
        assert_eq!(head_concept_of(&emitter).as_deref(), Some("generate"));

        let no_cap = part("file text search", "walk a directory and scan files for matches");
        assert_eq!(head_concept_of(&no_cap).as_deref(), Some("search"));
    }

    #[test]
    fn generic_matches_direct_and_stem_forms() {
        assert!(is_generic("rust"));
        assert!(is_generic("rusts"), "stem rust matches the generic list");
        assert!(is_generic("libraries"));
        assert!(!is_generic("parser"));
        assert_eq!(concepts_of("rusts library parser"), ["parse"]);
    }

    #[test]
    fn words_of_item_splits_every_camel_snake_boundary() {
        for (item, expected) in [
            ("pdf_extract", "pdf_extract pdf extract"),
            ("fooBar", "fooBar foo Bar"),
            ("fooBBar", "fooBBar foo B Bar"),
            ("foo2Bar", "foo2Bar foo2 Bar"),
            ("HTTPServer", "HTTPServer HTTP Server"),
            ("ABC", "ABC ABC"),
            ("a1", "a1 a1"),
        ] {
            assert_eq!(words_of_item(item), expected, "{item}");
        }
    }
}
