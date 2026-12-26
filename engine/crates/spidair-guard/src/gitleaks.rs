//! Credential rules from gitleaks (MIT, `gitleaks.LICENSE`), vendored unmodified at tag v8.30.1 in `gitleaks.toml`.
//!
//! The rule table is read once, but a rule's regex is compiled only when its keyword first appears in a text: compiling
//! all of them costs more than a second, and most text holds no keyword at all. Rust's `regex` has no lookaround or
//! backreferences, so a rule that uses them does not compile and is skipped. A rule's `keywords` gate it: it runs only
//! on text that contains one of them (case-insensitively), found in one Aho-Corasick pass. A rule with an `entropy`
//! threshold matches only when the Shannon entropy of the match (bits per byte) reaches it, as gitleaks does.
//!
//! Hits are labelled with the rule id (`[REDACTED:generic-api-key]`). The existing shapes keep their own labels: see
//! `redact.rs`, which only takes a gitleaks hit that overlaps no earlier hit.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};

use aho_corasick::AhoCorasick;
use regex::Regex;
use serde::Deserialize;

const RULES_TOML: &str = include_str!("gitleaks.toml");

/// Compiled size cap per rule, so one huge repetition cannot make the process allocate without limit.
const SIZE_LIMIT: usize = 16 * 1024 * 1024;

/// Rule regexes compiled so far in this process (a rule counts once, whether or not it compiled).
static RULES_COMPILED: AtomicUsize = AtomicUsize::new(0);

/// How many gitleaks rule regexes this process has compiled so far. Text with no rule keyword compiles none; the
/// first-call regression test and the timing bench read it.
pub fn rules_compiled() -> usize {
    RULES_COMPILED.load(Ordering::Relaxed)
}

#[derive(Deserialize)]
struct RuleFile {
    rules: Vec<RawRule>,
    /// The global allowlist: a match that one of these regexes or stopwords hits is not a secret (placeholders,
    /// `${VAR}`, `{{ .x }}`, the `test:test` of a curl example).
    #[serde(default)]
    allowlist: RawAllow,
}

#[derive(Deserialize, Default)]
struct RawAllow {
    #[serde(default)]
    regexes: Vec<String>,
    #[serde(default)]
    stopwords: Vec<String>,
}

#[derive(Deserialize)]
struct RawRule {
    id: String,
    /// Absent in the path-only rules (file names to flag, no text to match): they are not loaded.
    regex: Option<String>,
    #[serde(default)]
    entropy: f64,
    #[serde(default)]
    keywords: Vec<String>,
    /// The rule's own allowlists (nine rules have them). The regex target is the whole match: the secret group is the
    /// match too, as gitleaks does when a rule has no `secretGroup`.
    #[serde(default)]
    allowlists: Vec<RawAllow>,
}

/// An allowlist compiled: the regexes that compile, and the stopwords in lower case.
struct Allow {
    regexes: Vec<Regex>,
    stopwords: Vec<String>,
}

impl Allow {
    fn new(raw: &RawAllow) -> Self {
        Self {
            regexes: raw
                .regexes
                .iter()
                .filter_map(|r| regex::RegexBuilder::new(r).size_limit(SIZE_LIMIT).build().ok())
                .collect(),
            stopwords: raw.stopwords.iter().map(|w| w.to_ascii_lowercase()).collect(),
        }
    }

    fn holds(&self, secret: &str) -> bool {
        let lower = secret.to_ascii_lowercase();
        self.stopwords.iter().any(|w| lower.contains(w.as_str())) || self.regexes.iter().any(|re| re.is_match(secret))
    }
}

/// A rule ready to match: its regex and its own allowlists, compiled together.
struct Compiled {
    re: Regex,
    allow: Vec<Allow>,
}

/// One rule of the table. Its regex is compiled on the first text that holds one of its keywords.
struct Rule {
    id: String,
    /// The regex source.
    source: String,
    entropy: f64,
    raw_allow: Vec<RawAllow>,
    /// `None` inside the cell: the regex did not compile, and the rule is skipped.
    compiled: OnceLock<Option<Compiled>>,
    /// The rule's first keyword as written: a test puts it before a sample, as the provider's name would be.
    #[cfg(test)]
    keyword: Option<String>,
}

impl Rule {
    /// The rule's regex and allowlists, compiled on first use. `None` when the rule cannot match text.
    fn compiled(&self) -> Option<&Compiled> {
        self.compiled
            .get_or_init(|| {
                RULES_COMPILED.fetch_add(1, Ordering::Relaxed);
                let re = regex::RegexBuilder::new(&self.source)
                    .size_limit(SIZE_LIMIT)
                    .build()
                    .ok()?;
                let allow = self.raw_allow.iter().map(Allow::new).collect();
                Some(Compiled { re, allow })
            })
            .as_ref()
    }
}

