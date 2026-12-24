//! Matching and diffing for the edit tool (Pi's `edit-diff.js`): exact match first, then a fuzzy match over text
//! with trailing whitespace, smart quotes, unicode dashes and spaces normalised; replacements spliced into the
//! original so untouched lines keep their line endings; a display diff and a unified patch for the UI.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use similar::{DiffTag, TextDiff};
use unicode_normalization::UnicodeNormalization;

/// One requested replacement.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Edit {
    pub(crate) old_text: String,
    pub(crate) new_text: String,
}

/// A replacement located in a text (byte offsets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Replacement {
    index: usize,
    len: usize,
    new_text: String,
    edit: usize,
}

/// CRLF and lone CR as LF.
pub(crate) fn normalize_to_lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The text fuzzy matching compares (Pi's `normalizeForFuzzyMatch`).
fn normalize_for_fuzzy(text: &str) -> String {
    let nfkc: String = text.nfkc().collect();
    let trimmed: Vec<&str> = nfkc.split('\n').map(str::trim_end).collect();
    trimmed
        .join("\n")
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
            c => c,
        })
        .collect()
}

/// Where `old` is in `content`: exact, else in the fuzzy normalised content (offsets then refer to that text).
fn fuzzy_find(content: &str, old: &str) -> Option<(usize, usize, bool)> {
    if let Some(i) = content.find(old) {
        return Some((i, old.len(), false));
    }
    let old = normalize_for_fuzzy(old);
    normalize_for_fuzzy(content).find(&old).map(|i| (i, old.len(), true))
}

/// Rejects an edit whose oldText equals its newText (after LF normalisation) before the file is read: nothing would
/// change. An empty oldText is left to `apply_edits`, which reports it.
pub(crate) fn check_no_op_edits(edits: &[Edit], path: &str) -> Result<(), String> {
    let n = edits.len();
    let no_op = |e: &Edit| {
        let old = normalize_to_lf(&e.old_text);
        !old.is_empty() && old == normalize_to_lf(&e.new_text)
    };
    let Some(i) = edits.iter().position(no_op) else {
        return Ok(());
    };
    let one =
        "oldText and newText are identical in {path}: nothing to change. Set newText to the text you want in the file.";
    let many = "oldText and newText are identical in edits[{i}] of {path}: nothing to change. Set newText to the text you want in the file.";
    Err(edit_error(path, i, n, one, many))
}

fn edit_error(path: &str, i: usize, total: usize, one: &str, many: &str) -> String {
    if total == 1 {
        one.to_owned()
    } else {
        many.replace("{i}", &i.to_string())
    }
    .replace("{path}", path)
}

