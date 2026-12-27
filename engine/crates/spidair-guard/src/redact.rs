//! Secret redaction for text the agent shows or sends to a model (tool output, messages).
//!
//! Ported from the Node chain (secret-guard, then pi-redact; `docs/PACKAGES.md`, "Redaction labels"):
//! 1. known values (secret-named environment variables, credential files) become `[REDACTED:<name>]`;
//! 2. credential shapes become `[REDACTED:<shape>]` (secret-guard names first, then the pi-redact extras);
//! 3. a value after a secret field key (`password=`, `api_key:`, `Authorization: Bearer`) becomes
//!    `[REDACTED:Generic Password Field]` (or `Bearer Token`, ...). A value that is a marker, a shell reference or
//!    an obvious placeholder is not a secret and stays as it is written.
//!
//! A second pass changes nothing. Values are never logged or printed.

use std::borrow::Cow;
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use crate::encodings::{url_decoded, value_forms};
use crate::gitleaks::{self, assigned_value};
use crate::pem;
use aho_corasick::{AhoCorasick, MatchKind};
use regex::{Captures, Regex};

/// Known values shorter than this (in bytes) are ignored: they would match ordinary text.
pub const MIN_VALUE_LENGTH: usize = 8;
/// Credential files larger than this are not read.
const FILE_MAX: u64 = 1024 * 1024;
/// How far back a known-value match looks for an open `[REDACTED:` marker.
const MARKER_WINDOW: usize = 256;
const MARKER: &str = "[REDACTED:";
/// Dotenv templates hold placeholders, not credentials.
const TEMPLATES: [&str; 3] = [".env.example", ".env.sample", ".env.template"];

/// Credential shapes: (label, regex). The first eight are secret-guard's, the rest come from pi-redact.
/// A group named `v` marks the part to hide; without it the whole match is hidden.
const SHAPES: &[(&str, &str)] = &[
    ("sk-key-pattern", r"\bsk-(?:ant-|proj-)?[A-Za-z0-9_-]{20,}"),
    (
        "github-token-pattern",
        r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{22,})",
    ),
    ("npm-token-pattern", r"\bnpm_[A-Za-z0-9]{36,}"),
    ("aws-access-key-pattern", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
    ("slack-token-pattern", r"\bxox[bpoa]-[A-Za-z0-9-]{10,}"),
    (
        "jwt-pattern",
        r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
    ),
    (
        "pem-private-key-pattern",
        r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----(?s:.)*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|\z)",
    ),
    ("bearer-token-pattern", r"\b[Bb]earer[ \t]+[A-Za-z0-9._~+/=-]{20,}"),
    ("Stripe Live Key", r"\bsk_live_[A-Za-z0-9]{20,}"),
    ("Stripe Test Key", r"\bsk_test_[A-Za-z0-9]{20,}"),
    ("Stripe Restricted Key", r"\brk_(?:live|test)_[A-Za-z0-9]{20,}"),
    ("Stripe Webhook Secret", r"\bwhsec_[A-Za-z0-9]{20,}"),
    ("Slack Token", r"\bxox[rs]-[A-Za-z0-9-]{20,}"),
    ("GitLab Token", r"\bglpat-[A-Za-z0-9_-]{20,}"),
    ("Google API Key", r"\bAIza[A-Za-z0-9_-]{35}"),
    ("SendGrid API Key", r"\bSG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{32,}"),
    ("Hugging Face Token", r"\bhf_[A-Za-z0-9]{30,}"),
    ("Groq API Key", r"\bgsk_[A-Za-z0-9]{20,}"),
    ("xAI API Key", r"\bxai-[A-Za-z0-9_-]{20,}"),
    ("Tavily API Key", r"\btvly-[A-Za-z0-9_-]{20,}"),
    ("Brave API Key", r"\bBSA[A-Z0-9]{20,}"),
    ("Firecrawl API Key", r"\bfc-[a-f0-9]{32}\b"),
    ("DigitalOcean Token", r"\bdop_v1_[a-f0-9]{64}\b"),
    ("Supabase Token", r"\bsbp_[a-f0-9]{40}\b"),
    // Gitleaks has discord rules only for a keyword next to a hex, numeric or 32-character secret; a bot token (three
    // dot-separated base64 parts) is not in its set, so it is a shape here.
    (
        "Discord Bot Token",
        r"\b[A-Za-z0-9_-]{24}\.[A-Za-z0-9_-]{6}\.[A-Za-z0-9_-]{27}",
    ),
    (
        "Connection String with Password",
        r"(?i)\b[a-z][a-z0-9+.-]*://[^:\s/?#@]*:[^@\s/?#]+@",
    ),
    (
        "Generic Secret Phrase",
        r#"(?i)\b(?:password|passwd|secret|token|api[_-]?key)[ \t]+(?:is|was|seen|value|header)[ \t]+["']?(?P<v>[A-Za-z0-9._:/+=@!-]{12,})"#,
    ),
    ("cloudflare-token-pattern", r"\bcf(?:at|ut)_[A-Za-z0-9_-]{20,}"),
    (
        "cloudflare-token-pattern",
        r"(?i:\b(?:cloudflare|cf)_[a-z0-9_]*[ \t]*=[ \t]*)(?P<v>[A-Za-z0-9_-]{40})",
    ),
];

/// `Authorization: <scheme> <value>`; the value may already be a marker.
const AUTH: &str = r#"(?i:(?:proxy-)?authorization)["']?[ \t]*:[ \t]*["']?(?P<scheme>(?i:basic|bearer|token|apikey))[ \t]+(?P<av>\[REDACTED:[^\[\]\r\n]+\]|[^\s"'`\\]+)"#;
/// `<key ending in a secret word> = or : <value>`; quoted, a marker (plus tail), or a bare word. In JSON that is a string of other
/// JSON the quotes are escaped: only the opening `\"` is matched, [`escaped_end`] finds the other one.
const FIELD: &str = r#"(?P<fk>\b[A-Za-z0-9_-]*(?i:password|passwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|passphrase|(?-i:[A-Z0-9]_(?:PASS|PWD))))\\*["']?[ \t]*[:=][ \t]*(?P<fv>\\+["']|"(?:[^"\\\r\n]|\\.)*"|"[^"\r\n]*"|'[^'\r\n]*'|\[REDACTED:[^\[\]\r\n]+\][^\s"'`]*|[^\s"'`]+)"#;

/// The labels of the values that are known by what stands before them.
const FIELD_LABELS: [&str; 4] = [
    "Authorization Credential",
    "Bearer Token",
    "Generic Password Field",
    "AWS Secret Key",
];

/// The combined pattern and, per shape, the index of its whole-match group and of its `v` group; the shapes
/// anchored at the start (to extend a field value that begins a longer credential); code-like values.
struct Rules {
    re: Regex,
    shapes: Vec<(usize, Option<usize>)>,
    shape_at: Regex,
    code: Regex,
    code_word: Regex,
}

static RULES: LazyLock<Rules> = LazyLock::new(|| {
    let mut alts: Vec<String> = SHAPES
        .iter()
        .enumerate()
        .map(|(i, (_, src))| format!("(?P<s{i}>{})", src.replace("(?P<v>", &format!("(?P<v{i}>"))))
        .collect();
    // ASCII word boundaries keep the fast DFA engines usable on non-ASCII text.
    let ascii = |s: String| s.replace(r"\b", r"(?-u:\b)");
    let shape_at = ascii(format!("^(?:{})", alts.join("|")));
    alts.extend([AUTH.to_owned(), FIELD.to_owned()]);
    #[expect(clippy::expect_used, reason = "the patterns are constants covered by the tests")]
    let re = Regex::new(&ascii(alts.join("|"))).expect("redaction patterns compile");
    let group = |name: String| re.capture_names().position(|n| n == Some(name.as_str()));
    let shapes = (0..SHAPES.len())
        .map(|i| (group(format!("s{i}")).unwrap_or(0), group(format!("v{i}"))))
        .collect();
    #[expect(clippy::expect_used, reason = "constant patterns covered by the tests")]
    let (shape_at, code, code_word) = (
        Regex::new(&shape_at).expect("shape patterns compile"),
        Regex::new(r"^(?:[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_]|::|[\[(<])|[a-z_]+![\[(])")
            .expect("code pattern compiles"),
        Regex::new(r"^(?:&(?:mut\s)?[A-Za-z_]+|[a-z]+(?:_[a-z]+)*)[,;)][,;)\]}]*$")
            .expect("code word pattern compiles"),
    );
    Rules {
        re,
        shapes,
        shape_at,
        code,
        code_word,
    }
});

/// Redacts secrets in text. Build it once (per session) and call [`Redactor::redact`] on every output.
///
/// ```
/// let r = spidair_guard::Redactor::new([("DB_PASSWORD".to_owned(), "hunter2-fake".to_owned())]);
/// assert_eq!(r.redact("pw hunter2-fake"), "pw [REDACTED:DB_PASSWORD]");
/// ```
pub struct Redactor {
    known: Option<(AhoCorasick, Vec<String>)>,
}

