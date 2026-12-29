//! The speech text pass (design 8.3, rules 1 to 9; VM-34, VM-35).
//!
//! The pass turns a text into words for the ear: code, tables, links, paths, versions, times and numbers become
//! spoken forms, and what is left is plain letters and sentence marks. The output has no shape that the speech gate
//! of docs/VOICE.md rejects (the fuzz test checks it).

/// Most sentences spoken for one answer (rule 9). Six since the whole reply is what is spoken (2026-12-22).
pub const MAX_SENTENCES: usize = 6;
/// Most characters spoken for one answer, sentence marks and spaces included (rule 9).
pub const MAX_CHARS: usize = 600;

const FENCE_TEXT: &str = "see the code on screen.";
const TABLE_TEXT: &str = "a table, see the screen.";
const LINK_TEXT: &str = "a link";
const ADDRESS_TEXT: &str = "an address, see the screen";
const LONG_NUMBER: &str = "a long number, see the screen";
const ID_TEXT: &str = "an id, see the screen";

const ONES: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const TENS: [&str; 10] = [
    "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
];
const SCALES: [&str; 6] = ["", "thousand", "million", "billion", "trillion", "quadrillion"];

/// The pass: rules 1 to 8 on a text. The output is plain spoken words, with no forbidden shape (docs/VOICE.md).
#[must_use]
pub fn pass(text: &str) -> String {
    let blocks = block_lines(&crate::fold::fold(text));
    let inline_done = inline(&blocks);
    let tokens: Vec<String> = inline_done
        .split_whitespace()
        .map(token)
        .filter(|t| !t.is_empty())
        .collect();
    let cleaned = cap_letter_runs(&sanitize(&tokens.join(" ")));
    sentences(&cleaned)
        .into_iter()
        .filter(|s| s.chars().any(|c| c.is_ascii_alphabetic()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Splits a text into sentences: a terminator followed by whitespace or the end ends one (terminators in a run
/// belong to the sentence before them). Each sentence is trimmed; empty ones are dropped.
#[must_use]
pub fn sentences(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        if matches!(c, '.' | '!' | '?') {
            let mut end = i + 1;
            while chars.get(end).is_some_and(|c| matches!(c, '.' | '!' | '?')) {
                end += 1;
            }
            if chars.get(end).is_none_or(|c| c.is_whitespace()) {
                push_sentence(&mut out, &chars[start..end]);
                start = end;
            }
            i = end;
            continue;
        }
        i += 1;
    }
    push_sentence(&mut out, &chars[start..]);
    out
}

fn push_sentence(out: &mut Vec<String>, chars: &[char]) {
    let s: String = chars.iter().collect();
    let t = s.trim();
    if !t.is_empty() {
        out.push(t.to_owned());
    }
}

/// An English reading of a whole number (rule 7). Numbers over 12 digits are not read here.
#[must_use]
pub fn number_words(n: u64) -> String {
    if n == 0 {
        return "zero".into();
    }
    let mut groups = Vec::new();
    let mut rest = n;
    while rest > 0 {
        groups.push(rest % 1000);
        rest /= 1000;
    }
    let mut parts = Vec::new();
    for (scale, &group) in groups.iter().enumerate().rev() {
        if group == 0 {
            continue;
        }
        let mut words = below_thousand(group);
        if let Some(name) = SCALES.get(scale).filter(|s| !s.is_empty()) {
            words.push(' ');
            words.push_str(name);
        }
        parts.push(words);
    }
    parts.join(" ")
}

fn below_thousand(n: u64) -> String {
    let hundreds = n / 100;
    let rest = n % 100;
    let mut out = String::new();
    if hundreds > 0 {
        out.push_str(
            ONES.get(usize::try_from(hundreds).unwrap_or(0))
                .copied()
                .unwrap_or("zero"),
        );
        out.push_str(" hundred");
        if rest > 0 {
            out.push(' ');
        }
    }
    if rest > 0 {
        out.push_str(&below_hundred(rest));
    }
    out
}

fn below_hundred(n: u64) -> String {
    if n < 20 {
        return ONES
            .get(usize::try_from(n).unwrap_or(0))
            .copied()
            .unwrap_or("zero")
            .into();
    }
    let tens = TENS.get(usize::try_from(n / 10).unwrap_or(0)).copied().unwrap_or("");
    let ones = n % 10;
    if ones == 0 {
        tens.into()
    } else {
        format!(
            "{tens} {}",
            ONES.get(usize::try_from(ones).unwrap_or(0)).copied().unwrap_or("zero")
        )
    }
}

/// The cut (rule 9): at most [`MAX_SENTENCES`] sentences and [`MAX_CHARS`] characters, cut only on a sentence boundary.
#[derive(Debug, Default)]
pub struct Cutter {
    count: usize,
    chars: usize,
}

impl Cutter {
    /// A cutter with nothing accepted yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The rest of a sentence whose start was accepted already: counted as characters, not as a sentence.
    pub fn more(&mut self, rest: &str) -> bool {
        let len = rest.chars().count() + 1;
        let fits = self.chars + len <= MAX_CHARS;
        if fits {
            self.chars += len;
        }
        fits
    }

    /// Accepts the next sentence if it fits; a refused sentence ends the spoken text.
    pub fn accept(&mut self, sentence: &str) -> bool {
        self.fit(sentence).is_some()
    }

    /// The sentence to speak, or `None` when the cut ends the spoken text here. A first sentence longer than the limit
    /// is cut at its last word boundary inside the limit (the only cut inside a sentence; it never splits a word).
    pub fn fit(&mut self, sentence: &str) -> Option<String> {
        if self.count >= MAX_SENTENCES {
            return None;
        }
        let len = sentence.chars().count();
        let sep = usize::from(self.count > 0);
        if self.chars + sep + len <= MAX_CHARS {
            self.count += 1;
            self.chars += sep + len;
            return Some(sentence.to_owned());
        }
        if self.count == 0 {
            self.count = MAX_SENTENCES;
            return Some(cut_at_word(sentence, MAX_CHARS));
        }
        None
    }
}

fn cut_at_word(sentence: &str, max: usize) -> String {
    let prefix: String = sentence.chars().take(max).collect();
    match prefix.rfind(char::is_whitespace) {
        Some(at) => prefix[..at].trim_end().to_owned(),
        None => prefix,
    }
}

/// The fewest characters before the clause mark that ends the first chunk of an answer (faster first audio; as Agent
/// Hub's bridge cuts it).
pub const FIRST_CHUNK_MIN_CHARS: usize = 12;

/// The first sentence of an answer, split for speech: at its first comma, semicolon or colon that follows at least
/// `FIRST_CHUNK_MIN_CHARS` characters and a space, when words follow it. The first part keeps the mark. Any other sentence
/// is returned whole; later sentences are not split (sentence-sized chunks).
#[must_use]
pub fn first_chunks(sentence: &str) -> Vec<String> {
    let chars: Vec<char> = sentence.chars().collect();
    let mark = chars.iter().enumerate().position(|(i, c)| {
        i >= FIRST_CHUNK_MIN_CHARS
            && matches!(c, ',' | ';' | ':')
            && chars.get(i + 1).is_some_and(|next| next.is_whitespace())
    });
    let Some(mark) = mark else {
        return vec![sentence.to_owned()];
    };
    let head: String = chars.iter().take(mark + 1).collect();
    let rest: String = chars.iter().skip(mark + 1).collect();
    let rest = rest.trim();
    if rest.is_empty() {
        return vec![sentence.to_owned()];
    }
    vec![head, rest.to_owned()]
}

/// The sentences of `sentences` that the cut keeps, in order.
#[must_use]
pub fn cut(sentences: &[String]) -> Vec<String> {
    let mut cutter = Cutter::new();
    let mut out = Vec::new();
    for s in sentences {
        match cutter.fit(s) {
            Some(kept) => out.push(kept),
            None => break,
        }
    }
    out
}

/// Rule 1 and 2 (fenced code, tables), and the list markers at line starts (rule 8).
fn block_lines(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut fence = false;
    let mut table = false;
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            if !fence {
                out.push(FENCE_TEXT.into());
            }
            fence = !fence;
            table = false;
            continue;
        }
        if fence {
            continue;
        }
        if t.starts_with('|') && t.matches('|').count() >= 2 {
            if !table {
                out.push(TABLE_TEXT.into());
                table = true;
            }
            continue;
        }
        table = false;
        out.push(as_sentence(line));
    }
    out.join("\n")
}

/// A list item or a heading is read as a sentence of its own: it gets a full stop when it has no mark.
fn as_sentence(line: &str) -> String {
    let heading = line.trim_start().starts_with('#');
    let text = strip_list_marker(line);
    let listed = heading || text.len() < line.trim_start().len();
    let mut out = text.trim_end().to_owned();
    if listed && out.chars().last().is_some_and(char::is_alphanumeric) {
        out.push('.');
    }
    out
}

fn strip_list_marker(line: &str) -> &str {
    let t = line.trim_start();
    if let Some(rest) = t.strip_prefix(['-', '*', '+']).filter(|r| r.starts_with(' ')) {
        return rest.trim_start();
    }
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && let Some(rest) = t.get(digits..).and_then(|r| r.strip_prefix(['.', ')']))
        && rest.starts_with(' ')
    {
        return rest.trim_start();
    }
    t
}

/// Rules 3 and 5: links become "a link", inline code keeps its words (a call or a module prefix is reduced to the
/// name), and call parentheses are dropped with their arguments.
fn inline(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        match c {
            '[' => {
                if let Some(after) = link_end(&chars, i) {
                    push_link(&mut out, chars.get(after).copied());
                    i = after;
                    continue;
                }
                out.push(' ');
            }
            '`' => {
                let Some(close) = (i + 1..chars.len()).find(|&j| chars.get(j) == Some(&'`')) else {
                    out.push(' ');
                    i += 1;
                    continue;
                };
                let content: String = chars.get(i + 1..close).unwrap_or(&[]).iter().collect();
                out.push(' ');
                out.push_str(&code_words(&content));
                if chars.get(close + 1).is_some_and(|c| c.is_alphanumeric()) {
                    out.push(' ');
                }
                i = close + 1;
                continue;
            }
            '(' if i > 0 && chars.get(i - 1).is_some_and(|p| p.is_alphanumeric() || *p == '_') => {
                i = skip_parens(&chars, i);
                continue;
            }
            // A mark right after a closing bracket stays with the word before it.
            ')' if chars.get(i + 1).is_some_and(|c| matches!(c, '.' | ',' | '!' | '?')) => {}
            '(' | ')' => out.push(' '),
            _ if starts_url(&chars, i) => {
                let end = (i..chars.len())
                    .find(|&j| chars.get(j).is_some_and(|c| c.is_whitespace()))
                    .unwrap_or(chars.len());
                out.push_str(" a link");
                // The mark after the address is the sentence's; the rest of it is not read again.
                out.extend(sentence_mark(&chars[i..end].iter().collect::<String>()));
                i = end;
                continue;
            }
            _ => out.push(c),
        }
        i += 1;
    }
    out
}