/// Applies `edits` to LF-normalised `content`, all matched against the original; returns the new text and the
/// replacements made. When any edit needs the fuzzy match, the edits apply in fuzzy space and only the lines
/// they touch are rewritten from it.
pub(crate) fn apply_edits(content: &str, edits: &[Edit], path: &str) -> Result<(String, Vec<Replacement>), String> {
    let n = edits.len();
    let edits: Vec<Edit> = edits
        .iter()
        .map(|e| Edit {
            old_text: normalize_to_lf(&e.old_text),
            new_text: normalize_to_lf(&e.new_text),
        })
        .collect();
    if let Some(i) = edits.iter().position(|e| e.old_text.is_empty()) {
        let (one, many) = (
            "oldText must not be empty in {path}.".to_owned(),
            "edits[{i}].oldText must not be empty in {path}.".to_owned(),
        );
        return Err(edit_error(path, i, n, &one, &many));
    }
    let fuzzy = edits
        .iter()
        .any(|e| fuzzy_find(content, &e.old_text).is_some_and(|m| m.2));
    let base = if fuzzy {
        normalize_for_fuzzy(content)
    } else {
        content.to_owned()
    };
    let mut matched = Vec::with_capacity(n);
    for (i, e) in edits.iter().enumerate() {
        let Some((index, len, _)) = fuzzy_find(&base, &e.old_text) else {
            let one = "Could not find the exact text in {path}. The old text must match exactly including all whitespace and newlines.";
            let many = "Could not find edits[{i}] in {path}. The oldText must match exactly including all whitespace and newlines.";
            let mut msg = edit_error(path, i, n, one, many);
            msg.push_str(&closest_match(content, &e.old_text));
            return Err(msg);
        };
        let count = normalize_for_fuzzy(&base)
            .matches(&normalize_for_fuzzy(&e.old_text))
            .count();
        if count > 1 {
            let one = format!(
                "Found {count} occurrences of the text in {{path}}. The text must be unique. Please provide more context to make it unique."
            );
            let many = format!(
                "Found {count} occurrences of edits[{{i}}] in {{path}}. Each oldText must be unique. Please provide more context to make it unique."
            );
            return Err(edit_error(path, i, n, &one, &many));
        }
        matched.push(Replacement {
            index,
            len,
            new_text: e.new_text.clone(),
            edit: i,
        });
    }
    matched.sort_by_key(|r| r.index);
    for w in matched.windows(2) {
        if w[0].index + w[0].len > w[1].index {
            return Err(format!(
                "edits[{}] and edits[{}] overlap in {path}. Merge them into one edit or target disjoint regions.",
                w[0].edit, w[1].edit
            ));
        }
    }
    let replacements = if fuzzy {
        widen_to_lines(content, &base, &matched)?
    } else {
        matched
    };
    let new = apply_replacements(content, &replacements, 0);
    if new == content {
        return Err(if n == 1 {
            format!(
                "No changes made to {path}. The replacement produced identical content: the file already has newText here. Check oldText and newText."
            )
        } else {
            format!("No changes made to {path}. The replacements produced identical content.")
        });
    }
    Ok((new, replacements))
}

/// A pointer to the lines of `content` most like `old`, for the not-found error: the window of as many lines as `old`
/// (lines compared after `normalize_for_fuzzy`) with the highest character similarity. It names the first line of the
/// window, the similarity, the first differing line and a snippet of at most five lines (about 200 characters). When
/// the only difference is whitespace, it says so. Empty when `content` has no lines or is too long to scan.
fn closest_match(content: &str, old: &str) -> String {
    const MAX_LINES: usize = 20_000;
    const SNIPPET_LINES: usize = 5;
    const SNIPPET_CHARS: usize = 200;
    let (text, want): (Vec<&str>, Vec<String>) = (
        content.lines().collect(),
        old.lines().map(normalize_for_fuzzy).collect(),
    );
    if text.is_empty() || text.len() > MAX_LINES {
        return String::new();
    }
    let file: Vec<String> = text.iter().map(|l| normalize_for_fuzzy(l)).collect();
    let k = want.len().clamp(1, file.len());
    let want_text = want.join("\n");
    let deadline = Instant::now() + CLOSEST_LIMIT;
    let (mut best, mut start) = (-1.0f32, 0);
    for s in likely_windows(&file, &want, k) {
        let ratio = TextDiff::configure()
            .deadline(deadline)
            .diff_chars(want_text.as_str(), file[s..s + k].join("\n").as_str())
            .ratio();
        if ratio > best {
            (best, start) = (ratio, s);
        }
    }
    let window = &file[start..start + k];
    let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let whitespace_only = squash(&want_text) == squash(&window.join("\n"));
    let diff = (0..k)
        .find(|&i| want.get(i).map(String::as_str) != Some(window[i].as_str()))
        .unwrap_or(0);
    let first = start + 1;
    let mut out = format!(
        "\nClosest match at line {first} ({:.0}% similar); {}",
        best * 100.0,
        if whitespace_only {
            "the closest text differs only in whitespace.".to_owned()
        } else {
            format!("first difference at line {}.", first + diff)
        }
    );
    // Five lines at most, starting so that the first differing line is in view.
    let from = diff.saturating_sub(SNIPPET_LINES - 1);
    let to = (from + SNIPPET_LINES).min(k);
    let width = (first + to - 1).to_string().len();
    let per_line = (SNIPPET_CHARS / (to - from)).max(40);
    for i in from..to {
        let line: String = text[start + i].chars().take(per_line).collect();
        let mark = if i == diff && !whitespace_only { '>' } else { ' ' };
        out.push('\n');
        out.push(mark);
        let _ = write!(out, "{:>width$} | {line}", first + i);
    }
    out
}