impl Redactor {
    /// A redactor for these known `(name, value)` secrets. Values shorter than [`MIN_VALUE_LENGTH`] are
    /// ignored; for a value seen twice the first name wins. Base64, URL and JSON encodings of each value are
    /// hidden too.
    pub fn new(known: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut seen = HashSet::new();
        let (mut patterns, mut names) = (Vec::new(), Vec::new());
        for (name, value) in known {
            if value.len() < MIN_VALUE_LENGTH || !seen.insert(value.clone()) {
                continue;
            }
            for form in value_forms(&value) {
                patterns.push(form);
                names.push(name.clone());
            }
        }
        if patterns.is_empty() {
            return Self { known: None };
        }
        #[expect(clippy::expect_used, reason = "fails only past aho-corasick's pattern-count limits")]
        let ac = AhoCorasick::builder()
            .match_kind(MatchKind::LeftmostLongest)
            .build(&patterns)
            .expect("known values build an automaton");
        Self {
            known: Some((ac, names)),
        }
    }

    /// Known values from secret-named variables in `env` (name contains KEY, TOKEN, SECRET, PASSWORD, PASSWD,
    /// CREDENTIAL or AUTH) and from credential `files`: dotenv-style lines with a secret-named key, or JSON
    /// string leaves under a secret-named key. Missing, unreadable or oversized files are skipped.
    pub fn from_sources(env: impl IntoIterator<Item = (String, String)>, files: &[PathBuf]) -> Self {
        let mut known: Vec<(String, String)> = env.into_iter().filter(|(k, _)| secret_name(k)).collect();
        known.extend(file_secrets(files));
        Self::new(known)
    }

    /// [`Redactor::from_sources`] with this process's environment and the credential files of the current directory and
    /// of `$HOME` (see [`credential_files`]).
    pub fn from_env() -> Self {
        let cwd = std::env::current_dir().unwrap_or_default();
        Self::from_sources(env_pairs(), &credential_files(&cwd, &home_dir()))
    }

    /// The text with every secret replaced by a `[REDACTED:<label>]` marker. Borrowed when nothing changed.
    pub fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        match self.known_values(text) {
            Cow::Borrowed(t) => shapes_and_fields(t),
            Cow::Owned(t) => Cow::Owned(shapes_and_fields(&t).into_owned()),
        }
    }

    fn known_values<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let Some((ac, names)) = &self.known else {
            return Cow::Borrowed(text);
        };
        let (mut out, mut last) = (String::new(), 0);
        for m in ac.find_iter(text) {
            if inside_marker(text, m.range(), names) {
                continue;
            }
            out.push_str(&text[last..m.start()]);
            push_marker(&mut out, &names[m.pattern().as_usize()]);
            last = m.end();
        }
        finish(text, out, last)
    }
}

/// One pass of the combined regex: shapes, `Authorization:` values and field values.
fn shapes_and_fields(text: &str) -> Cow<'_, str> {
    let (mut out, mut last) = (String::new(), 0);
    for (start, end, label) in hits(text) {
        // `hits` are apart; a panic here would lose the whole tool result, so an overlap only loses its label.
        if end <= last {
            continue;
        }
        let start = start.max(last);
        if !is_marker(&text[start..end], label) {
            out.push_str(&text[last..start]);
            push_marker(&mut out, label);
            last = end;
        }
    }
    finish(text, out, last)
}

/// The secret spans of `text` under the combined rule, in order, as `(label, value)`. A span that is already a
/// `[REDACTED:...]` marker is not a secret and is left out. [`LearnedSecrets`](crate::learned::LearnedSecrets)
/// learns these values so that later occurrences are redacted by name.
pub fn secret_spans(text: &str) -> Vec<(&'static str, &str)> {
    hits(text)
        .into_iter()
        .filter(|&(start, end, label)| !is_marker(&text[start..end], label))
        .map(|(start, end, label)| (label, &text[start..end]))
        .collect()
}

/// Every span the combined regex classifies as a secret: (start, end, label), in order.
fn hits(text: &str) -> Vec<(usize, usize, &'static str)> {
    let rules = &*RULES;
    let (mut found, mut pos) = (Vec::new(), 0);
    while let Some(c) = rules.re.captures_at(text, pos) {
        let Some(m) = c.get(0) else { break };
        match classify(rules, text, &c) {
            Ok(hit) => {
                found.push(hit);
                // A field hit may reach past its match (a longer credential begins at the value): what it covers is done.
                pos = m.end().max(hit.1);
            }
            Err(resume) => pos = resume,
        }
    }
    let with_bodies = combine(found, pem::key_body_hits(text));
    let gitleaks = gitleaks::Gitleaks::get().hits(text);
    let gitleaks = gitleaks
        .into_iter()
        .filter(|&(start, end, _)| !filler(assigned_value(&text[start..end])));
    combine(with_bodies, gitleaks.collect())
}