/// Whether a web address starts at `at`: a scheme anywhere, or `www.` after a non-letter.
pub(crate) fn starts_url(chars: &[char], at: usize) -> bool {
    let after_word = at > 0 && chars.get(at - 1).is_some_and(char::is_ascii_alphanumeric);
    ["http://", "https://", "www."].iter().any(|prefix| {
        let matched = prefix
            .chars()
            .enumerate()
            .all(|(k, pc)| chars.get(at + k).is_some_and(|c| c.to_ascii_lowercase() == pc));
        matched && (!prefix.starts_with("www.") || !after_word)
    })
}

/// A link's words; a sentence break follows when the text goes on without a mark (the spike's "a link What it is").
fn push_link(out: &mut String, next: Option<char>) {
    out.push_str(" a link ");
    if next.is_some_and(char::is_alphanumeric) {
        out.push_str(". ");
    }
}

/// The index after a markdown link `[label](target)` that starts at `start`, if there is one.
fn link_end(chars: &[char], start: usize) -> Option<usize> {
    let close = (start + 1..chars.len()).find(|&j| chars.get(j) == Some(&']'))?;
    if chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let paren = (close + 2..chars.len()).find(|&j| chars.get(j) == Some(&')'))?;
    Some(paren + 1)
}

/// The index after the parentheses that start at `start` (depth counted), or the end of the text.
fn skip_parens(chars: &[char], start: usize) -> usize {
    let mut depth = 0usize;
    for (j, c) in chars.iter().enumerate().skip(start) {
        match c {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return j + 1;
                }
            }
            _ => {}
        }
    }
    chars.len()
}