/// The time the character diffs of [`closest_match`] may take together; past it they are coarse.
const CLOSEST_LIMIT: Duration = Duration::from_millis(500);

/// How often each of 64 classes of characters is in a line: two lines have at most the characters in common that their counts
/// share, which is found without a diff.
type Counts = [u16; 64];

fn counts(line: &str) -> Counts {
    let mut counts = [0; 64];
    for b in line.bytes() {
        let slot: &mut u16 = &mut counts[usize::from(b % 64)];
        *slot = slot.saturating_add(1);
    }
    counts
}

/// The starts of the windows of `k` lines that share the most characters with `want`, line by line, at most
/// [`WINDOWS`](likely_windows), in file order. Only these are worth a character diff: one costs as much as all of this.
fn likely_windows(file: &[String], want: &[String], k: usize) -> Vec<usize> {
    const WINDOWS: usize = 6;
    /// Pairs of lines compared at most: a long `want` is sampled.
    const MAX_PAIRS: usize = 2_000_000;
    let shared = |a: &Counts, b: &Counts| -> usize { a.iter().zip(b).map(|(a, b)| usize::from(*a.min(b))).sum() };
    let (file, want): (Vec<Counts>, Vec<Counts>) = (
        file.iter().map(|line| counts(line)).collect(),
        want.iter().map(|line| counts(line)).collect(),
    );
    let starts = file.len() - k + 1;
    let step = (starts.saturating_mul(k) / MAX_PAIRS).max(1);
    let mut scored: Vec<(usize, usize)> = (0..starts)
        .map(|s| {
            let lines = (0..k.min(want.len())).step_by(step);
            (lines.map(|i| shared(&file[s + i], &want[i])).sum(), s)
        })
        .collect();
    scored.sort_by_key(|&(score, s)| (std::cmp::Reverse(score), s));
    scored.truncate(WINDOWS);
    let mut windows: Vec<usize> = scored.into_iter().map(|(_, s)| s).collect();
    windows.sort_unstable();
    windows
}

/// Applies sorted, disjoint `replacements` whose offsets are relative to `offset`.
fn apply_replacements(content: &str, replacements: &[Replacement], offset: usize) -> String {
    let mut out = String::with_capacity(content.len());
    let mut pos = 0;
    for r in replacements {
        out.push_str(&content[pos..r.index - offset]);
        out.push_str(&r.new_text);
        pos = r.index - offset + r.len;
    }
    out.push_str(&content[pos..]);
    out
}

/// Byte spans of the lines of `text`, each with its newline.
fn line_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0;
    for (i, _) in text.match_indices('\n') {
        spans.push((start, i + 1));
        start = i + 1;
    }
    if start < text.len() {
        spans.push((start, text.len()));
    }
    spans
}