/// `taken` (sorted, non-overlapping) plus each `extra` span that overlaps none of them. Earlier kinds win: the
/// shapes and field rules keep their labels, then key bodies, then gitleaks rules. Sorted by start.
fn combine(
    mut taken: Vec<(usize, usize, &'static str)>,
    mut extra: Vec<(usize, usize, &'static str)>,
) -> Vec<(usize, usize, &'static str)> {
    extra.sort_by_key(|&(start, end, _)| (start, std::cmp::Reverse(end)));
    for hit in extra {
        if taken.iter().all(|&(s, e, _)| hit.1 <= s || hit.0 >= e) {
            taken.push(hit);
        }
    }
    taken.sort_by_key(|&(start, _, _)| start);
    taken
}

/// A span that is already a marker with this label.
fn is_marker(span: &str, label: &str) -> bool {
    span.strip_prefix(MARKER).and_then(|s| s.strip_suffix(']')) == Some(label)
}

/// The span to hide and its label, or the offset to rescan from when the candidate is not a secret.
fn classify(rules: &Rules, text: &str, c: &Captures<'_>) -> Result<(usize, usize, &'static str), usize> {
    for (i, &(whole, value)) in rules.shapes.iter().enumerate() {
        if let Some(m) = c.get(whole) {
            let m = value.and_then(|v| c.get(v)).unwrap_or(m);
            if placeholder(m.as_str()) {
                return Err(m.start());
            }
            // `postgres://{user}:{password}@{host}` is a template; what stands in it is looked at once more.
            if let Some(url) = m.as_str().strip_suffix('@')
                && let Some(host) = url.find("//")
                && let Some((_, password)) = url[host..].split_once(':')
                && (filler(password) || format_slot(password))
            {
                return Err(m.start() + host);
            }
            return Ok((m.start(), m.end(), SHAPES[i].0));
        }
    }
    if let (Some(scheme), Some(v)) = (c.name("scheme"), c.name("av")) {
        let label =
            ["Authorization Credential", "Bearer Token"][usize::from(scheme.as_str().eq_ignore_ascii_case("bearer"))];
        return (!placeholder(v.as_str()))
            .then_some((v.start(), v.end(), label))
            .ok_or(v.start());
    }
    let (Some(key), Some(v)) = (c.name("fk"), c.name("fv")) else {
        return Err(c.get(0).map_or(0, |m| m.end()));
    };
    let escaped = v.as_str().starts_with('\\') && v.as_str().ends_with(['"', '\'']);
    let quoted = escaped || (v.len() >= 2 && v.as_str().starts_with(['"', '\'']));
    let (start, end) = if escaped {
        (v.end(), v.end() + escaped_end(&text[v.end()..], v.as_str()))
    } else {
        (v.start() + usize::from(quoted), v.end() - usize::from(quoted))
    };
    let value = &text[start..end];
    // A marker, a shell reference or a placeholder is not a value: leave the text as written. Nor is what follows a path
    // separator (`Token::new()`): 77 % of all markers were Rust paths.
    let path = value.starts_with(':') && text[..start].ends_with(':');
    if placeholder(value) || format_slot(value) || path || not_a_secret_key(key.as_str()) {
        return Err(v.start());
    }
    // A credential that starts here and runs past the value (a PEM block, `SG.x.y`) is hidden whole.
    let shape_end = rules.shape_at.find(&text[start..]).map(|m| start + m.end());
    // What stands in quotes is a text, however much it looks like code: `"Summer.Holiday2024"` is no method call.
    let code = if quoted {
        own_name(key.as_str(), value)
    } else {
        rules.code.is_match(value) || code_word(rules, key.as_str(), value)
    };
    let literal = shape_end.is_some() || (value.len() >= MIN_VALUE_LENGTH && !code);
    if !literal {
        return Err(v.start());
    }
    let end = shape_end.map_or(end, |e| e.max(end));
    let k = key.as_str().to_ascii_lowercase();
    let aws = matches!(
        k.as_str(),
        "secret_access_key" | "aws_secret_access_key" | "secretaccesskey"
    );
    // A 40-character value under a `CF_*` or `CLOUDFLARE_*` name is a Cloudflare API token, whatever the name ends in.
    let cloudflare = value.len() == 40 && (k.starts_with("cf_") || k.starts_with("cloudflare_"));
    let label = if cloudflare {
        "cloudflare-token-pattern"
    } else {
        ["Generic Password Field", "AWS Secret Key"][usize::from(aws)]
    };
    Ok((start, end, label))
}

/// A key that ends in a secret word and names no secret: a rate (`KV_BYTES_PER_TOKEN`), sudo's `NOPASSWD:` tag.
fn not_a_secret_key(key: &str) -> bool {
    let key = key.to_ascii_uppercase();
    key.ends_with("PER_TOKEN") || key == "NOPASSWD"
}

/// A value that is a word of source code, by its closing punctuation: a reference (`token: &Secret)`), or a plain name that
/// is made of words (`token = next_token;`) or repeats the key's (`password=password,`). Without that punctuation, or with a
/// digit, it may be a password: it is hidden.
fn code_word(rules: &Rules, key: &str, value: &str) -> bool {
    let word = value.trim_end_matches([',', ';', ')', ']', '}']);
    let named = word.starts_with('&') || word.contains('_') || key.to_ascii_lowercase().ends_with(word);
    named && rules.code_word.is_match(value)
}

/// The name of a field and not its value: `"access_token": "response.access_token"`. Only words, and the last one is the key.
fn own_name(key: &str, value: &str) -> bool {
    let words = value
        .bytes()
        .all(|b| b.is_ascii_alphabetic() || matches!(b, b'.' | b'_'));
    words
        && value
            .rsplit_once('.')
            .is_some_and(|(_, last)| !last.is_empty() && key.to_ascii_lowercase().ends_with(&last.to_ascii_lowercase()))
}

/// A slot of a format string or a template: `{password}`, `{}`, `{{token}}`, `{token:?}`. A digit or a capital may be a password.
fn format_slot(value: &str) -> bool {
    let value = value.trim_end_matches([',', ';', ')', ']']);
    value
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .is_some_and(|name| {
            name.bytes()
                .all(|b| b.is_ascii_lowercase() || matches!(b, b'_' | b':' | b'?' | b'#' | b'{' | b'}'))
        })
}

/// Where the value behind the escaped quote `open` (`\"`, `\\\"`) ends: before the first quote with as many backslashes, or
/// with one more (the end of the string around it); a quote inside the value has at least two more. Else at the end of the line.
fn escaped_end(rest: &str, open: &str) -> usize {
    let mut slashes = 0;
    for (at, c) in rest.char_indices() {
        match c {
            '\\' => slashes += 1,
            '\r' | '\n' => return at,
            c if open.ends_with(c) && slashes <= open.len() => return at - slashes,
            _ => slashes = 0,
        }
    }
    rest.len()
}

/// A gitleaks match whose value is only a shell reference or a run of filler (`$TOKEN`, `${TOKEN}`, `${TOKEN:-x}`, `$(cmd)`,
/// `xxxxxxxx`, `********`). The whole value must be the reference: a `$` that starts a secret (`$rd~...`, a bcrypt hash
/// `$2a$10$...`) is a value. Narrower than [`placeholder`]: a value that starts with `%`, `<` or a backtick may be a real
/// secret, and gitleaks' own allowlists already drop the templates.
fn filler(value: &str) -> bool {
    shell_reference(value)
        || (value.len() >= 3 && (value.bytes().all(|b| b == b'x') || value.bytes().all(|b| b == b'*')))
}

/// `$NAME`, `${NAME}`, `${NAME:-...}` or `$(...)`, with nothing else after the `$`.
fn shell_reference(value: &str) -> bool {
    if let Some(inner) = value.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        let name_len = inner
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        let (name, rest) = inner.split_at(name_len);
        return is_name(name) && (rest.is_empty() || rest.starts_with(":-"));
    }
    if let Some(command) = value.strip_prefix("$(") {
        return command.ends_with(')');
    }
    value.strip_prefix('$').is_some_and(is_name)
}

/// A shell variable name: `[A-Za-z_][A-Za-z0-9_]*`.
fn is_name(s: &str) -> bool {
    let mut bytes = s.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `$NAME`, `${...}` and `$(...)` stand for a value; so does any other shell reference or obvious placeholder:
/// `` `cmd` ``, `<token>`, `%NAME%`, a run of `x` or `*`, and a marker this pass already wrote. None of them is a
/// secret, and redacting one would rewrite the command that holds it (`Bearer $(secret get NAME)` would lose `$(`).
fn placeholder(value: &str) -> bool {
    if let Some(rest) = value.strip_prefix('$') {
        return rest.starts_with(['{', '('])
            || (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
    }
    value.starts_with(['`', '<', '%'])
        || value.starts_with(MARKER)
        || (value.len() >= 3 && (value.bytes().all(|b| b == b'x') || value.bytes().all(|b| b == b'*')))
}

/// Whether the match at `at` is a part of a marker's label. Only of a label that this redactor writes: any other text between
/// `[REDACTED:` and `]` may have been put there to show the value.
fn inside_marker(text: &str, at: Range<usize>, names: &[String]) -> bool {
    let mut from = at.start.saturating_sub(MARKER_WINDOW);
    while !text.is_char_boundary(from) {
        from += 1;
    }
    let Some(open) = text[from..at.start].rfind(MARKER) else {
        return false;
    };
    let label = from + open + MARKER.len();
    let close = text.as_bytes()[label..]
        .iter()
        .take(MARKER_WINDOW)
        .position(|&b| b == b']');
    close.is_some_and(|close| at.end <= label + close && is_label(&text[label..label + close], names))
}

/// A label that a marker of this redactor can have.
fn is_label(label: &str, names: &[String]) -> bool {
    names.iter().any(|name| name == label)
        || SHAPES.iter().any(|(shape, _)| *shape == label)
        || FIELD_LABELS.contains(&label)
        || gitleaks::Gitleaks::get().has_rule(label)
}

fn push_marker(out: &mut String, label: &str) {
    out.push_str(MARKER);
    out.push_str(label);
    out.push(']');
}

/// `out` is empty exactly when no marker was written.
fn finish(text: &str, mut out: String, last: usize) -> Cow<'_, str> {
    if out.is_empty() {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[last..]);
    Cow::Owned(out)
}

fn secret_name(name: &str) -> bool {
    // An author is not an authorization (`GIT_AUTHOR_NAME`, `XAUTHORITY`).
    let up = name
        .to_ascii_uppercase()
        .replace("AUTHORIZATION", "AUTH")
        .replace("AUTHOR", "");
    // `DB_PASS`, `MYSQL_PWD`: only as the last part, so not `BYPASS`, `COMPASS_HOME` or the shell's own `PWD`, `OLDPWD`.
    let last = up.rsplit(['_', '-', '.']).next().unwrap_or_default();
    if last == "PASS" || (last == "PWD" && up.len() > last.len()) {
        return true;
    }
    [
        "KEY",
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "PASSPHRASE",
        "CREDENTIAL",
        "AUTH",
    ]
    .iter()
    .any(|w| up.contains(w))
}

/// The process's environment as `(name, value)`, the entries that are not valid Unicode left out.
pub fn env_pairs() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// The secret environment entries (see [`secret_name`]) as `(name, value)`.
pub fn env_secrets() -> Vec<(String, String)> {
    env_pairs().into_iter().filter(|(k, _)| secret_name(k)).collect()
}

/// `$HOME` (or `%USERPROFILE%`); empty when neither is set.
pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map_or_else(PathBuf::new, PathBuf::from)
}

/// The secret `(name, value)` entries of every file in `files`; see [`file_entries`].
pub fn file_secrets(files: &[PathBuf]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for file in files {
        file_entries(file, &mut out);
    }
    out
}

/// The credential files of a session in `cwd` under `home`: `.env*` files in `cwd` and in its parents up to the repo
/// root (the first directory holding `.git`; only `cwd` when there is none), minus templates (`.env.example`), then the
/// files the Node spidair reads from `home` (none when `home` is empty). Missing files are skipped when read.
pub fn credential_files(cwd: &Path, home: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for dir in cwd.ancestors() {
        dirs.push(dir);
        if dir.join(".git").exists() {
            break;
        }
    }
    if !dirs.last().is_some_and(|d| d.join(".git").exists()) {
        dirs = vec![cwd];
    }
    let mut files = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(".env") && !TEMPLATES.contains(&name.as_ref()) {
                files.push(entry.path());
            }
        }
    }
    files.sort();
    if !home.as_os_str().is_empty() {
        files.extend(
            [
                ".omp/agent/.env",
                ".npmrc",
                ".config/spidair/agent/auth.json",
                ".config/spidair/agent/models.json",
            ]
            .map(|r| home.join(r)),
        );
    }
    files
}