/// The words of an inline code span: `module::name(args)` and `obj.method()` read as their last name; other spans as
/// they are (a version or a path is read by the token rules).
fn code_words(content: &str) -> String {
    let t = content.trim();
    if t.contains('(') {
        let base = t.split('(').next().unwrap_or(t);
        let last = base.rsplit([':', '.']).next().unwrap_or(base);
        return last.trim().to_owned();
    }
    if let Some((_, last)) = t.rsplit_once("::") {
        return last.trim().to_owned();
    }
    t.to_owned()
}

/// A sentence mark, or what closes a quote, a bracket or an emphasis around it.
fn ends_text(c: char) -> bool {
    matches!(c, '.' | ',' | '!' | '?') || matches!(c, '"' | '\'' | '”' | '»' | ')' | ']' | '}' | '*' | '_' | '~' | '`')
}

/// The sentence mark at the end of a token, also inside a closing quote or emphasis (`passed.**`, `works."`).
fn sentence_mark(raw: &str) -> Option<char> {
    raw.chars()
        .rev()
        .take_while(|c| ends_text(*c))
        .find(|c| matches!(c, '.' | ',' | '!' | '?'))
}

/// Rules 3 to 7 on one whitespace token: a URL, a path, a file name, a version, a time, an address, a number, an id.
fn token(raw: &str) -> String {
    let pct = raw
        .trim_end_matches(|c: char| !c.is_alphanumeric() && c != '%')
        .ends_with('%');
    let body = raw.trim_matches(|c: char| !c.is_alphanumeric());
    if body.is_empty() {
        return String::new();
    }
    // What stands right before the body and belongs to it: a sign, a currency, a decimal point, the root of a path.
    let before = raw.split(body).next().unwrap_or_default();
    let mut out = if is_number(body) {
        signed_number(before, body)
    } else {
        classify(body, before.ends_with(['/', '\\', '~', '.']))
    };
    if pct && body.bytes().all(|b| b.is_ascii_digit() || b == b'.' || b == b',') {
        out.push_str(" percent");
    }
    out.extend(sentence_mark(raw));
    out
}