/// Turns replacements matched in fuzzy `base` into replacements of whole lines of `original`.
fn widen_to_lines(original: &str, base: &str, matched: &[Replacement]) -> Result<Vec<Replacement>, String> {
    let (orig_lines, base_lines) = (line_spans(original), line_spans(base));
    if orig_lines.len() != base_lines.len() {
        return Err("Cannot preserve unchanged lines because the base content has a different line count.".into());
    }
    let outside = || "Replacement range is outside the base content.".to_owned();
    let mut groups: Vec<(usize, usize, Vec<Replacement>)> = Vec::new();
    for r in matched {
        let start = base_lines
            .iter()
            .position(|&(s, e)| r.index >= s && r.index < e)
            .ok_or_else(outside)?;
        let end = start
            + base_lines[start..]
                .iter()
                .take_while(|&&(_, e)| e < r.index + r.len)
                .count();
        if end >= base_lines.len() {
            return Err(outside());
        }
        match groups.last_mut() {
            Some(g) if start < g.1 => {
                g.1 = g.1.max(end + 1);
                g.2.push(r.clone());
            }
            _ => groups.push((start, end + 1, vec![r.clone()])),
        }
    }
    Ok(groups
        .into_iter()
        .map(|(start, end, reps)| {
            let (from, to) = (base_lines[start].0, base_lines[end - 1].1);
            let index = orig_lines[start].0;
            Replacement {
                index,
                len: orig_lines[end - 1].1 - index,
                new_text: apply_replacements(&base[from..to], &reps, from),
                edit: reps[0].edit,
            }
        })
        .collect())
}

/// Applies replacements matched in `normalize_to_lf(original)` to `original`: text outside them keeps its bytes and
/// line endings; line breaks in new text take the ending of the line where the replacement starts.
pub(crate) fn apply_to_original(original: &str, replacements: &[Replacement]) -> String {
    let crlfs: Vec<usize> = original.match_indices("\r\n").map(|(i, _)| i).collect();
    // The LF of the n-th CRLF (original offset p) is at p - n in the normalised text.
    let mut seen = 0;
    let mut to_original = |offset: usize| {
        while seen < crlfs.len() && crlfs[seen] - seen < offset {
            seen += 1;
        }
        offset + seen
    };
    let mut out = String::with_capacity(original.len());
    let mut push = |part: &str| {
        // A CR before a seam and an LF after it would merge into one CRLF: give the CR its own LF.
        if out.ends_with('\r') && part.starts_with('\n') {
            out.push('\n');
        }
        out.push_str(part);
    };
    let mut pos = 0;
    for r in replacements {
        let start = to_original(r.index);
        push(&original[pos..start]);
        let ending = line_ending_at(original, start);
        push(&if ending == "\n" {
            r.new_text.clone()
        } else {
            r.new_text.replace('\n', ending)
        });
        pos = to_original(r.index + r.len);
    }
    push(&original[pos..]);
    out
}

/// Line ending of the line containing `offset` (or of the line before an unterminated last line); a lone CR counts
/// only in files without any LF.
fn line_ending_at(content: &str, offset: usize) -> &'static str {
    let lf = content[offset..]
        .find('\n')
        .map(|i| offset + i)
        .or_else(|| content.rfind('\n'));
    match lf {
        None if content.contains('\r') => "\r",
        Some(i) if i > 0 && content.as_bytes()[i - 1] == b'\r' => "\r\n",
        None | Some(_) => "\n",
    }
}

/// The edit tool's details: `{diff, patch, firstChangedLine}` (Pi's `generateEditDiff`; 4 context lines).
pub(crate) fn edit_diff(path: &str, old: &str, new: &str) -> Value {
    const CONTEXT: usize = 4;
    let diff = TextDiff::configure()
        .timeout(Duration::from_secs(5))
        .diff_lines(old, new);
    let width = (old.matches('\n').count().max(new.matches('\n').count()) + 1)
        .to_string()
        .len();
    let mut parts: Vec<(char, Vec<&str>)> = Vec::new();
    for op in diff.ops() {
        let (tag, o, n) = op.as_tag_tuple();
        if matches!(tag, DiffTag::Equal) {
            parts.push((' ', strip_newlines(&diff.old_slices()[o])));
            continue;
        }
        if !o.is_empty() {
            parts.push(('-', strip_newlines(&diff.old_slices()[o])));
        }
        if !n.is_empty() {
            parts.push(('+', strip_newlines(&diff.new_slices()[n])));
        }
    }
    let (shown, first) = format_display_diff(&parts, width, CONTEXT);
    let unified = diff
        .unified_diff()
        .context_radius(CONTEXT)
        .header(path, path)
        .to_string();
    json!({"diff": shown.join("\n"), "patch": unified, "firstChangedLine": first})
}