/// The credential file names of a referenced directory, besides its `.env*` files (see [`referenced_credential_files`]).
const CREDENTIAL_NAMES: [&str; 6] = [
    ".npmrc",
    ".pypirc",
    ".netrc",
    ".git-credentials",
    "credentials",
    "credentials.json",
];

/// The credential files of the directories a tool call names (see `referenced_dirs`): the `.env*` files, minus
/// templates, and the [`CREDENTIAL_NAMES`] files of each directory and of its parents up to the nearest repo root (a
/// directory with `.git`) or `home`, both included. A directory with neither above it is read alone. Missing files are
/// skipped when read.
pub fn referenced_credential_files(dirs: &[PathBuf], home: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = dirs
        .iter()
        .flat_map(|dir| scope(dir, home))
        .flat_map(credential_names_in)
        .collect();
    files.sort();
    files.dedup();
    files
}

/// `dir`, then its parents up to and including the nearest repo root or `home`. Without one, only `dir`.
fn scope<'a>(dir: &'a Path, home: &Path) -> Vec<&'a Path> {
    let mut up = Vec::new();
    for ancestor in dir.ancestors() {
        up.push(ancestor);
        if ancestor.join(".git").exists() || (!home.as_os_str().is_empty() && ancestor == home) {
            return up;
        }
    }
    vec![dir]
}

/// The `.env*` files (minus templates) and the [`CREDENTIAL_NAMES`] files directly in `dir`.
fn credential_names_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            (name.starts_with(".env") && !TEMPLATES.contains(&name.as_ref()))
                || CREDENTIAL_NAMES.contains(&name.as_ref())
        })
        .map(|entry| entry.path())
        .collect()
}

/// Secret entries of one dotenv-style or JSON file, appended to `out`.
fn file_entries(file: &Path, out: &mut Vec<(String, String)>) {
    let small = std::fs::metadata(file).is_ok_and(|m| m.is_file() && m.len() <= FILE_MAX);
    let Some(text) = small.then(|| std::fs::read_to_string(file).ok()).flatten() else {
        return;
    };
    if text.trim_start().starts_with('{')
        && let Ok(json) = serde_json::from_str(&text)
    {
        let base = file.file_name().unwrap_or_default().to_string_lossy();
        return json_entries(&json, &format!("{base}:"), false, out);
    }
    match file.file_name().and_then(|name| name.to_str()) {
        Some(".netrc") => return netrc_entries(&text, out),
        Some(".git-credentials") => return git_credential_entries(&text, out),
        _ => {}
    }
    for line in text.lines() {
        let line = line.trim();
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.starts_with(['#', ';']) || !secret_name(key) {
            continue;
        }
        for value in assigned_values(value.trim()) {
            if value.len() >= MIN_VALUE_LENGTH {
                out.push((key.to_owned(), value.to_owned()));
            }
        }
    }
}

/// `machine <host> login <user> password <password>`, on one line or on several.
fn netrc_entries(text: &str, out: &mut Vec<(String, String)>) {
    let mut words = text.split_whitespace();
    while let Some(word) = words.next() {
        if word == "password"
            && let Some(value) = words.next()
            && value.len() >= MIN_VALUE_LENGTH
        {
            out.push((".netrc:password".to_owned(), value.trim_matches('"').to_owned()));
        }
    }
}

/// `https://<user>:<password>@<host>`, one on a line, with what is special in a URL as `%40`: the value is known both ways.
/// GitHub also takes the token as the user.
fn git_credential_entries(text: &str, out: &mut Vec<(String, String)>) {
    for line in text.lines() {
        let login = line
            .split_once("://")
            .and_then(|(_, rest)| rest.rsplit_once('@'))
            .and_then(|(login, _)| login.split_once(':'));
        let Some((user, password)) = login else {
            continue;
        };
        let value = if password == "x-oauth-basic" { user } else { password };
        for value in [value.to_owned(), url_decoded(value)] {
            if value.len() >= MIN_VALUE_LENGTH && !out.iter().any(|(_, known)| *known == value) {
                out.push((".git-credentials:password".to_owned(), value));
            }
        }
    }
}

/// What a program may read from the right side of a dotenv line: the value without its quotes and without a comment after
/// it. The programs do not agree about ` #` inside a value, so the whole text is one of the answers too.
fn assigned_values(text: &str) -> Vec<&str> {
    let quote = text.chars().next().filter(|q| matches!(q, '"' | '\''));
    let whole = quote.and_then(|q| text[1..].strip_suffix(q)).unwrap_or(text);
    let cut = match quote {
        Some(q) => text[1..]
            .match_indices(q)
            .find(|&(at, _)| !text[1..][..at].ends_with('\\'))
            .map(|(at, _)| &text[1..][..at]),
        None => text
            .match_indices('#')
            .find(|&(at, _)| text[..at].ends_with([' ', '\t']))
            .map(|(at, _)| text[..at].trim_end()),
    };
    let mut values = vec![whole];
    values.extend(cut.filter(|&cut| cut != whole));
    values
}