/// A number with the marks in front of it: "-5" is "minus five", ".5" is "zero point five", "$12" is "twelve dollars".
fn signed_number(before: &str, body: &str) -> String {
    let point = before.ends_with('.') && !before.ends_with("..") && !body.contains('.');
    let before = before.trim_end_matches('.');
    let dollars = before.ends_with('$');
    let before = before.trim_end_matches('$');
    let mut out = String::new();
    if before.ends_with(['-', '−']) {
        out.push_str("minus ");
    }
    if point {
        out.push_str(&number_text(&format!("0.{body}")));
    } else {
        out.push_str(&number_text(body));
    }
    if dollars {
        out.push_str(if body == "1" && !point { " dollar" } else { " dollars" });
    }
    out
}

/// `rooted`: the token began as a path does (`/etc/hosts`, `~/notes`, `./run`).
fn classify(core: &str, rooted: bool) -> String {
    let lower = core.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.") {
        return LINK_TEXT.into();
    }
    if is_time(core) {
        return time_words(core);
    }
    if is_address(core) {
        return ADDRESS_TEXT.into();
    }
    if is_version(core) {
        return core.split('.').map(digits_to_words).collect::<Vec<_>>().join(" point ");
    }
    if let Some(path) = path_text(core, rooted) {
        return path;
    }
    if is_dotted_name(core) {
        return file_words(core);
    }
    if is_id(core) {
        return ID_TEXT.into();
    }
    core.to_owned()
}

fn is_time(core: &str) -> bool {
    let parts: Vec<&str> = core.split(['-', '–']).collect();
    (1..=2).contains(&parts.len()) && parts.iter().all(|p| clock_parts(p).is_some())
}

fn clock_parts(p: &str) -> Option<(u64, u64)> {
    let (h, m) = p.split_once(':')?;
    if !(1..=2).contains(&h.len()) || m.len() != 2 || !h.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((h.parse().ok()?, m.parse().ok()?))
}