/// The loaded gitleaks rules and their keyword index.
pub(crate) struct Gitleaks {
    rules: Vec<Rule>,
    /// The global allowlist, compiled on the first match that needs it.
    raw_global: RawAllow,
    global: OnceLock<Allow>,
    /// Keywords (lower case, matched case-insensitively) and, per keyword, the rules it gates.
    keywords: AhoCorasick,
    gated: Vec<Vec<usize>>,
    /// Rules with no keyword: they run on every text.
    ungated: Vec<usize>,
}

static GITLEAKS: LazyLock<Gitleaks> = LazyLock::new(Gitleaks::load);

impl Gitleaks {
    /// The rule table, read on first use (no regex is compiled by this).
    pub(crate) fn get() -> &'static Self {
        &GITLEAKS
    }

    fn load() -> Self {
        #[expect(clippy::expect_used, reason = "the vendored file is a constant covered by the tests")]
        let file: RuleFile = toml::from_str(RULES_TOML).expect("vendored gitleaks.toml parses");
        let mut rules = Vec::new();
        let mut by_keyword: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        let mut ungated = Vec::new();
        for raw in file.rules.into_iter().filter(|r| r.regex.is_some()) {
            let index = rules.len();
            if raw.keywords.is_empty() {
                ungated.push(index);
            }
            for keyword in &raw.keywords {
                by_keyword.entry(keyword.to_ascii_lowercase()).or_default().push(index);
            }
            #[cfg(test)]
            let keyword = raw.keywords.first().cloned();
            rules.push(Rule {
                id: raw.id,
                source: raw.regex.unwrap_or_default(),
                entropy: raw.entropy,
                raw_allow: raw.allowlists,
                compiled: OnceLock::new(),
                #[cfg(test)]
                keyword,
            });
        }
        let (patterns, gated): (Vec<String>, Vec<Vec<usize>>) = by_keyword.into_iter().unzip();
        #[expect(clippy::expect_used, reason = "keywords are plain text; the automaton builds")]
        let keywords = AhoCorasick::builder()
            .ascii_case_insensitive(true)
            .build(&patterns)
            .expect("gitleaks keywords build an automaton");
        Self {
            rules,
            raw_global: file.allowlist,
            global: OnceLock::new(),
            keywords,
            gated,
            ungated,
        }
    }

    /// The ids of the rules that run on `text`: the ungated ones and those a keyword in `text` gates.
    fn candidates(&self, text: &str) -> Vec<usize> {
        let mut out = self.ungated.clone();
        for m in self.keywords.find_overlapping_iter(text) {
            out.extend_from_slice(&self.gated[m.pattern().as_usize()]);
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether `id` is one of the rules: the label its markers have.
    pub(crate) fn has_rule(&self, id: &str) -> bool {
        self.rules.iter().any(|rule| rule.id == id)
    }

    /// Every match of a candidate rule in `text` that passes its entropy threshold and the allowlists: (start, end,
    /// rule id), in the order rules were loaded, then by position. Matches of one rule do not overlap; matches of
    /// different rules may.
    pub(crate) fn hits(&self, text: &str) -> Vec<(usize, usize, &str)> {
        let mut found = Vec::new();
        for index in self.candidates(text) {
            let rule = &self.rules[index];
            let Some(compiled) = rule.compiled() else {
                continue;
            };
            found.extend(
                compiled
                    .re
                    .find_iter(text)
                    .filter(|m| self.kept(rule, compiled, m.as_str()))
                    .map(|m| (m.start(), m.end(), rule.id.as_str())),
            );
        }
        found
    }

    /// True when a match passes its rule's entropy threshold and no allowlist (global or the rule's own) holds it.
    fn kept(&self, rule: &Rule, compiled: &Compiled, secret: &str) -> bool {
        let global = self.global.get_or_init(|| Allow::new(&self.raw_global));
        (rule.entropy <= 0.0 || shannon(secret) >= rule.entropy)
            && !global.holds(secret)
            && !compiled.allow.iter().any(|a| a.holds(secret))
    }
}

/// The value after the last `=` or `:` of a match (quotes, backticks and spaces trimmed), or the whole match when it
/// has none. A rule matches the key and the value together, so the placeholder check reads the value.
pub(crate) fn assigned_value(span: &str) -> &str {
    let value = span.rsplit(['=', ':']).next().unwrap_or(span);
    value.trim_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`'))
}

/// Shannon entropy of the bytes of `s`, in bits per byte.
#[expect(clippy::cast_precision_loss, reason = "counts of a match, far below 2^52")]
fn shannon(s: &str) -> f64 {
    let mut counts = [0usize; 256];
    for b in s.bytes() {
        counts[usize::from(b)] += 1;
    }
    let n = s.len() as f64;
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f64 / n;
            -p * p.log2()
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    use regex_syntax::hir::{Class, Hir, HirKind};

    /// The salt of the per-rule seeds. Changing it draws other fakes for every rule (the stability check tries a few).
    const SEED_SALT: u64 = 0x9e37_79b9_7f4a_7c15;

    /// Random fakes, one generator per rule, seeded from the rule id (FNV-1a) so CI and a local run draw the same fakes.
    struct Rng(u64);

    impl Rng {
        fn for_rule(id: &str) -> Self {
            let hash = id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            });
            Self((hash ^ SEED_SALT) | 1)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n.max(1)
        }
    }

    /// A string the regex matches, drawn from its own structure: a class picks a member, a repetition a count within
    /// its bounds (unbounded ones up to 3 more). Lookaround is not sampled (the regex crate has none).
    fn sample(hir: &Hir, rng: &mut Rng, out: &mut String) {
        match hir.kind() {
            HirKind::Empty | HirKind::Look(_) => {}
            HirKind::Literal(lit) => out.push_str(&String::from_utf8_lossy(&lit.0)),
            HirKind::Class(Class::Unicode(class)) => {
                let ranges: Vec<_> = class
                    .ranges()
                    .iter()
                    .map(|r| (u32::from(r.start()), u32::from(r.end())))
                    .collect();
                let code = pick_code(&ranges, rng);
                out.push(char::from_u32(code).unwrap_or('a'));
            }
            HirKind::Class(Class::Bytes(class)) => {
                let ranges: Vec<_> = class
                    .ranges()
                    .iter()
                    .map(|r| (u32::from(r.start()), u32::from(r.end())))
                    .collect();
                let code = pick_code(&ranges, rng);
                out.push(char::from(u8::try_from(code).unwrap_or(b'a')));
            }
            HirKind::Repetition(rep) => {
                let extra = rep.max.map_or(3, |max| u64::from(max - rep.min).min(3));
                let n = u64::from(rep.min) + rng.below(extra + 1);
                for _ in 0..n {
                    sample(&rep.sub, rng, out);
                }
            }
            HirKind::Capture(cap) => sample(&cap.sub, rng, out),
            HirKind::Concat(parts) => parts.iter().for_each(|p| sample(p, rng, out)),
            HirKind::Alternation(parts) => {
                let at = usize::try_from(rng.below(u64::try_from(parts.len()).unwrap_or(1))).unwrap_or(0);
                sample(&parts[at], rng, out);
            }
        }
    }

    /// A code point of `ranges`, each member of the class equally likely. A class with ASCII members (every provider's
    /// key format) draws from them only.
    fn pick_code(ranges: &[(u32, u32)], rng: &mut Rng) -> u32 {
        let ascii: Vec<(u32, u32)> = ranges
            .iter()
            .filter(|&&(a, _)| a < 0x80)
            .map(|&(a, b)| (a, b.min(0x7f)))
            .collect();
        if ascii.is_empty() {
            pick_in(ranges, rng)
        } else {
            pick_in(&ascii, rng)
        }
    }

    fn pick_in(ranges: &[(u32, u32)], rng: &mut Rng) -> u32 {
        let total: u64 = ranges.iter().map(|&(a, b)| u64::from(b - a) + 1).sum();
        let mut at = rng.below(total);
        for &(a, b) in ranges {
            let size = u64::from(b - a) + 1;
            if at < size {
                return a + u32::try_from(at).unwrap_or(0);
            }
            at -= size;
        }
        ranges[0].0
    }

    /// Draws per rule before it is listed as unsampled. The broad generic rules need far more than any useful sample.
    const SAMPLE_TRIES: usize = 64;

    /// The rules with no sample in [`SAMPLE_TRIES`] draws, each with its reason. The test asserts this list exactly.
    /// `generic-api-key`: a keyword, a separator and any 16+ characters of the key's alphabet; the allowlists drop nearly
    /// every draw from its own pattern, and the field rules hide its values. `pypi-upload-token` does not compile (see the
    /// loading test), so it cannot flag a sample.
    const NO_SAMPLE: &[&str] = &["generic-api-key", "pypi-upload-token"];

    /// A sample of `rule` in its keyword context (`line <keyword> <sample> end`) that the rule itself flags: it matches,
    /// passes the entropy threshold and no allowlist drops it. `None` after [`SAMPLE_TRIES`] draws.
    fn fake_for(rule: &Rule) -> Option<(String, String)> {
        let hir = regex_syntax::parse(&rule.source).ok()?;
        let keyword = rule.keyword.as_deref().unwrap_or("");
        let mut rng = Rng::for_rule(&rule.id);
        (0..SAMPLE_TRIES).find_map(|_| {
            let mut fake = String::new();
            sample(&hir, &mut rng, &mut fake);
            let text = format!("line {keyword} {fake} end");
            let flagged = Gitleaks::get().hits(&text).iter().any(|hit| hit.2 == rule.id);
            flagged.then_some((fake, text))
        })
    }

    // Every gitleaks rule that loads gets a fake in its own format (sampled from its regex), and the redactor hides it.
    // A rule with no sample in SAMPLE_TRIES draws must be listed in NO_SAMPLE with its reason, and only those rules.
    #[test]
    fn every_loaded_gitleaks_rule_hides_a_fake_in_its_format() {
        let g = Gitleaks::get();
        let mut missed = Vec::new();
        let mut unsampled = Vec::new();
        for rule in &g.rules {
            let Some((fake, text)) = fake_for(rule) else {
                unsampled.push(rule.id.clone());
                continue;
            };
            // Gitleaks runs a rule only on text with its keyword, so the sample sits after the keyword as it would in
            // the output of the provider's tool (`airtable: pat...`).
            let redacted = crate::Redactor::new([]).redact(&text).into_owned();
            if redacted.contains(&fake) {
                missed.push(format!(
                    "{}: sample of {} chars, output {redacted:?}",
                    rule.id,
                    fake.len()
                ));
            }
        }
        // generic-api-key: see NO_SAMPLE. The field rules hide its values.
        assert_eq!(unsampled, NO_SAMPLE, "rules without a sample");
        assert!(missed.is_empty(), "not hidden:\n{}", missed.join("\n"));
    }

    #[test]
    fn the_vendored_rules_load_and_the_skipped_ones_are_named() {
        let g = Gitleaks::get();
        let mut loaded = 0;
        let mut skipped = Vec::new();
        for rule in &g.rules {
            if rule.compiled().is_some() {
                loaded += 1;
            } else {
                skipped.push(rule.id.clone());
            }
        }
        // 221 rules have a regex. One does not compile with the regex crate (`pypi-upload-token`: a Unicode `\w` class
        // repeated up to 1000 times); it is skipped by name and reported.
        assert_eq!(loaded, 220, "rules loaded");
        assert_eq!(skipped, ["pypi-upload-token"], "rules skipped");
        assert!(rules_compiled() >= loaded, "each rule compiled once");
    }

    /// Gitleaks' own false-positive samples (one per line, `\n` for a newline), from the rule definitions at the pinned
    /// tag: text that looks like a key and is not one. The rules must not flag them.
    const FALSE_POSITIVES: &str = include_str!("gitleaks-false-positives.txt");
    /// The samples (line numbers of the file) the gitleaks layer still flags, and why: 6 and 9 hold a redaction marker
    /// already; 37 to 41 are `curl -u` with a user and password template (`xxx:yyy`, `{{ }}`, `${{ }}`), which gitleaks'
    /// own curl allowlist only partly covers; 42 and 44 are an `Authorization` header already hidden by the shape rules;
    /// 130 is a `_Key` identifier in an import. Adding a line here needs the reason in the commit.
    const ACCEPTED_FLAGS: &[usize] = &[6, 9, 37, 38, 39, 40, 41, 42, 44, 130];

    // The gitleaks layer does not flag gitleaks' own false-positive samples. Samples the other layers hide (a field
    // value, a shape) are not counted here: those layers have their own rules.
    #[test]
    fn gitleaks_false_positive_samples_are_not_flagged() {
        let flagged: Vec<usize> = FALSE_POSITIVES
            .lines()
            .enumerate()
            .filter(|(_, line)| !Gitleaks::get().hits(&line.replace("\\n", "\n")).is_empty())
            .map(|(n, _)| n + 1)
            .collect();
        assert_eq!(
            flagged, ACCEPTED_FLAGS,
            "line numbers of the samples the gitleaks layer flags"
        );
    }

    #[test]
    fn shannon_is_bits_per_byte() {
        assert!(shannon("aaaaaaaa") < 0.01);
        assert!((shannon("abcdefgh") - 3.0).abs() < 1e-9);
    }
}