/// String leaves under a secret-named key. Env-var references (`OPENAI_API_KEY`) and `!command` resolvers are
/// not values.
fn json_entries(value: &serde_json::Value, path: &str, secret: bool, out: &mut Vec<(String, String)>) {
    let sep = if path.ends_with(':') { "" } else { "." };
    match value {
        serde_json::Value::String(s) => {
            let env_ref = s
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                && ["_KEY", "_TOKEN", "_SECRET"].iter().any(|t| s.ends_with(t));
            if secret && s.len() >= MIN_VALUE_LENGTH && !env_ref && !s.starts_with('!') {
                out.push((path.to_owned(), s.clone()));
            }
        }
        serde_json::Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                json_entries(v, &format!("{path}{sep}{i}"), secret, out);
            }
        }
        serde_json::Value::Object(map) => {
            // An OAuth login: `{"type": "oauth", "access": "...", "refresh": "...", "expires": n}`.
            let oauth = map.contains_key("refresh") || map.get("type").is_some_and(|t| t == "oauth");
            for (k, v) in map {
                let token = oauth && matches!(k.as_str(), "access" | "refresh");
                json_entries(v, &format!("{path}{sep}{k}"), secret || token || secret_name(k), out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    // Every value here is fake and built at run time, so no token shape sits in the source.
    fn fill(prefix: &str, n: usize, set: &str) -> String {
        let s: String = set.chars().cycle().take(n).collect();
        format!("{prefix}{s}")
    }
    const ALNUM: &str = "aB3cD4eF5gH6";
    const HEX: &str = "0a1b2c3d4e5f";
    const UPPER: &str = "ABCDEFGHJK234567";
    const SECRET: &str = "FAKE_OMNI_KEY_0001";
    const PW: &str = "password";

    fn jwt() -> String {
        format!(
            "{}.{}.{}",
            fill("eyJ", 10, ALNUM),
            fill("", 10, ALNUM),
            fill("", 10, ALNUM)
        )
    }

    fn pem() -> String {
        let kind = "RSA PRIVATE";
        format!("-----BEGIN {kind} KEY-----\nMIIfakefake\n-----END {kind} KEY-----")
    }

    fn shape_samples() -> Vec<(&'static str, String)> {
        vec![
            ("sk-key-pattern", fill("sk-ant-", 30, ALNUM)),
            ("github-token-pattern", fill("ghp_", 36, ALNUM)),
            ("github-token-pattern", fill("github_pat_", 22, ALNUM)),
            ("npm-token-pattern", fill("npm_", 36, ALNUM)),
            ("aws-access-key-pattern", fill("AKIA", 16, UPPER)),
            ("slack-token-pattern", fill("xoxb-", 12, ALNUM)),
            ("jwt-pattern", jwt()),
            ("pem-private-key-pattern", pem()),
            ("bearer-token-pattern", fill("Bearer ", 24, ALNUM)),
            ("Stripe Live Key", fill("sk_live_", 24, ALNUM)),
            ("Stripe Test Key", fill("sk_test_", 24, ALNUM)),
            ("Stripe Restricted Key", fill("rk_live_", 24, ALNUM)),
            ("Stripe Webhook Secret", fill("whsec_", 24, ALNUM)),
            ("Slack Token", fill("xoxs-", 24, ALNUM)),
            ("GitLab Token", fill("glpat-", 24, ALNUM)),
            ("Google API Key", fill("AIza", 35, ALNUM)),
            (
                "SendGrid API Key",
                format!("{}.{}", fill("SG.", 16, ALNUM), fill("", 32, ALNUM)),
            ),
            ("Hugging Face Token", fill("hf_", 30, ALNUM)),
            ("Groq API Key", fill("gsk_", 24, ALNUM)),
            ("xAI API Key", fill("xai-", 24, ALNUM)),
            ("Tavily API Key", fill("tvly-", 24, ALNUM)),
            ("Brave API Key", fill("BSA", 24, UPPER)),
            ("Firecrawl API Key", fill("fc-", 32, HEX)),
            ("DigitalOcean Token", fill("dop_v1_", 64, HEX)),
            ("Supabase Token", fill("sbp_", 40, HEX)),
            ("cloudflare-token-pattern", fill("cfut_", 24, ALNUM)),
            ("cloudflare-token-pattern", fill("cfat_", 24, ALNUM)),
            (
                "Connection String with Password",
                format!("{}@", fill("postgres://app:", 10, ALNUM)),
            ),
        ]
    }

    #[test]
    fn every_shape_gets_its_label() {
        let r = Redactor::new([]);
        for (label, token) in shape_samples() {
            assert_eq!(
                r.redact(&format!("x {token} y")),
                format!("x [REDACTED:{label}] y"),
                "{label}"
            );
        }
        let phrase = fill("the password is ", 14, ALNUM);
        assert_eq!(r.redact(&phrase), "the password is [REDACTED:Generic Secret Phrase]");
        let open = pem().replace("\n-----END RSA PRIVATE KEY-----", "\nmore");
        assert_eq!(
            r.redact(&format!("x {open}")),
            "x [REDACTED:pem-private-key-pattern]",
            "no END: to the end"
        );
    }

    #[test]
    fn redaction_chain_cases() {
        let r = Redactor::new([("OMNIROUTE_API_KEY".to_owned(), SECRET.to_owned())]);
        let token = fill("sk-ant-", 30, ALNUM);
        assert_eq!(
            r.redact(&format!("key {SECRET} and token {token} done")),
            "key [REDACTED:OMNIROUTE_API_KEY] and token [REDACTED:sk-key-pattern] done"
        );
        let field = format!("OMNIROUTE_API_KEY={SECRET}");
        // The known value is redacted first, under its own name. A marker this pass finds is left as written, so the
        // precise label survives instead of a generic one.
        assert_eq!(r.redact(&field), "OMNIROUTE_API_KEY=[REDACTED:OMNIROUTE_API_KEY]");
        let yaml = format!("api_key: {token}");
        assert_eq!(r.redact(&yaml), "api_key: [REDACTED:Generic Password Field]");
    }

    #[test]
    fn a_second_pass_changes_nothing() {
        let r = Redactor::new([("OMNIROUTE_API_KEY".to_owned(), SECRET.to_owned())]);
        let auth = format!("Authorization: {} {SECRET}", "Bearer");
        let mut text = format!("key {SECRET}\nOMNIROUTE_API_KEY={SECRET}\n{auth}\n");
        for (_, token) in shape_samples() {
            writeln!(text, "value {token} and {PW}={token}").unwrap();
        }
        let once = r.redact(&text).into_owned();
        assert!(!once.contains(SECRET));
        assert!(matches!(r.redact(&once), Cow::Borrowed(_)), "second pass:\n{once}");
    }

    #[test]
    fn field_keys() {
        let r = Redactor::new([]);
        let value = fill("v", 11, ALNUM);
        let cases = [
            (
                format!("pass{}={value}", "word"),
                "password=[REDACTED:Generic Password Field]".to_owned(),
            ),
            (
                format!(r#"{{"api_{}": "{value}", "n": 1}}"#, "key"),
                r#"{"api_key": "[REDACTED:Generic Password Field]", "n": 1}"#.to_owned(),
            ),
            (
                format!("export DB_PASS{}='{value}'", "WORD"),
                "export DB_PASSWORD='[REDACTED:Generic Password Field]'".to_owned(),
            ),
            (
                format!("aws_secret_access_{} = {value}", "key"),
                "aws_secret_access_key = [REDACTED:AWS Secret Key]".to_owned(),
            ),
            // A marker this pass finds is left as it is: it already hides a value, and rewriting it would change
            // text the model wrote (a header in a test fixture) for nothing.
            (
                format!("Authorization: {} [REDACTED:X]", "Bearer"),
                "Authorization: Bearer [REDACTED:X]".to_owned(),
            ),
            (
                format!("authorization: {} {value}", "Basic"),
                "authorization: Basic [REDACTED:Authorization Credential]".to_owned(),
            ),
            (
                format!("tok{}=[REDACTED:sk-key-pattern]tail", "en"),
                "token=[REDACTED:sk-key-pattern]tail".to_owned(),
            ),
        ];
        for (input, want) in cases {
            assert_eq!(r.redact(&input), want, "{input}");
        }
    }

    #[test]
    fn placeholders_code_and_short_values_stay() {
        let r = Redactor::new([]);
        let bearer = format!("Authorization: {} $TOKEN", "Bearer");
        for text in [
            "token=$TOKEN",
            "token: ${API_TOKEN}",
            "secret=$(pass show x)",
            "password = get_password();",
            "api_key: Option<String>,",
            "let t = cfg.api_key.clone();",
            "password=short",
            "max_tokens: 4096",
            bearer.as_str(),
            "password is short",
            "plain text, ümlauts and 日本語 too",
        ] {
            assert!(matches!(r.redact(text), Cow::Borrowed(_)), "{text}");
        }
        assert_eq!(
            r.redact(&format!("token={}", jwt())),
            "token=[REDACTED:Generic Password Field]",
            "shape at the value"
        );
        let call = format!("token=cfg.get({})", fill("sk-", 24, ALNUM));
        assert_eq!(
            r.redact(&call),
            "token=cfg.get([REDACTED:sk-key-pattern])",
            "rescan after a rejected field"
        );
    }

    // A Cloudflare API token is 40 characters; a token assigned to a CF_/CLOUDFLARE_ name is one even without a
    // prefix. Only the value is hidden, so the assignment still reads as an assignment.
    #[test]
    fn cloudflare_tokens() {
        let r = Redactor::new([]);
        let api = fill("", 40, ALNUM);
        assert_eq!(
            r.redact(&format!("export CF_API_TOKEN={api}")),
            "export CF_API_TOKEN=[REDACTED:cloudflare-token-pattern]"
        );
        assert_eq!(
            r.redact(&format!("CLOUDFLARE_API_TOKEN={api} cargo test")),
            "CLOUDFLARE_API_TOKEN=[REDACTED:cloudflare-token-pattern] cargo test"
        );
        let account = format!("CF_ACCOUNT={api}");
        assert_eq!(
            r.redact(&account),
            "CF_ACCOUNT=[REDACTED:cloudflare-token-pattern]",
            "the name needs no secret word of its own"
        );
        for kept in [
            "CF_API_TOKEN=$CF_TOKEN cargo test".to_owned(),
            "CLOUDFLARE_API_TOKEN=<token> cargo test".to_owned(),
            format!("CLOUDFLARE_API_TOKEN={}", fill("", 40, "x")),
            format!("CF_ACCOUNT={}", fill("", 40, "*")),
        ] {
            assert!(matches!(r.redact(&kept), Cow::Borrowed(_)), "{kept}");
        }
    }

    // A value that names a variable or runs a command is not a credential. Redacting it used to rewrite a command
    // that runs: a header in a fixture lost its `$(` and its closing quote, and the model then re-sent the marker.
    #[test]
    fn shell_references_and_placeholders_stay_inside_a_command() {
        let r = Redactor::new([]);
        let end = "https://example.invalid\"";
        let header = |value: &str| format!("curl -H \"Authorization: {} {value}\" {end}", "Bearer", end = end);
        let kept = [
            "Authorization: token $TOKEN".to_owned(),
            header("$TOKEN"),
            // `$` is split from the rest so no shell reference sits in this source as one token.
            header("${T}"),
            header(&format!("{}(secret get NAME)", "$")),
            header(&format!("`cat {}`", "/run/x")),
            header("<token>"),
            header("%NAME%"),
            format!("Authorization: {} [REDACTED:Bearer Token]\"", "Bearer"),
            "password=xxxxxxxxxxxxxxxx".to_owned(),
        ];
        for text in kept {
            assert!(matches!(r.redact(&text), Cow::Borrowed(_)), "{text}");
        }
        // A literal value is still hidden, and the quote that closes the header stays.
        let literal = header(&fill("", 24, ALNUM));
        assert_eq!(
            r.redact(&literal),
            format!(
                "curl -H \"Authorization: {} [REDACTED:Bearer Token]\" {end}",
                "Bearer",
                end = end
            )
        );
        // The marker replaces the value only, so the quote that closes the header is still there.
        let quoted = format!("curl -H \"Authorization: {} {}\"", "Bearer", fill("", 24, ALNUM));
        assert_eq!(
            r.redact(&quoted),
            format!("curl -H \"Authorization: {} [REDACTED:Bearer Token]\"", "Bearer")
        );
    }

    #[test]
    fn known_values_and_their_encodings() {
        let quoted = "pa\"ss/w0rd+x".to_owned();
        let r = Redactor::new([
            ("FIRST".to_owned(), "dup-value-123".to_owned()),
            ("SECOND".to_owned(), "dup-value-123".to_owned()),
            ("SHORT".to_owned(), "abc".to_owned()),
            ("QUOTED".to_owned(), quoted.clone()),
            ("WORD".to_owned(), "Password".to_owned()),
        ]);
        assert_eq!(r.redact("a dup-value-123 b"), "a [REDACTED:FIRST] b");
        assert!(matches!(r.redact("abc"), Cow::Borrowed(_)));
        let forms = value_forms(&quoted);
        assert!(forms.contains(&"cGEic3MvdzByZCt4".to_owned()), "base64");
        assert!(forms.contains(&"pa%22ss%2Fw0rd%2Bx".to_owned()), "url-encoded");
        assert!(forms.contains(&"pa\\\"ss/w0rd+x".to_owned()), "json-escaped");
        for form in forms {
            assert_eq!(r.redact(&format!("<{form}>")), "<[REDACTED:QUOTED]>", "{form}");
        }
        assert_eq!(
            value_forms("ab").iter().filter(|f| f.ends_with('=')).count(),
            1,
            "std base64 pads, url-safe does not"
        );
        assert!(
            matches!(r.redact("[REDACTED:Generic Password Field]"), Cow::Borrowed(_)),
            "inside a marker"
        );
        assert_eq!(r.redact("Password ok"), "[REDACTED:WORD] ok");
    }

    #[test]
    fn sources_env_and_files() {
        let dir = tempfile::tempdir().unwrap();
        let env_file = dir.path().join(".env");
        let dotenv = "# comment\nexport GH_TOKEN=\"gh-fake-0003\"\nNAME=not-a-secret-1\nX_TOKEN='short'\n;API_KEY=commented1\n//reg/:_authToken=cks-cpdf-2245\n";
        std::fs::write(&env_file, dotenv).unwrap();
        let auth = dir.path().join("auth.json");
        let json = r#"{"anthropic": {"type": "api_key", "key": "anth-fake-0005"}, "ref": {"apiKey": "OPENAI_API_KEY"},
               "cmd": {"token": "!pass show x"}, "list": {"tokens": ["tok-fake-0006"]}, "n": {"secret": 12345678}}"#;
        std::fs::write(&auth, json).unwrap();
        let big = dir.path().join("big.env");
        std::fs::write(&big, format!("BIG_TOKEN=btj-nbbr-3502\n{}", "#\n".repeat(600_000))).unwrap();
        let env = [
            ("OMNI_API_KEY", "omni-fake-0001"),
            ("PATH", "/usr/bin:/bin"),
            ("X_SECRET", "short"),
        ];
        let files = [env_file, auth, big, dir.path().join("missing.env")];
        let r = Redactor::from_sources(env.map(|(k, v)| (k.to_owned(), v.to_owned())), &files);
        let text = "omni-fake-0001 gh-fake-0003 not-a-secret-1 cks-cpdf-2245 anth-fake-0005 OPENAI_API_KEY \
                    tok-fake-0006 btj-nbbr-3502 /usr/bin:/bin";
        assert_eq!(
            r.redact(text),
            "[REDACTED:OMNI_API_KEY] [REDACTED:GH_TOKEN] not-a-secret-1 [REDACTED://reg/:_authToken] \
             [REDACTED:auth.json:anthropic.key] OPENAI_API_KEY [REDACTED:auth.json:list.tokens.0] btj-nbbr-3502 /usr/bin:/bin"
        );
    }

    // A `.env` of a few KiB is normal, not oversized: the cap is 1 MiB, and a smaller one would drop the credentials
    // of every file with a long comment header.
    #[test]
    fn a_few_kib_credential_file_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let env_file = dir.path().join(".env");
        let secret = "env-file-fake-0011";
        let mut text = format!("GITHUB_TOKEN={secret}\n");
        while text.len() < 4096 {
            text.push_str("# a comment line that makes the file a realistic size\n");
        }
        std::fs::write(&env_file, text).unwrap();
        let r = Redactor::from_sources(Vec::<(String, String)>::new(), &[env_file]);
        assert_eq!(r.redact(&format!("token {secret}")), "token [REDACTED:GITHUB_TOKEN]");
    }

    #[test]
    fn file_values_are_secret_unless_they_are_env_names() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("auth.json");
        std::fs::write(
            &file,
            r#"{"password":"PCUNOK1BDCTPC","api_key":"OPENAI_API_KEY","token":"lower_case_suffix_KEY"}"#, // gitleaks:allow (fake test values: a credential file the guard learns from)
        )
        .unwrap();
        let r = Redactor::from_sources([], &[file]);
        assert_eq!(
            r.redact("pw PCUNOK1BDCTPC and lower_case_suffix_KEY and OPENAI_API_KEY"),
            "pw [REDACTED:auth.json:password] and [REDACTED:auth.json:token] and OPENAI_API_KEY"
        );
    }

    #[test]
    fn a_twenty_character_cf_token_is_a_generic_field() {
        let r = Redactor::new([]);
        assert_eq!(
            r.redact("CF_API_TOKEN=c3Tk2dVr8Ib2Zz1Tn1An"), // gitleaks:allow: a test token shape, not a credential
            "CF_API_TOKEN=[REDACTED:Generic Password Field]"
        );
    }

    #[test]
    fn a_dotted_forty_character_cf_value_is_a_cloudflare_token() {
        // Not a shape (the `+`), so only the key rule at `classify` can label it. Built at run time, see `fill`.
        let r = Redactor::new([]);
        let mixed = "c3Tk2dVr8Ib2Zz1Tn1An";
        let value = format!("{}+{}", fill("", 20, mixed), fill("", 19, mixed));
        assert_eq!(
            r.redact(&format!("CF_API_TOKEN={value}")),
            "CF_API_TOKEN=[REDACTED:cloudflare-token-pattern]"
        );
    }

    #[test]
    fn a_forty_character_cf_assignment_is_a_cloudflare_token() {
        let r = Redactor::new([]);
        assert_eq!(
            r.redact("CF_API_TOKEN=y6Oq4hTs3As4Fz4Me4Xmf2Zq0zYp8Yw1Qi1Yt3Kb"), // gitleaks:allow: a test token shape, not a credential
            "CF_API_TOKEN=[REDACTED:cloudflare-token-pattern]"
        );
    }

    #[test]
    fn unmatched_quotes_stay_part_of_the_value() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".env");
        std::fs::write(&file, "API_KEY=\"fake-secret-99\n").unwrap();
        let r = Redactor::from_sources([], &[file]);
        assert_eq!(
            r.redact("\"fake-secret-99"),
            "[REDACTED:API_KEY]",
            "a lone quote is kept as written"
        );
        assert_eq!(r.redact("fake-secret-99"), "fake-secret-99");
    }

    #[test]
    #[cfg(unix)]
    fn only_regular_files_are_read_as_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("fifo.env");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        // Something writes a secret into the FIFO. A skipped FIFO is never opened, so the writer waits and the secret
        // stays unread; a FIFO that is read would redact it.
        let writer = fifo.clone();
        std::thread::spawn(move || std::fs::write(writer, "API_KEY=toff-hkbfw-oisi\n"));
        let r = Redactor::from_sources([], &[fifo]);
        assert_eq!(
            r.redact("toff-hkbfw-oisi"),
            "toff-hkbfw-oisi",
            "a FIFO is not a credential file"
        );
    }

    #[test]
    fn shell_references_and_placeholders_are_not_values() {
        let r = Redactor::new([]);
        for text in [
            "Authorization: Bearer $(secret get NAME)",
            "password=xxxxxxxx",
            "password=********",
        ] {
            assert!(matches!(r.redact(text), Cow::Borrowed(_)), "{text}");
        }
        assert_eq!(
            r.redact("password=$ecr3t-Pass9"),
            "password=[REDACTED:Generic Password Field]",
            "a secret that starts with $ is still a value"
        );
    }

    // A `$` starts a secret unless the whole value is a shell reference. These values are hidden by the gitleaks layer
    // alone: the field rule does not match the `<add key=... value=...>` form.
    #[test]
    fn dollar_prefixed_secret_after_a_key_is_hidden() {
        let r = Redactor::new([]);
        let secret = "$rd~hk1hQ7zPq2LmX9vB";
        let text = format!("<add key=\"password\" value=\"{secret}\"/>");
        assert!(!r.redact(&text).contains(secret), "{text}");
    }

    #[test]
    fn bcrypt_hash_after_a_key_is_hidden() {
        let r = Redactor::new([]);
        let hash = "$2b$12$R9h/cIPz0gi.URNNX3kh2OPST9/PgBkqquzi.Ss7KIUgO2t0jWMUW";
        for text in [
            format!("password={hash}"),
            format!("<add key=\"password\" value=\"{hash}\"/>"),
        ] {
            assert!(!r.redact(&text).contains(hash), "{text}");
        }
    }

    #[test]
    fn filler_is_a_whole_shell_reference_or_a_run() {
        for value in [
            "$TOKEN",
            "${TOKEN}",
            "${TOKEN:-x}",
            "$(pass show x)",
            "$_x1",
            "xxxxxxxx",
            "********",
        ] {
            assert!(filler(value), "{value}");
        }
        for value in [
            "$rd~hk1hQ7zPq2LmX9vB",
            "$2a$10$N9qo8uLOick",
            "$1abc",
            "${TOKEN",
            "${TOKEN}x",
            "$(pass show x",
            "$",
            "${}",
        ] {
            assert!(!filler(value), "{value}");
        }
    }

    #[test]
    fn shell_references_stay_as_written() {
        let r = Redactor::new([]);
        for text in ["password=$DB_PASS", "password=${TOKEN}"] {
            assert!(matches!(r.redact(text), Cow::Borrowed(_)), "{text}");
        }
    }

    #[test]
    fn url_and_json_forms_of_a_known_value_are_redacted() {
        let r = Redactor::new([
            ("SPACED".to_owned(), "pa ss word1".to_owned()),
            ("QUOTED".to_owned(), "a\"bcdefgh".to_owned()),
        ]);
        assert_eq!(r.redact("x pa%20ss%20word1 y"), "x [REDACTED:SPACED] y");
        assert_eq!(r.redact(r#"x a\"bcdefgh y"#), "x [REDACTED:QUOTED] y");
    }

    #[test]
    fn credential_file_up_to_one_mebibyte_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".env");
        std::fs::write(&file, format!("API_KEY=dljs-itjpy-9tyt\n{}", "#\n".repeat(2048))).unwrap();
        let r = Redactor::from_sources([], &[file]);
        assert_eq!(r.redact("dljs-itjpy-9tyt"), "[REDACTED:API_KEY]");
    }

    #[test]
    fn from_env_builds_and_leaves_clean_text_borrowed() {
        // The environment and the current directory belong to the process, so the check runs in a child of this binary.
        if std::env::var_os("SPIDAIR_FROM_ENV_CHILD").is_some() {
            let r = Redactor::from_env();
            assert!(matches!(r.redact("nothing to hide here"), Cow::Borrowed(_)));
            assert_eq!(
                r.redact("got fake-env-value-123 and fake-file-value-456"),
                "got [REDACTED:FAKE_SERVICE_API_KEY] and [REDACTED:FAKE_FILE_API_KEY]"
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let entry = ["FAKE_FILE_API_KEY", "fake-file-value-456"].join("=");
        std::fs::write(dir.path().join(".env"), entry).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "redact::tests::from_env_builds_and_leaves_clean_text_borrowed",
            ])
            .env("SPIDAIR_FROM_ENV_CHILD", "1")
            .env("FAKE_SERVICE_API_KEY", "fake-env-value-123")
            .env("HOME", dir.path())
            .env("USERPROFILE", dir.path())
            .current_dir(dir.path())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
    }

    /// 77 % of the markers in the operator's sessions were Rust paths, and 16 edits wrote a marker into a file.
    #[test]
    fn source_code_is_not_redacted() {
        let r = Redactor::from_sources([("GIT_AUTHOR_NAME".to_owned(), "Ada Example Lovelace".to_owned())], &[]);
        let key = |head: &str, tail: &str| format!("{head}{tail}");
        for text in [
            key("out.push(Line::styled(\"x\", theme.fg(Tok", "en::LeftParen)));"),
            key("let seen = secr", "et::Seen::default();"),
            key("tok", "en = next_token;"),
            key("connect(pass", "word=password, host=x)"),
            key("api_", "key: &str,"),
            key("format!(\"API_TOK", "EN={}\", value)"),
            key("fn set_bearer(req: &mut HttpRequest, tok", "en: &Secret) -> bool {"),
            key("CancelTok", "en::new()).await;"),
            key("KV_BYTES_PER_TOK", "EN = 123456789.5"),
            key("%wheel ALL=(ALL) NOPASS", "WD: /usr/bin/systemctl"),
            key("let tok", "en = format!(\"{a}{b}\");"),
            key("let tok", "en = vec![one, two];"),
            key("format!(\"pass", "word={password}\")"),
            key("api_tok", "en: {{ api_token }}"),
            key("tok", "en=\"{access_token}\""),
            key("format!(\"postgres://{user}:", "{password}@{host}/x\")"),
            key("psql postgres://app:", "$DB_LOGIN@db/x"),
            key("\"access_tok", "en\": \"response.access_token\","),
            "Copyright Ada Example Lovelace".to_owned(),
        ] {
            assert_eq!(r.redact(&text), text);
        }
    }

    /// The other side of `source_code_is_not_redacted`: what may be a password is still hidden.
    #[test]
    fn a_word_that_may_be_a_password_is_still_hidden() {
        let r = Redactor::new([]);
        let pass = |rest: &str| format!("pass{}{rest}", "word");
        for text in [
            pass(": correcthorse"),
            pass(":correct-horse9"),
            pass("=:correct-horse9"),
            pass(": correcthorse, user: x"),
            pass("=correct_horse"),
            pass("=correct-horse9;"),
            pass(" = summer_2026;"),
            pass("=\"correct_horse\","),
        ] {
            assert!(r.redact(&text).contains("[REDACTED:Generic"), "{text}");
        }
    }

    #[test]
    fn a_token_beside_the_slot_of_a_connection_string_is_hidden() {
        let r = Redactor::new([]);
        let url = |user: &str| format!("x https://{user}:{{password}}@git.example/x");
        assert_eq!(
            r.redact(&url(&fill("ghp_", 36, ALNUM))),
            url("[REDACTED:github-token-pattern]")
        );
        assert_eq!(r.redact(&url("me")), url("me"));
    }

    #[test]
    fn a_quoted_password_that_looks_like_code_is_hidden() {
        let r = Redactor::new([]);
        for (value, tail) in [
            ("correct.horse-battery", ","),
            ("Summer.Holiday2024", ""),
            ("hunter(2)hunter2", ";"),
            ("correct.horse", ""),
            ("std::horse", ""),
            ("{Hunter22}", ""),
        ] {
            for quote in ['"', '\''] {
                let line = |shown: &str| format!("pass{}: {quote}{shown}{quote}{tail}", "word");
                assert_eq!(
                    r.redact(&line(value)),
                    line("[REDACTED:Generic Password Field]"),
                    "{value}"
                );
            }
        }
        // A quote inside the value does not end it.
        let line = format!("{{\"pass{}\": \"ab\\\"cdefgh\", \"n\": 1}}", "word");
        let hidden = format!(
            "{{\"pass{}\": \"[REDACTED:Generic Password Field]\", \"n\": 1}}",
            "word"
        );
        assert_eq!(r.redact(&line), hidden);
        // What follows a path in single quotes is no part of it.
        let path = format!("tok{}='C:\\new\\' other=\"x\"", "en");
        assert!(r.redact(&path).ends_with("' other=\"x\""), "{}", r.redact(&path));
    }

    /// API logs, `docker inspect` and session files hold JSON as a string of other JSON, up to two levels deep here.
    #[test]
    fn a_field_inside_escaped_json_is_hidden() {
        let r = Redactor::new([]);
        let value = fill("v", 11, ALNUM);
        let marker = "[REDACTED:Generic Password Field]";
        for open in ["\\\"", "\\\\\\\""] {
            for (head, sep) in [("pass", ": "), ("pass", ":"), ("pass", "=")] {
                let line =
                    |shown: &str| format!("\"{{{open}{head}word{open}{sep}{open}{shown}{open}, {open}n{open}: 1}}\"");
                assert_eq!(r.redact(&line(&value)), line(marker));
            }
        }
        // A quote inside the value has more backslashes, and a value that is cut off is hidden to the end of its line.
        let line = |shown: &str| format!("{{\\\"pass{}\\\": \\\"{shown}\\\"}}", "word");
        assert_eq!(r.redact(&line("abcd\\\\\\\"efgh-1")), line(marker));
        let cut = format!("pass{}=\\\"{value}\nnext line", "word");
        assert_eq!(r.redact(&cut), format!("pass{}=\\\"{marker}\nnext line", "word"));
        // Cut off by the end of the string around it: what follows that is shown.
        let outer = |shown: &str| format!("\"pass{}=\\\"{shown}\\\\\" and more", "word");
        assert_eq!(r.redact(&outer(&value)), outer(marker));
        // The other quote does not end it either, and an empty value is none.
        assert_eq!(r.redact(&line("it's-a-secret")), line(marker));
        for text in [line(""), line("$TOKEN"), line("short")] {
            assert_eq!(r.redact(&text), text);
        }
    }

    /// Text that prints `[REDACTED:` around a secret does not show it.
    #[test]
    fn only_a_marker_of_ours_keeps_a_known_value() {
        let known = [
            ("DEPLOY".to_owned(), SECRET.to_owned()),
            ("PW".to_owned(), "Password".to_owned()),
        ];
        let r = Redactor::new(known);
        for text in [
            format!("[REDACTED: \n{SECRET}"),
            format!("[REDACTED:{SECRET}]"),
            format!("[REDACTED:DEPLOY {SECRET}]"),
            format!("[REDACTED:DEPLOY{SECRET}"),
            format!("[REDACTED:DEPLOY]{SECRET}]"),
        ] {
            let shown = r.redact(&text);
            assert!(
                !shown.contains(SECRET) && shown.contains("[REDACTED:DEPLOY]"),
                "{text}: {shown}"
            );
        }
        // A known value that is a word of a label leaves the label whole.
        for label in ["Generic Password Field", "Connection String with Password"] {
            let marker = format!("x [REDACTED:{label}] y");
            assert_eq!(r.redact(&marker), marker);
        }
        assert_eq!(
            r.redact("Password [REDACTED:Generic Password Field]"),
            "[REDACTED:PW] [REDACTED:Generic Password Field]"
        );
        let rule = Redactor::new([("KEY".to_owned(), "generic-api".to_owned())]);
        assert_eq!(rule.redact("[REDACTED:generic-api-key]"), "[REDACTED:generic-api-key]");
        let named = Redactor::new([("MY_DEPLOYMENT".to_owned(), "DEPLOYMENT".to_owned())]);
        assert_eq!(
            named.redact("DEPLOYMENT [REDACTED:MY_DEPLOYMENT]"),
            "[REDACTED:MY_DEPLOYMENT] [REDACTED:MY_DEPLOYMENT]"
        );
    }

    #[test]
    fn the_logins_of_netrc_and_git_credentials_are_known() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, text: String| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            file_secrets(&[path])
        };
        let entry = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let (one, two) = (fill("n1-", 9, ALNUM), fill("n2-", 9, ALNUM));
        assert_eq!(
            file(
                ".netrc",
                format!(
                    "machine a login me password {one}\nmachine b\n  login you\n  password \"{two}\"\nmachine c password short\n"
                )
            ),
            [entry(".netrc:password", &one), entry(".netrc:password", &two)]
        );
        let token = fill("t-", 12, ALNUM);
        let url = |login: String| format!("https://{login}@git.example\n");
        assert_eq!(
            file(
                ".git-credentials",
                [
                    url(format!("me:{one}")),
                    url("me:p%40ss%2Fword%".to_owned()),
                    url(format!("{token}:x-oauth-basic")),
                    url("only-a-user".to_owned())
                ]
                .concat()
            ),
            [&one, "p%40ss%2Fword%", "p@ss/word%", &token].map(|value| entry(".git-credentials:password", value))
        );
    }

    /// A field value that stops at a space can begin a longer credential; the scan then went on inside the hit, and the
    /// second hit made `redact` slice backwards: the tool result was lost, and a background job never ended.
    #[test]
    fn a_second_credential_inside_a_hit_does_not_panic() {
        let r = Redactor::new([]);
        let header = |value: &str| format!("X-Auth-Tok{}: {} {value}", "en", "Bearer");
        let marked = format!("X-Auth-Tok{}: [REDACTED:Generic Password Field]", "en");
        assert_eq!(r.redact(&header(&jwt())), marked);
        assert_eq!(r.redact(&header(&fill("ghp_", 36, ALNUM))), marked);
        let open = pem().replace("\n-----END RSA PRIVATE KEY-----", "");
        let listing = format!("private_{}: {open}\nNAME_TOK{}={}", "key", "EN", fill("v", 20, ALNUM));
        assert!(!r.redact(&listing).contains("MIIfake"));
    }

    /// Every pair of credential shapes, the first after each kind of field: the hits never overlap.
    #[test]
    fn hits_are_apart_and_in_order() {
        let samples = shape_samples();
        for key in [
            "",
            "X-Auth-Token: ",
            "X-Auth-Token: Bearer ",
            "private_key: ",
            "Authorization: Bearer ",
        ] {
            let pairs = samples
                .iter()
                .flat_map(|first| samples.iter().map(move |second| (first, second)));
            for ((first_label, first), (second_label, second)) in pairs {
                let found = hits(&format!("{key}{first} {second}\n"));
                let apart = found.windows(2).all(|pair| pair[0].1 <= pair[1].0);
                assert!(apart, "{key}{first_label}, {second_label}");
            }
        }
    }

    #[test]
    fn oauth_tokens_of_a_login_are_known_values() {
        let dir = tempfile::tempdir().unwrap();
        let auth = dir.path().join("auth.json");
        let (access, refresh) = (fill("ya", 30, "xyzw"), fill("1//0", 30, "pqrs"));
        let json = serde_json::json!({
            "google-antigravity": {"type": "oauth", "access": access, "refresh": refresh, "expires": 1},
            "notes": {"access": "public-read-only"},
        });
        std::fs::write(&auth, json.to_string()).unwrap();
        let r = Redactor::from_sources([], &[auth]);
        assert_eq!(
            r.redact(&format!("{access} {refresh} public-read-only")),
            "[REDACTED:auth.json:google-antigravity.access] [REDACTED:auth.json:google-antigravity.refresh] public-read-only"
        );
    }

    /// A login is told by its type or by its refresh entry: some programs write only one of them.
    #[test]
    fn a_login_is_known_by_its_type_or_its_refresh_entry() {
        let dir = tempfile::tempdir().unwrap();
        let auth = dir.path().join("auth.json");
        let value = |n: usize| fill("ya", 30, ["abcd", "efgh", "ijkm", "nopq"][n - 1]);
        let json = serde_json::json!({
            "a": {"type": "oauth", "access": value(1)},
            "b": {"refresh": value(2), "access": value(3)},
            "c": {"type": "api_key", "access": value(4)},
        });
        std::fs::write(&auth, json.to_string()).unwrap();
        let r = Redactor::from_sources([], &[auth]);
        for n in 1..=3 {
            assert!(
                r.redact(&format!("- {} -", value(n))).contains("[REDACTED:auth.json:"),
                "{n}"
            );
        }
        let open = format!("- {} -", value(4));
        assert_eq!(r.redact(&open), open, "no login");
    }

    #[test]
    fn a_dotenv_value_is_known_without_its_comment() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".env");
        let lines = [
            ("A", "summer-holiday-1 # prod"),
            ("B", "\"winter-holiday-2\" # \"prod\""),
            ("C", "'autumn-holiday-3'\t# prod"),
            ("D", "spring#holiday-4"),
            ("E", "\"es\\\"caped-5\" # x"),
            ("F", "with-a #hash-6"),
        ];
        let (mut text, name) = (String::new(), PW.to_uppercase());
        for (k, v) in lines {
            writeln!(text, "{k}_{name}={v}").unwrap();
        }
        std::fs::write(&file, text).unwrap();
        let r = Redactor::from_sources([], &[file]);
        for bare in [
            "summer-holiday-1",
            "winter-holiday-2",
            "autumn-holiday-3",
            "spring#holiday-4",
            "es\\\"caped-5",
            "with-a #hash-6",
        ] {
            assert!(r.redact(&format!("pw {bare}")).starts_with("pw [REDACTED:"), "{bare}");
        }
    }

    #[test]
    fn short_password_names_are_secret_names() {
        for name in [
            "DB_PASS",
            "SMTP_PASS",
            "MYSQL_PWD",
            "PASS",
            "SSH_PASSPHRASE",
            "db_pass",
            "PROXY_AUTHORIZATION",
        ] {
            assert!(secret_name(name), "{name}");
        }
        for name in [
            "PWD",
            "OLDPWD",
            "BYPASS",
            "COMPASS_HOME",
            "GIT_AUTHOR_NAME",
            "XAUTHORITY",
            "PATH",
        ] {
            assert!(!secret_name(name), "{name}");
        }
        let r = Redactor::new([]);
        let value = fill("v", 11, ALNUM);
        for (head, tail) in [("DB_", "PASS="), ("MYSQL_", "PWD="), ("pass", "phrase: ")] {
            assert_eq!(
                r.redact(&format!("{head}{tail}{value}")),
                format!("{head}{tail}[REDACTED:Generic Password Field]")
            );
        }
    }

    /// `cargo nextest run -p spidair-guard --run-ignored only --no-capture redact_10mb`
    #[test]
    #[ignore = "timing, run by hand"]
    fn redact_10mb() {
        let r = Redactor::new((0..50).map(|i| (format!("KEY_{i}"), format!("fake-known-value-{i:04}"))));
        let line = "2026-11-28 INFO request id=42 path=/v1/messages status=200 bytes=1234 took=12ms ok\n";
        let clean = line.repeat(10 * 1024 * 1024 / line.len());
        let mut mixed = clean.clone();
        for i in 0..1000 {
            writeln!(
                mixed,
                "fake-known-value-{:04} {} {PW}=abcdefgh{i}",
                i % 50,
                fill("ghp_", 36, ALNUM)
            )
            .unwrap();
        }
        for (name, text) in [("clean", &clean), ("mixed", &mixed)] {
            let t = std::time::Instant::now();
            let out = r.redact(text);
            let changed = matches!(out, Cow::Owned(_));
            eprintln!(
                "{name}: {} MB in {:?}, changed {changed}",
                text.len() / 1_000_000,
                t.elapsed()
            );
            assert_eq!(changed, name == "mixed");
            assert!(!out.contains("fake-known-value-") && !out.contains("ghp_"), "{name}");
        }
    }
}