fn strip_newlines<'a>(slices: &[&'a str]) -> Vec<&'a str> {
    slices.iter().map(|s| s.strip_suffix('\n').unwrap_or(s)).collect()
}

/// Display diff lines (`+ 12 text`, `- 12 text`, `  12 text`, `   ...`) and the first changed new line.
fn format_display_diff(parts: &[(char, Vec<&str>)], width: usize, context: usize) -> (Vec<String>, Option<usize>) {
    let mut out = Vec::new();
    let (mut old_no, mut new_no) = (1, 1);
    let mut first = None;
    let mut last_was_change = false;
    let skip = format!(" {:width$} ...", "");
    for (i, (kind, raw)) in parts.iter().enumerate() {
        if *kind != ' ' {
            first.get_or_insert(new_no);
            let no = if *kind == '+' { &mut new_no } else { &mut old_no };
            out.extend(
                raw.iter()
                    .zip(*no..)
                    .map(|(line, n)| format!("{kind}{n:>width$} {line}")),
            );
            *no += raw.len();
            last_was_change = true;
            continue;
        }
        let next_change = parts.get(i + 1).is_some_and(|p| p.0 != ' ');
        let n = raw.len();
        // Which context lines to show: [0, head) and [tail, n).
        let (head, tail) = match (last_was_change, next_change) {
            (true, true) if n <= context * 2 => (n, n),
            (true, true) => (context, n - context),
            (true, false) => (context.min(n), n),
            (false, true) => (0, n.saturating_sub(context)),
            (false, false) => (0, n),
        };
        let shown = |range: std::ops::Range<usize>, no: usize| {
            raw[range].iter().zip(no..).map(|(l, n)| format!(" {n:>width$} {l}"))
        };
        out.extend(shown(0..head, old_no));
        let tail = tail.max(head);
        if tail > head && (last_was_change || next_change) {
            out.push(skip.clone());
        }
        out.extend(shown(tail..n, old_no + tail));
        old_no += n;
        new_no += n;
        last_was_change = false;
    }
    (out, first)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(old: &str, new: &str) -> Edit {
        Edit {
            old_text: old.into(),
            new_text: new.into(),
        }
    }

    #[test]
    fn multi_edit_errors_name_the_edit() {
        let c = "a\nb\nb\nc\n";
        assert_eq!(
            apply_edits(c, &[e("a", "x"), e("zz", "y")], "p").unwrap_err(),
            "Could not find edits[1] in p. The oldText must match exactly including all whitespace and newlines.\nClosest match at line 1 (0% similar); first difference at line 1.\n>1 | a"
        );
        assert_eq!(
            apply_edits(c, &[e("a", "x"), e("b", "y")], "p").unwrap_err(),
            "Found 2 occurrences of edits[1] in p. Each oldText must be unique. Please provide more context to make it unique."
        );
        assert_eq!(
            apply_edits(c, &[e("", "x")], "p").unwrap_err(),
            "oldText must not be empty in p."
        );
        assert_eq!(
            apply_edits(c, &[e("a", "x"), e("", "y")], "p").unwrap_err(),
            "edits[1].oldText must not be empty in p."
        );
        assert_eq!(
            apply_edits(c, &[e("a\nb\nb", "x"), e("b\nc", "y")], "p").unwrap_err(),
            "edits[0] and edits[1] overlap in p. Merge them into one edit or target disjoint regions."
        );
        assert_eq!(
            apply_edits(c, &[e("a", "a"), e("c", "c")], "p").unwrap_err(),
            "No changes made to p. The replacements produced identical content."
        );
        assert_eq!(
            apply_edits("a\n", &[e("a", "a")], "p").unwrap_err(),
            "No changes made to p. The replacement produced identical content: the file already has newText here. Check oldText and newText."
        );
        // A real edit whose text is not in the file says where the nearest text is.
        assert_eq!(
            apply_edits("one\ntwo\nthree\n", &[e("tw0\nthree", "x")], "p").unwrap_err(),
            "Could not find the exact text in p. The old text must match exactly including all whitespace and newlines.\nClosest match at line 2 (89% similar); first difference at line 2.\n>2 | two\n 3 | three"
        );
        let (new, reps) = apply_edits(c, &[e("c", "z"), e("a", "x")], "p").unwrap();
        assert_eq!(new, "x\nb\nb\nz\n");
        assert_eq!(reps.iter().map(|r| r.edit).collect::<Vec<_>>(), [1, 0]);
    }

    #[test]
    fn identical_old_and_new_are_rejected_before_the_file_is_read() {
        assert_eq!(
            check_no_op_edits(&[e("a", "a")], "p").unwrap_err(),
            "oldText and newText are identical in p: nothing to change. Set newText to the text you want in the file."
        );
        assert_eq!(
            check_no_op_edits(&[e("a", "b"), e("x\r\n", "x\n")], "p").unwrap_err(),
            "oldText and newText are identical in edits[1] of p: nothing to change. Set newText to the text you want in the file."
        );
        // An empty oldText is apply_edits' error, not this one.
        assert!(check_no_op_edits(&[e("", "")], "p").is_ok());
        assert!(check_no_op_edits(&[e("a", "b")], "p").is_ok());
    }

    #[test]
    fn fuzzy_groups_edits_on_one_line() {
        let c = "x \u{2013} y \u{2013} z  \nkeep\u{00A0} \n";
        let (new, reps) = apply_edits(c, &[e("x -", "X -"), e("- z", "- Z")], "p").unwrap();
        assert_eq!(new, "X - y - Z\nkeep\u{00A0} \n");
        assert_eq!(reps.len(), 1);
        // NFKC turning one line into two breaks the line mapping.
        let err = apply_edits("a\u{2028}b \u{2013}\n", &[e("b -", "c")], "p");
        assert!(err.is_ok() || err.unwrap_err().starts_with("Cannot preserve"));
    }

    #[test]
    fn original_line_endings() {
        let r = |index, len, new_text: &str| Replacement {
            index,
            len,
            new_text: new_text.into(),
            edit: 0,
        };
        // Classic Mac line endings: lone CRs are line breaks.
        assert_eq!(apply_to_original("a\rb\rc", &[r(2, 1, "x\ny")]), "a\rx\ry\rc");
        // A kept CR before inserted text starting with LF gets its own LF.
        assert_eq!(apply_to_original("x\nab\rc\n", &[r(5, 1, "\nz")]), "x\nab\r\n\nz\n");
        assert_eq!(line_ending_at("abc", 1), "\n");
        assert_eq!(line_ending_at("a\r\nb", 3), "\r\n");
        assert_eq!(line_ending_at("\nb", 0), "\n");
    }

    #[test]
    fn display_diff_skips_far_context() {
        let old: String = (1..=20).map(|i| format!("l{i}\n")).collect::<Vec<_>>().concat();
        let new = old.replace("l3\n", "L3\n").replace("l17\n", "L17\n");
        let d = edit_diff("f", &old, &new);
        let shown = d["diff"].as_str().unwrap();
        let want = [
            "  1 l1", "  2 l2", "- 3 l3", "+ 3 L3", "  4 l4", "  5 l5", "  6 l6", "  7 l7", "    ...", " 13 l13",
            " 14 l14", " 15 l15", " 16 l16", "-17 l17", "+17 L17", " 18 l18", " 19 l19", " 20 l20",
        ];
        assert_eq!(shown.split('\n').collect::<Vec<_>>(), want);
        assert_eq!(d["firstChangedLine"], 3);
        let d = edit_diff("f", &old, &old.replace("l10\n", ""));
        let shown = d["diff"].as_str().unwrap();
        assert!(shown.starts_with("    ...\n  6 l6\n"), "{shown}");
        assert!(shown.ends_with(" 14 l14\n    ..."), "{shown}");
        assert!(d["patch"].as_str().unwrap().contains("-l10\n"));
    }

    /// The hint after the not-found error, its first line apart.
    fn hint(content: &str, old: &str) -> (String, Vec<String>) {
        let error = apply_edits(content, &[e(old, "new")], "p").unwrap_err();
        let mut lines = error.lines().skip(1).map(str::to_owned);
        (lines.next().unwrap_or_default(), lines.collect())
    }

    #[test]
    fn an_edit_of_an_empty_file_has_no_closest_match() {
        assert_eq!(hint("", "x"), (String::new(), Vec::new()));
    }

    /// The search must not hold the call on a huge file.
    #[test]
    fn a_file_over_twenty_thousand_lines_is_not_searched_for_the_closest_match() {
        assert!(hint(&"x\n".repeat(20_000), "y").0.starts_with("Closest match at line "));
        assert_eq!(hint(&"x\n".repeat(20_001), "y").0, "");
    }

    #[test]
    fn the_similarity_counts_what_is_equal_between_two_differences() {
        // 20 of the 22 characters are the same.
        assert_eq!(
            hint("alpha bexa gamma dexta\n", "alpha beta gamma delta").0,
            "Closest match at line 1 (91% similar); first difference at line 1."
        );
    }

    /// The model reads the hint to correct its text: the line that differs must be in it.
    #[test]
    fn a_difference_late_in_a_long_block_is_the_last_line_shown() {
        let seasons = "north\nsouth\neast\nwest\nspring\nsummer\nautumn\nwinter";
        let (first, shown) = hint(&format!("a\nb\n{seasons}\nc\n"), &seasons.replace("autumn", "autumx"));
        assert_eq!(
            first,
            "Closest match at line 3 (98% similar); first difference at line 9."
        );
        assert_eq!(
            shown,
            [" 5 | east", " 6 | west", " 7 | spring", " 8 | summer", ">9 | autumn"]
        );
    }

    #[test]
    fn the_shown_lines_share_two_hundred_characters() {
        let (a, b) = ("a".repeat(150), "b".repeat(150));
        let (_, shown) = hint(&format!("{a}\n{b}\n"), &format!("{a}\n{}c", &b[1..]));
        assert_eq!(shown, [format!(" 1 | {}", &a[..100]), format!(">2 | {}", &b[..100])]);
        let (_, shown) = hint(&format!("{a}{a}\n"), &format!("{a}{}c", &a[1..]));
        assert_eq!(shown, [format!(">1 | {}", "a".repeat(200))], "one line has all of them");
    }

    /// Blocks that start alike are told apart by their other lines.
    #[test]
    fn the_closest_of_many_blocks_with_the_same_first_line_is_found() {
        let names = [
            "apple",
            "brick",
            "cloud",
            "drum",
            "eagle",
            "flute",
            "grape",
            "hotel",
            "ivory",
            "watermelon_juice",
            "kite",
            "lemon",
        ];
        let blocks = names.map(|name| format!("fn handler() {{\n    respond({name});\n}}\n"));
        let content = blocks.concat();
        let (first, _) = hint(&content, "fn handler() {\n    respond(watermelon_juice)\n}");
        assert!(first.starts_with("Closest match at line 28 "), "{first}");
        assert!(first.ends_with("; first difference at line 29."), "{first}");
    }
}