fn time_words(core: &str) -> String {
    core.split(['-', '–'])
        .filter_map(clock_parts)
        .map(|(h, m)| match m {
            0 => number_words(h),
            1..=9 => format!("{} oh {}", number_words(h), number_words(m)),
            _ => format!("{} {}", number_words(h), number_words(m)),
        })
        .collect::<Vec<_>>()
        .join(" to ")
}

fn is_address(core: &str) -> bool {
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
}

fn is_version(core: &str) -> bool {
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() >= 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn is_number(core: &str) -> bool {
    let has_digit = core.bytes().any(|b| b.is_ascii_digit());
    let dots = core.matches('.').count();
    has_digit
        && dots <= 1
        && !core.starts_with([',', '.'])
        && !core.ends_with([',', '.'])
        && core.chars().all(|c| c.is_ascii_digit() || c == ',' || c == '.')
}

/// Whether the commas of a number group its thousands ("1,250"); in "1,2" they part two numbers.
fn commas_group(core: &str) -> bool {
    let (int_part, dec_part) = core.split_once('.').unwrap_or((core, ""));
    let mut groups = int_part.split(',');
    groups.next().is_some_and(|first| first.len() <= 3)
        && groups.all(|group| group.len() == 3)
        && !dec_part.contains(',')
}

fn number_text(core: &str) -> String {
    if core.contains(',') && !commas_group(core) {
        let numbers = core.split(',').filter(|n| !n.is_empty());
        return numbers.map(number_text).collect::<Vec<_>>().join(", ");
    }
    let (int_part, dec_part) = core.split_once('.').unwrap_or((core, ""));
    let digits: String = int_part.chars().filter(char::is_ascii_digit).collect();
    if digits.len() > 12 {
        return LONG_NUMBER.into();
    }
    let mut out = digits_to_words(&digits);
    if !dec_part.is_empty() {
        out.push_str(" point ");
        out.push_str(
            &dec_part
                .bytes()
                .filter(u8::is_ascii_digit)
                .map(|b| ONES.get(usize::from(b - b'0')).copied().unwrap_or("zero"))
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    out
}

fn digits_to_words(digits: &str) -> String {
    if digits.len() > 12 {
        return LONG_NUMBER.into();
    }
    digits.parse::<u64>().map_or_else(|_| LONG_NUMBER.into(), number_words)
}

/// A token with a slash or backslash: a path is its base name, as "the file ...". Two words with a slash between them are
/// a path only when something says so (a root, a drive, a dot in the last one): "and/or" and "TCP/IP" are two words, and
/// "10/12" is "ten of twelve".
fn path_text(core: &str, rooted: bool) -> Option<String> {
    const SLASHES: [char; 2] = ['/', '\\'];
    if !core.contains(SLASHES) {
        return None;
    }
    // A drive or a host before the path (`C:\notes`, `nas:/etc/hosts`), not the scheme of an address (`redis://nas`).
    let (path, rooted) = match core.split_once(':') {
        Some((_, rest)) if rest.starts_with(SLASHES) && !rest.starts_with("//") => (rest, true),
        _ => (core, rooted),
    };
    // What follows a path's colon is a line number. With no path before the colon the words are read as they are.
    let path = path.split(':').next().unwrap_or(path);
    if !path.contains(SLASHES) {
        return None;
    }
    let segments: Vec<&str> = path.split(SLASHES).filter(|s| !s.is_empty()).collect();
    let base = *segments.last()?;
    if !rooted && segments.iter().all(|s| is_number(s)) {
        return Some(counts(&segments));
    }
    if rooted || segments.len() >= 3 || base.contains('.') {
        return Some(format!("the file {}", file_words(base)));
    }
    Some(segments.join(" "))
}

/// Numbers with slashes: a part of a whole ("10/12") is "ten of twelve", others are read one after the other ("24/7").
fn counts(numbers: &[&str]) -> String {
    let part_of_whole = match numbers {
        [part, whole] => matches!((part.parse::<f64>(), whole.parse::<f64>()), (Ok(p), Ok(w)) if p <= w),
        _ => false,
    };
    let words: Vec<String> = numbers.iter().map(|n| number_text(n)).collect();
    words.join(if part_of_whole { " of " } else { " " })
}

fn is_dotted_name(core: &str) -> bool {
    let Some((name, ext)) = core.rsplit_once('.') else {
        return false;
    };
    !name.is_empty()
        && !name.contains('.')
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric())
        && (1..=6).contains(&ext.len())
        && ext.chars().all(|c| c.is_ascii_alphabetic())
}

/// "config.json" reads as "config dot json"; a short extension is spelled out: "main.rs" reads as "main dot r s".
fn file_words(file: &str) -> String {
    match file.rsplit_once('.') {
        Some((name, ext)) if !name.is_empty() && ext.chars().all(|c| c.is_ascii_alphanumeric()) && !ext.is_empty() => {
            let spoken_name: String = name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
                .collect();
            let spoken_ext = if ext.len() <= 2 {
                ext.chars().map(String::from).collect::<Vec<_>>().join(" ")
            } else {
                ext.to_owned()
            };
            format!("{} dot {}", spoken_name.trim(), spoken_ext)
        }
        _ => file
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
            .collect::<String>()
            .trim()
            .to_owned(),
    }
}

fn is_id(core: &str) -> bool {
    let all_alnum = core.chars().all(|c| c.is_ascii_alphanumeric());
    let has_digit = core.bytes().any(|b| b.is_ascii_digit());
    all_alnum && (core.len() >= 24 || (core.len() >= 16 && has_digit))
}

/// Digit runs become words; what is left of the forbidden marks becomes a space; a dot between letters is "dot";
/// runs of one mark are shortened; the spacing is normalised.
fn sanitize(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        if c.is_ascii_digit() {
            let start = i;
            while chars.get(i).is_some_and(char::is_ascii_digit) {
                i += 1;
            }
            let run: String = chars[start..i].iter().collect();
            out.push(' ');
            out.push_str(&digits_to_words(&run));
            out.push(' ');
            continue;
        }
        let prev = i.checked_sub(1).and_then(|p| chars.get(p)).copied();
        let next = chars.get(i + 1).copied();
        match c {
            '.' if next.is_some_and(char::is_alphanumeric) => {
                out.push_str(" dot ");
            }
            '-' if prev.is_some_and(|p| p.is_ascii_alphabetic()) && next.is_some_and(|n| n.is_ascii_alphabetic()) => {
                out.push('-');
            }
            '.' | ',' | '!' | '?' if next.is_some_and(char::is_alphanumeric) => {
                out.push(c);
                out.push(' ');
            }
            '.' | ',' | '!' | '?' | '\'' => out.push(c),
            c if c.is_ascii_alphabetic() => out.push(c),
            _ => out.push(' '),
        }
        i += 1;
    }
    normalise_spacing(&out)
}

/// The longest run of letters read out. The speech gate (docs/VOICE.md) refuses a run of 24 or more letters and digits.
const MAX_LETTER_RUN: usize = 23;

/// Caps the runs of letters after sanitize: a run longer than the gate allows is not read out; it is replaced with the
/// id text (a dotted name or a token with a non-letter inside it keeps its letter run; sanitize splits only on marks).
fn cap_letter_runs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut run = String::new();
    for c in s.chars() {
        if c.is_ascii_alphabetic() {
            run.push(c);
            continue;
        }
        flush_letter_run(&mut out, &mut run);
        out.push(c);
    }
    flush_letter_run(&mut out, &mut run);
    out
}

fn flush_letter_run(out: &mut String, run: &mut String) {
    if run.len() > MAX_LETTER_RUN {
        out.push_str(ID_TEXT);
    } else {
        out.push_str(run);
    }
    run.clear();
}

fn normalise_spacing(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let prev = out.chars().last();
        if c == ' ' && prev.is_none_or(|p| p == ' ') {
            continue;
        }
        if matches!(c, '.' | ',' | '!' | '?') && prev.is_some_and(|p| matches!(p, '.' | ',' | '!' | '?')) {
            continue;
        }
        if matches!(c, '.' | ',' | '!' | '?') && prev == Some(' ') {
            out.pop();
        }
        if c.is_ascii_alphabetic() && prev == Some(c) {
            let run = out.chars().rev().take_while(|p| *p == c).count();
            if run >= 2 {
                continue;
            }
        }
        out.push(c);
    }
    out.trim().to_owned()
}
