//! Parses a previous summary, merges new facts into it and renders the result within the token cap.
//!
//! A previous summary is read by heading: our `[Heading]` sections, pi-vcc's `[Files And Changes]`,
//! `[User Messages]` and `[Commits]`, and the markdown `#` headings of model-written summaries. Sections it does not
//! know survive, heading included, in a capped `[Earlier Summary]` block.

use std::collections::HashSet;
use std::fmt::Write;

use crate::estimate_tokens;
use crate::extract::{BRIEF_TOKENS, Sections, settle};
use crate::{ASK_RECEIPT, SUMMARY_MAX_TOKENS, normalize::clip};

const INSTRUCTION_TOKENS: usize = 3000;
const PINNED_TOKENS: usize = 1000;
/// Marks a pinned item in `[Standing Instructions]`.
const PIN: &str = "(pinned) ";
const TODO_TOKENS: usize = 750;
const DECISION_TOKENS: usize = 700;
const WORKING_CARDS: usize = 30;
const COMMANDS: usize = 15;
const COMMITS: usize = 8;
const USER_TOKENS: usize = 2000;
const EARLIER_TOKENS: usize = 3000;
const EARLIER_LINE_CHARS: usize = 400;
/// Content line of a foreign constraint section whose lines moved to `[Standing Instructions]`.
const MOVED: &str = "(moved to [Standing Instructions])";
const RECALL_NOTE: &str = "Before re-reading files or re-running lookups, call the `recall` tool (a query, or `expand: [N]` \
                           for a `#N` ref) to get the details; do not redo completed work.";
const SEPARATOR: &str = "---";
/// The section that keeps what other summaries wrote, line by line.
const EARLIER: &str = "Earlier Summary";

/// A `[Title Case]` line.
fn is_bracket(line: &str) -> bool {
    let inner = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')).unwrap_or("");
    inner.starts_with(|c: char| c.is_ascii_uppercase()) && !inner.contains([']', '['])
}

/// A markdown heading (`#` to `####` and a space) at the start of the line.
fn is_markdown(line: &str) -> bool {
    let hashes = line.len() - line.trim_start_matches('#').len();
    (1..=4).contains(&hashes) && line[hashes..].starts_with(' ')
}

/// The text of a heading line (brackets and hashes removed).
fn title(heading: &str) -> &str {
    heading
        .trim_start_matches('#')
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
}

/// A `(#N)` ref, the last word of most items.
fn is_ref(word: &str) -> bool {
    word.starts_with("(#") && word.ends_with(')')
}

/// Normalized text for dedupe: lowercase words without `(#N)` refs.
fn key(item: &str) -> String {
    let words = item.split_whitespace().filter(|w| !is_ref(w));
    words.collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Least words a rule needs for the near-duplicate test; shorter rules are too easily alike to merge by overlap.
const NEAR_MIN_WORDS: usize = 4;
/// Shared words, in percent of the union of two rules' words, at which they are the same rule. 80: a fifth of
/// the words may differ, so the older wording's words mostly still appear in the newer one.
const NEAR_PERCENT: usize = 80;
/// The cut marker of a long instruction (`extract.rs`, `marked`). Such an entry names its own message, so only an
/// exact repeat of it merges: two long messages with one rule sentence stay apart.
const CUT_MARK: &str = "[cut; recall expand #";
/// Start of an ask/answer entry (`extract.rs`). Its answer is the content, so only an exact repeat merges it.
const ASK_START: &str = "(Q: ";

/// One standing instruction: `text [xN] (#ref)`. `[xN]` says the rule was given N times (N >= 2; no marker means
/// once). It sits before the ref, which stays the last word as on every other item. Merged repeats add their
/// counts, so the count survives a compaction inside the summary text.
#[derive(Clone, Debug)]
struct Entry {
    text: String,
    count: usize,
    reference: Option<String>,
}

impl Entry {
    /// Reads an item, with or without its count and ref (summaries written before counts had no marker).
    fn of(item: &str) -> Self {
        let count_of = |word: &str| {
            word.strip_prefix("[x")?
                .strip_suffix(']')?
                .parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
        };
        let (rest, reference) = match item.rsplit_once(' ') {
            Some((head, last)) if is_ref(last) => (head, Some(last.to_owned())),
            _ => (item, None),
        };
        let (text, count) = match rest
            .rsplit_once(' ')
            .and_then(|(head, last)| Some((head, count_of(last)?)))
        {
            Some((head, count)) => (head, count),
            None => (rest, 1),
        };
        Self {
            text: text.to_owned(),
            count,
            reference,
        }
    }

    /// The item text in the format of [`Entry`].
    fn render(&self) -> String {
        let count = if self.count > 1 {
            format!(" [x{}]", self.count)
        } else {
            String::new()
        };
        let reference = self.reference.as_ref().map_or(String::new(), |r| format!(" {r}"));
        format!("{}{count}{reference}", self.text)
    }
}

/// The word set of a rule for the near-duplicate test: lowercase words, punctuation dropped (`don't` is `dont`).
/// `None` for a cut entry, an ask/answer entry and a rule with fewer than [`NEAR_MIN_WORDS`] words.
fn near_words(text: &str) -> Option<HashSet<String>> {
    if text.starts_with(ASK_START) || text.contains(CUT_MARK) {
        return None;
    }
    let cleaned: String = text
        .to_lowercase()
        .chars()
        .filter(|c| !matches!(c, '\'' | '’'))
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let words: HashSet<String> = cleaned.split_whitespace().map(str::to_owned).collect();
    (words.len() >= NEAR_MIN_WORDS).then_some(words)
}

/// One standing instruction while repeats are folded.
struct Rule {
    entry: Entry,
    key: String,
    words: Option<HashSet<String>>,
}

impl Rule {
    fn new(item: &str) -> Self {
        let entry = Entry::of(item);
        let key = key(&entry.text);
        let words = near_words(&entry.text);
        Self { entry, key, words }
    }

    /// The same rule: equal keys, or word sets whose shared words are at least [`NEAR_PERCENT`] of their union
    /// (Jaccard). A containment test (each set inside the other at 90%) implies this one, so it is not separate.
    fn same(&self, other: &Self) -> bool {
        if self.key == other.key {
            return true;
        }
        let (Some(a), Some(b)) = (&self.words, &other.words) else {
            return false;
        };
        let shared = a.intersection(b).count();
        let union = a.len() + b.len() - shared;
        shared * 100 >= union * NEAR_PERCENT
    }
}

/// Standing instructions, oldest first, with every repeat folded into the newest copy of its rule (see
/// [`Rule::same`]). The newest copy keeps its own wording and ref, so the newest wording wins, and the counts add up.
fn fold_repeats(list: &[String]) -> Vec<String> {
    let mut kept: Vec<Rule> = Vec::new();
    for rule in list.iter().rev().map(|item| Rule::new(item)) {
        match kept.iter_mut().find(|k| k.same(&rule)) {
            Some(newest) => newest.entry.count = newest.entry.count.saturating_add(rule.entry.count),
            None => kept.push(rule),
        }
    }
    kept.iter().rev().map(|r| r.entry.render()).collect()
}

/// The newest standing instructions, kept whenever they fit, whatever their priority.
const NEWEST_KEPT: usize = 15;
/// Words that make a rule explicit, `|`-separated: +1 in [`priority`].
const STRONG_WORDS: &str = "always|never|must|do not|from now on|make sure|only use|prefer";
/// Negations that also open a descriptive sentence (`they don't mount on the dino`), `|`-separated: -1 without a
/// strong word. The apostrophe is a space in the matched text, so `don't` is `don t`.
const WEAK_WORDS: &str = "don t|dont";

/// Priority of the standing instruction `item` at `index` of `len` (oldest first); higher is kept.
///
/// `index / len` (0 for the oldest, just under 1 for the newest), plus +1 with a strong word and -1 with only a weak
/// one (whole words: `whenever` is not `never`), plus `log2(count)` (`ilog2`: 0 for one, 1 for two or three, 2 for
/// four to seven). The count is sub-linear: five repeats outweigh a strong word.
#[expect(clippy::cast_precision_loss, reason = "list sizes are far below 2^52")]
fn priority(item: &str, index: usize, len: usize) -> f64 {
    let entry = Entry::of(item);
    let text = entry.text.to_lowercase().replace(|c: char| !c.is_alphanumeric(), " ");
    let words = format!(" {text} ");
    let has = |list: &str| list.split('|').any(|w| words.contains(&format!(" {w} ")));
    let weak = f64::from(u8::from(has(WEAK_WORDS)));
    let wording = if has(STRONG_WORDS) { 1.0 } else { -weak };
    index as f64 / len as f64 + wording + f64::from(entry.count.ilog2())
}

/// The standing instructions within `budget` tokens: the newest [`NEWEST_KEPT`] first, then the others by
/// [`priority`], each one kept if it still fits. Kept entries keep their chronological order.
fn keep_by_priority(list: &[String], budget: usize) -> Vec<String> {
    let rank = |i: usize| (i + NEWEST_KEPT >= list.len(), priority(&list[i], i, list.len()), i);
    let mut ranked: Vec<_> = (0..list.len()).map(rank).collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.total_cmp(&a.1)));
    let (mut used, mut keep) = (0, vec![false; list.len()]);
    for (_, _, i) in ranked {
        let size = tokens(&list[i]);
        if used + size <= budget {
            used += size;
            keep[i] = true;
        }
    }
    list.iter().zip(keep).filter(|p| p.1).map(|p| p.0.clone()).collect()
}

/// `- ` items of a section; indented lines continue the item before them.
fn items(lines: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in lines {
        match (line.strip_prefix("  "), out.last_mut()) {
            (Some(more), Some(last)) => {
                last.push('\n');
                last.push_str(more);
            }
            _ if line.trim().is_empty() => {}
            _ => out.push(line.strip_prefix("- ").unwrap_or(line).trim_end().to_owned()),
        }
    }
    out
}

/// A list line without its bullet or number.
fn unbullet(line: &str) -> &str {
    let t = line.trim();
    let rest = t.trim_start_matches(|c: char| c.is_ascii_digit());
    let rest = if rest.len() < t.len() {
        rest.strip_prefix(['.', ')']).unwrap_or(t)
    } else {
        t
    };
    rest.strip_prefix(['-', '*', '•']).unwrap_or(rest).trim()
}

/// The sections of a previous summary.
pub(crate) fn parse(text: &str) -> Sections {
    let first = text.trim_start().lines().next().unwrap_or("");
    let structured = is_bracket(first) || first == SEPARATOR;
    let mut parts: Vec<Vec<&str>> = vec![Vec::new()];
    for line in text.lines() {
        if line == SEPARATOR {
            if structured {
                parts.push(Vec::new());
            }
        } else if let Some(part) = parts.last_mut() {
            part.push(line);
        }
    }
    if parts.len() > 1
        && parts
            .last()
            .is_some_and(|p| p.join(" ").to_lowercase().contains("recall"))
    {
        parts.pop();
    }
    let mut s = Sections::default();
    let head = parts.remove(0);
    s.brief = parts
        .concat()
        .into_iter()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();
    let mut fenced = false;
    let mut heading = String::new();
    let mut body: Vec<String> = Vec::new();
    for line in head {
        // Inside an item (its lines are indented) a fence is text: the item may have been cut before the other one.
        let item = line.starts_with("  ") && is_bracket(&heading) && title(&heading) != EARLIER;
        fenced ^= !item && line.trim_start().starts_with("```");
        if !fenced && (is_bracket(line) || is_markdown(line)) {
            absorb(&mut s, &heading, std::mem::take(&mut body));
            line.clone_into(&mut heading);
        } else {
            body.push(line.to_owned());
        }
    }
    absorb(&mut s, &heading, body);
    s
}

/// Files of pi-vcc's `- Modified: a, b` lines as working-set cards, newest first.
fn file_cards(lines: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for line in lines {
        let Some((cat, list)) = line.strip_prefix("- ").and_then(|l| l.split_once(": ")) else {
            continue;
        };
        let flag = if cat == "Read" { "R" } else { "W" };
        let list = list
            .split_once(") ")
            .filter(|(m, _)| m.starts_with("(+"))
            .map_or(list, |(_, l)| l);
        out.extend(
            list.rsplit(", ")
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(|p| format!("{p} {flag}")),
        );
    }
    out
}

/// Files one previous section into `s`.
fn absorb(s: &mut Sections, heading: &str, lines: Vec<String>) {
    let bracket = is_bracket(heading);
    match (bracket, title(heading)) {
        (true, "Standing Instructions") => {
            for item in items(&lines) {
                match item.strip_prefix(PIN) {
                    Some(rule) => s.pinned.push(rule.to_owned()),
                    // Older summaries kept the receipt of a question as its answer.
                    None if item.starts_with(ASK_START) && item.contains(&format!(") A: {ASK_RECEIPT}")) => {}
                    None => s.instructions.push(Entry::of(&item).render()),
                }
            }
        }
        (true, "Todo") => s.todo = items(&lines),
        (true, "Decisions") => s.decisions = items(&lines),
        (true, "Working Set") => s.working = items(&lines),
        (true, "Files And Changes") => s.working.extend(file_cards(&lines)),
        (true, "Commands") => s.commands = items(&lines),
        (true, "Commits") => s.commits = items(&lines),
        (true, "User Messages") => {
            s.user = items(&lines);
            if s.user.iter().any(|u| !u.ends_with(')')) {
                s.user.reverse(); // pi-vcc lists them oldest first
            }
        }
        (true, EARLIER) => {
            let kept: Vec<String> = lines.into_iter().filter(|l| !l.trim().is_empty()).collect();
            if !kept.is_empty() {
                s.earlier.push((String::new(), kept));
            }
        }
        (_, t) => {
            let lower = t.to_lowercase();
            let rules = ["constraint", "preference", "instruction", "rule"]
                .iter()
                .any(|w| lower.contains(w));
            let kept: Vec<String> = lines.into_iter().filter(|l| !l.trim().is_empty()).collect();
            if rules && !heading.is_empty() {
                let moved = kept
                    .iter()
                    .map(|l| unbullet(l))
                    .filter(|l| !l.is_empty() && *l != MOVED);
                let moved = moved.filter(|l| !l.starts_with("```"));
                s.pinned.extend(moved.map(str::to_owned));
                s.earlier.push((heading.to_owned(), vec![MOVED.to_owned()]));
            } else if !heading.is_empty() || !kept.is_empty() {
                s.earlier.push((heading.to_owned(), kept));
            }
        }
    }
}

/// `list` without later duplicates (by `key_of`), first occurrence kept.
fn dedupe(list: Vec<String>, key_of: impl Fn(&str) -> String) -> Vec<String> {
    let mut seen = HashSet::new();
    list.into_iter().filter(|i| seen.insert(key_of(i))).collect()
}

/// Rendered size of a `- ` item.
fn tokens(item: &str) -> usize {
    estimate_tokens(item) + 2 + item.matches('\n').count()
}

/// Rendered size of a list.
fn sum(list: &[String]) -> usize {
    list.iter().map(|i| tokens(i)).sum()
}

/// The tokens of an earlier block's lines: they are rendered as they are, each with its newline (no `- `, see [`sum`]).
fn earlier_size(lines: &[String]) -> usize {
    lines.iter().map(|l| estimate_tokens(l) + 1).sum()
}

/// The longest prefix of `list` within `budget` tokens.
fn head_within(mut list: Vec<String>, budget: usize) -> Vec<String> {
    let mut used = 0;
    let keep = list.iter().take_while(|i| {
        used += tokens(i);
        used <= budget
    });
    let n = keep.count();
    list.truncate(n);
    list
}

/// The longest suffix of `list` within `budget` tokens.
fn tail_within(mut list: Vec<String>, budget: usize) -> Vec<String> {
    list.reverse();
    let mut out = head_within(list, budget);
    out.reverse();
    out
}

/// The path of a working-set card (the words before its `R`/`W`/`RW` flag).
fn card_path(card: &str) -> String {
    let words: Vec<&str> = card.split(' ').collect();
    let flag = words
        .iter()
        .rposition(|w| matches!(*w, "R" | "W" | "RW"))
        .unwrap_or(words.len());
    words[..flag].join(" ")
}

/// Budgets the total cap shrinks.
#[derive(Clone, Copy)]
struct Budgets {
    brief: usize,
    user: usize,
    earlier: usize,
    instructions: usize,
}

/// Merges the previous summary's sections with the fresh ones and renders the summary within
/// [`SUMMARY_MAX_TOKENS`]: the brief shrinks first, then user messages, the earlier summary, instructions.
pub(crate) fn summary(prev: Sections, fresh: Sections) -> String {
    let mut s = merge(prev, fresh);
    let mut b = Budgets {
        brief: BRIEF_TOKENS,
        user: USER_TOKENS,
        earlier: EARLIER_TOKENS,
        instructions: INSTRUCTION_TOKENS,
    };
    for _ in 0..4 {
        s = cap(s, b);
        let text = render(&s);
        let Some(mut excess) = estimate_tokens(&text)
            .checked_sub(SUMMARY_MAX_TOKENS)
            .filter(|e| *e > 0)
        else {
            return text;
        };
        let earlier = s
            .earlier
            .iter()
            .map(|(h, l)| estimate_tokens(h) + 1 + earlier_size(l))
            .sum();
        let used = [sum(&s.brief), sum(&s.user), earlier, sum(&s.instructions)];
        let budgets = [&mut b.brief, &mut b.user, &mut b.earlier, &mut b.instructions];
        for (budget, used) in budgets.into_iter().zip(used) {
            let cut = excess.min(used);
            *budget = used - cut;
            excess -= cut;
        }
    }
    clip(&render(&s), SUMMARY_MAX_TOKENS * 4)
}

/// Previous and fresh sections combined (fresh first where a section is newest first).
fn merge(mut prev: Sections, fresh: Sections) -> Sections {
    // A summary of an earlier build kept voice mode's note with the message.
    for item in prev.instructions.iter_mut().chain(&mut prev.user) {
        *item = spidair_types::without_voice_notes(item);
    }
    settle(&mut prev.commands, &fresh.ended);
    let newest_first = |f: Vec<String>, p: Vec<String>| dedupe([f, p].concat(), key);
    let oldest_first = |p: Vec<String>, f: Vec<String>, k: fn(&str) -> String| {
        let mut all = dedupe([p, f].concat().into_iter().rev().collect(), k);
        all.reverse();
        all
    };
    let command_key = |c: &str| key(c.split(" -> ").next().unwrap_or(c));
    let pinned = oldest_first(prev.pinned, fresh.pinned, key);
    let rules: HashSet<String> = pinned.iter().map(|p| key(p)).collect();
    let mut instructions = fold_repeats(&[prev.instructions, fresh.instructions].concat());
    instructions.retain(|i| !rules.contains(&key(&Entry::of(i).text)));
    Sections {
        pinned,
        instructions,
        todo: if fresh.todo.is_empty() { prev.todo } else { fresh.todo },
        decisions: newest_first(fresh.decisions, prev.decisions),
        working: dedupe([fresh.working, prev.working].concat(), card_path),
        commands: oldest_first(prev.commands, fresh.commands, command_key),
        ended: Vec::new(),
        commits: oldest_first(prev.commits, fresh.commits, key),
        user: newest_first(fresh.user, prev.user),
        earlier: [prev.earlier, fresh.earlier].concat(),
        brief: [prev.brief, fresh.brief].concat(),
    }
}

/// `s` with every section within its cap.
fn cap(s: Sections, b: Budgets) -> Sections {
    let skip = |list: Vec<String>, keep: usize| list.into_iter().rev().take(keep).rev().collect();
    Sections {
        pinned: tail_within(s.pinned, PINNED_TOKENS),
        instructions: keep_by_priority(&s.instructions, b.instructions),
        todo: head_within(s.todo, TODO_TOKENS),
        decisions: head_within(s.decisions, DECISION_TOKENS),
        working: s.working.into_iter().take(WORKING_CARDS).collect(),
        commands: skip(s.commands, COMMANDS),
        ended: Vec::new(),
        commits: skip(s.commits, COMMITS),
        user: head_within(s.user, b.user),
        earlier: trim_earlier(s.earlier, b.earlier),
        brief: tail_within(s.brief, b.brief),
    }
}

/// Earlier-summary blocks within `budget` tokens: every heading stays; long lines are cut, then the largest
/// block loses its last line until the blocks fit.
fn trim_earlier(blocks: Vec<(String, Vec<String>)>, budget: usize) -> Vec<(String, Vec<String>)> {
    let mut blocks: Vec<(String, Vec<String>, usize)> = blocks
        .into_iter()
        .map(|(h, lines)| {
            let lines: Vec<String> = lines
                .iter()
                .filter(|l| *l != SEPARATOR)
                .map(|l| clip(l, EARLIER_LINE_CHARS))
                .collect();
            let size = earlier_size(&lines);
            (h, lines, size)
        })
        .collect();
    let mut total: usize = blocks.iter().map(|(h, _, size)| estimate_tokens(h) + 1 + size).sum();
    while total > budget {
        let Some(big) = blocks
            .iter_mut()
            .filter(|b| !b.1.is_empty())
            .reduce(|a, b| if b.2 > a.2 { b } else { a })
        else {
            break;
        };
        let line = big.1.pop().unwrap_or_default();
        let freed = estimate_tokens(&line) + 1;
        big.2 -= freed;
        total -= freed;
    }
    blocks.into_iter().map(|(h, lines, _)| (h, lines)).collect()
}

/// The summary text of `s`; empty when there is nothing to say.
fn render(s: &Sections) -> String {
    let mut out = String::new();
    let rules: Vec<String> = s
        .pinned
        .iter()
        .map(|p| format!("{PIN}{p}"))
        .chain(s.instructions.clone())
        .collect();
    let lists = [
        ("Standing Instructions", &rules),
        ("Todo", &s.todo),
        ("Decisions", &s.decisions),
        ("Working Set", &s.working),
        ("Commands", &s.commands),
        ("Commits", &s.commits),
        ("User Messages", &s.user),
    ];
    for (name, list) in lists.into_iter().filter(|(_, l)| !l.is_empty()) {
        let _ = writeln!(out, "[{name}]");
        for item in list {
            let _ = writeln!(out, "- {}", item.replace('\n', "\n  "));
        }
        out.push('\n');
    }
    if !s.earlier.is_empty() {
        out += "[Earlier Summary]\n";
        for (heading, lines) in &s.earlier {
            for line in std::iter::once(heading).filter(|h| !h.is_empty()).chain(lines) {
                let _ = writeln!(out, "{line}");
            }
        }
        out.push('\n');
    }
    if out.is_empty() && s.brief.is_empty() {
        return out;
    }
    format!(
        "{out}{SEPARATOR}\n\n{}\n\n{SEPARATOR}\n\n{RECALL_NOTE}",
        s.brief.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::tests::{sources, user};

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn a_cut_code_block_in_an_item_does_not_hide_the_next_sections() {
        let text = "[Standing Instructions]\n- never write\n  ```\n  foo (#0)\n\n[Working Set]\n- a.rs W\n\n[User Messages]\n\
                    - look\n  ```\n  let x = 1; … [cut; recall expand #3] (#3)\n\n[Earlier Summary]\n## Goal\nship the heron\n\n\
                    ---\n\n[user] look (#3)\n\n---\n\nuse recall";
        let s = parse(text);
        assert_eq!(s.instructions, ["never write\n```\nfoo (#0)"]);
        assert_eq!(s.working, ["a.rs W"]);
        assert_eq!(s.user, ["look\n```\nlet x = 1; … [cut; recall expand #3] (#3)"]);
        assert_eq!(s.earlier, [("## Goal".to_owned(), vec!["ship the heron".to_owned()])]);
    }

    #[test]
    fn a_count_at_the_limit_does_not_overflow() {
        let rule = "always run the linter first [x18446744073709551615] (#1)".to_owned();
        let folded = fold_repeats(&[rule.clone(), "always run the linter first (#2)".to_owned(), rule]);
        assert_eq!(folded, ["always run the linter first [x18446744073709551615] (#1)"]);
    }

    /// A summary carried "Reply with only a line starting `SPOKEN:`" on after voice had ended (27 December).
    #[test]
    fn a_voice_note_does_not_outlive_its_message() {
        let old = "[Voice mode. Messages tagged [voice], this one included, are speech the user said. Never add more. \
                   Reply with only a line starting `SPOKEN:`.]\n\n[voice] never push to main";
        let kept = render(&Sections {
            instructions: vec![format!("{old} (#1)")],
            user: vec![format!("{old} (#1)")],
            ..Sections::default()
        });
        assert!(kept.contains("SPOKEN:"), "{kept}");
        let phone = format!(
            "[voice] always run the tests [Voice mode. Never {}]",
            "begin without `SPOKEN:`."
        );
        let fresh = crate::extract::sections(&crate::normalize::items(&[crate::Source {
            message: &spidair_types::Message::User(spidair_types::UserMessage::new(phone.as_str())),
            n: Some(9),
        }]));
        let text = summary(parse(&kept), fresh);
        assert!(!text.contains("SPOKEN") && !text.contains("Voice mode"), "{text}");
        assert!(text.contains("[voice] never push to main (#1)"), "{text}");
        assert!(text.contains("[voice] always run the tests (#9)"), "{text}");
    }

    #[test]
    fn own_summary_round_trips() {
        let s = Sections {
            pinned: vec!["model is Haiku".into()],
            instructions: vec!["never push\nsecond line\n  indented".into()],
            todo: vec!["[x] a".into()],
            decisions: vec!["chose b (#3)\n- why".into()],
            working: vec!["src/a b.rs RW 3L".into()],
            commands: vec!["ls -> exit 0: x (#1)".into()],
            ended: Vec::new(),
            commits: vec!["abc1234: c".into()],
            user: vec!["hi (#0)".into()],
            earlier: vec![(String::new(), lines("loose")), ("## Goal".into(), lines("- g\n---"))],
            brief: lines("[user] hi (#0)"),
        };
        let text = summary(Sections::default(), s.clone());
        let mut expected = s;
        expected.earlier[1].1.pop();
        assert_eq!(parse(&text), expected);
        assert_eq!(summary(parse(&text), Sections::default()), text);
        assert_eq!(card_path("src/a b.rs RW 3L"), "src/a b.rs");
        assert_eq!(summary(Sections::default(), Sections::default()), "");
    }

    /// An item is cut at a number of characters, so the fence that closes its code can be gone.
    #[test]
    fn a_fence_that_an_item_lost_hides_no_section() {
        let s = Sections {
            instructions: vec!["always run\n```sh\ncargo test (#4)".into()],
            decisions: vec!["chose b (#3)".into()],
            user: vec!["look\n```\nfn a() (#9)".into(), "hi (#0)".into()],
            earlier: vec![("## Goal".into(), lines("```\n# no heading\n  ```\nport it"))],
            ..Default::default()
        };
        let text = summary(Sections::default(), s.clone());
        assert_eq!(parse(&text), s);
        // A fence at the start of a line is one, also under a heading of ours, and an indented one of another summary, too.
        let foreign = parse("[Todo]\n- a\n```\n[Decisions]\n```\n[Commits]\n- c");
        assert_eq!((foreign.decisions.len(), foreign.commits), (0, vec!["c".to_owned()]));
        let list = parse("## Steps\n- one\n  ```\n# a comment\n  ```\n## Next\n- ship");
        assert_eq!(list.earlier.len(), 2);
    }

    #[test]
    fn an_older_summary_loses_the_receipts_it_kept_as_answers() {
        let text = format!(
            "[Standing Instructions]\n- (Q: Push now?) A: {ASK_RECEIPT} without waiting for an answer. (#7)\n- (Q: Tag?) A: Yes (#8)\n\
             - {ASK_RECEIPT}: never say so (#9)"
        );
        assert_eq!(
            parse(&text).instructions,
            [
                "(Q: Tag?) A: Yes (#8)".to_owned(),
                format!("{ASK_RECEIPT}: never say so (#9)")
            ]
        );
    }

    #[test]
    fn foreign_markdown_keeps_every_heading() {
        let prev = "intro line\n# Handoff\n## Goal\nPort it.\n## Constraints & Preferences\n- subagent default model is \
                    Haiku\n1. never force-push\n```sh\n# not a heading\n```\n---\n### Next Steps\n- ship";
        let s = parse(prev);
        assert_eq!(
            s.pinned,
            ["subagent default model is Haiku", "never force-push", "# not a heading"]
        );
        let text = summary(s, Sections::default());
        for h in [
            "# Handoff",
            "## Goal",
            "## Constraints & Preferences",
            "### Next Steps",
            "intro line",
        ] {
            assert!(text.lines().any(|l| l == h), "{h} lost");
        }
        let again = summary(parse(&text), Sections::default());
        assert_eq!(again, text);
        assert_eq!(parse("just prose").earlier, [(String::new(), lines("just prose"))]);
    }

    #[test]
    fn pi_vcc_summary_merges() {
        let prev = "[Files And Changes]\n- Modified: (+3 earlier) a.rs, b.rs\n- Read: c.md\n\n[Commits]\n- abc1234: x\n\n\
                    [User Messages]\n- old one\n- newer one\n  wrapped\n\n[Session Goal]\n- g\n\n---\n\n[user]\nhello \
                    (#4)\n\n---\n\nUse `vcc_recall` to search. Do not redo work.";
        let s = parse(prev);
        assert_eq!(s.working, ["b.rs W", "a.rs W", "c.md R"]);
        assert_eq!(s.commits, ["abc1234: x"]);
        assert_eq!(s.user, ["newer one\nwrapped", "old one"]);
        assert_eq!(s.earlier, [("[Session Goal]".to_owned(), lines("- g"))]);
        assert_eq!(s.brief, ["[user]", "hello (#4)"]);
        let fresh = Sections {
            working: vec!["a.rs RW 9L".into()],
            ..Default::default()
        };
        assert_eq!(merge(s, fresh).working, ["a.rs RW 9L", "b.rs W", "c.md R"]);
    }

    #[test]
    fn pinned_rules_survive_twenty_compactions_of_new_instructions() {
        let prev = "## Goal\nPort it.\n## Constraints\n- subagent default model is Haiku\n- never force-push main";
        let mut text = summary(parse(prev), Sections::default());
        for round in 0..20 {
            let fresh = Sections {
                instructions: (0..40)
                    .map(|i| format!("always do thing {round}-{i} {}", "y".repeat(200)))
                    .collect(),
                ..Default::default()
            };
            text = summary(parse(&text), fresh);
        }
        let back = parse(&text);
        assert_eq!(
            back.pinned,
            ["subagent default model is Haiku", "never force-push main"]
        );
        assert!(text.contains("[Standing Instructions]\n- (pinned) subagent default model is Haiku\n"));
        assert!(
            back.instructions
                .last()
                .is_some_and(|i| i.starts_with("always do thing 19-39"))
        );
        assert!(estimate_tokens(&text) <= SUMMARY_MAX_TOKENS);
    }

    #[test]
    fn caps_evict_by_priority_and_trim_earlier() {
        let many = |p: &str, k: usize| {
            (0..k)
                .map(|i| format!("{p} {i} {}", "x".repeat(400)))
                .collect::<Vec<_>>()
        };
        // The oldest rule is a directive: it outranks the plain rules between it and the newest 15.
        let mut instructions = many("rule", 40);
        instructions[0] = format!("always {}", instructions[0]);
        let s = Sections {
            instructions,
            commands: many("cmd", 30),
            user: many("user", 30),
            brief: many("brief", 5),
            earlier: vec![("## A".into(), many("a", 60)), ("## B".into(), many("b", 5))],
            ..Default::default()
        };
        let text = summary(Sections::default(), s);
        let back = parse(&text);
        assert!(back.instructions.last().is_some_and(|i| i.starts_with("rule 39")));
        assert!(
            back.instructions
                .first()
                .is_some_and(|i| i.starts_with("always rule 0 ")),
            "{text}"
        );
        assert!(!back.instructions.iter().any(|i| i.starts_with("rule 1 ")), "{text}");
        assert_eq!(back.commands.len(), COMMANDS);
        assert!(back.brief.is_empty() && !back.user.is_empty(), "{text}");
        assert_eq!(
            back.earlier.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(),
            ["## A", "## B"]
        );
        assert!(estimate_tokens(&text) <= SUMMARY_MAX_TOKENS);
        assert_eq!(unbullet("12) x"), "x");
        assert_eq!(unbullet("2024 plan"), "2024 plan");
    }

    #[test]
    fn priority_reads_whole_words_and_counts_sublinearly() {
        let p = |item: &str| priority(item, 0, 1);
        assert!(p("Whenever we merge, keep it (#1)") < p("Never merge this (#2)"));
        assert!(p("Don't keep it (#3)") < p("Keep it (#4)"));
        assert!(p("Keep it [x2] (#5)") > p("Keep it (#6)"));
        assert!(p("Always keep it [x5] (#7)") > p("Never merge this (#8)"));
    }

    #[test]
    fn priority_keeps_repeated_and_directive_rules_over_single_and_weak_ones() {
        // Invented rules, all padded to the size of the fillers (a smaller entry would fill the budget left over).
        // The first two are similar wording (not near-duplicates): one repeated five times, one given once. The next
        // two are equally old: a directive and a descriptive sentence with `don't`.
        let pad = "z".repeat(400);
        let mut instructions = vec![
            format!("Always run cargo through eb on this machine {pad} [x5] (#1)"),
            format!("Run cargo through eb here, not the bare tool {pad} (#2)"),
            format!("Make sure every change goes through the staging branch {pad} (#3)"),
            format!("The saddles don't mount on the dino {pad} (#4)"),
        ];
        instructions.extend((0..30).map(|i| format!("plan item {i} {} (#{})", "y".repeat(400), 10 + i)));
        let text = summary(
            Sections::default(),
            Sections {
                instructions,
                ..Default::default()
            },
        );
        let kept = parse(&text).instructions;
        let at = |prefix: &str| kept.iter().position(|i| i.starts_with(prefix));
        assert!(
            at("Always run cargo").is_some_and(|i| kept[i].ends_with("[x5] (#1)")),
            "{text}"
        );
        assert!(at("Make sure every change").is_some(), "{text}");
        assert!(at("Run cargo through eb here").is_none(), "{text}");
        assert!(at("The saddles").is_none(), "{text}");
        assert!(kept.last().is_some_and(|i| i.starts_with("plan item 29")), "{text}");
        assert!(
            at("Always run cargo") < at("Make sure every change"),
            "kept entries keep their order: {text}"
        );
    }

    fn rules(instructions: &[&str]) -> Sections {
        Sections {
            instructions: instructions.iter().map(|i| (*i).to_owned()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn near_duplicate_rules_match_by_shared_words() {
        let same = |a: &str, b: &str| {
            let (a, b) = (Rule::new(a), Rule::new(b));
            a.same(&b)
        };
        // Rewordings and punctuation changes of one rule (invented wording, not session text).
        assert!(same(
            "Please never run the full workspace build on this machine, always use eb for cargo (#1)",
            "Never run the full workspace build on this machine: use eb for cargo. (#2)",
        ));
        assert!(same(
            "don't push to main without asking me first",
            "dont push to main without asking me first"
        ));
        assert!(!same(
            "Never run the full workspace build on this machine (#1)",
            "Never run the full test suite on this machine (#2)",
        ));
        // Rules under [`NEAR_MIN_WORDS`] words merge only when their keys are equal.
        assert!(!same("dont push", "dont, push"));
        // An ask/answer entry: the answer is the content, so a different answer is a different entry.
        assert!(!same(
            "(Q: Want me to run it?) A: hi (#1)",
            "(Q: Want me to run it?) A: test hi (#2)"
        ));
        assert!(same("always use eb for cargo.", "Always use eb for cargo"));
    }

    #[test]
    fn repeated_rule_reworded_keeps_newest_wording_and_counts_both() {
        let old = "Never run the full workspace build on this machine, use eb for cargo (#3)";
        let new = "Please never run the full workspace build on this machine, always use eb for cargo (#40)";
        let merged = merge(rules(&[old]), rules(&[new])).instructions;
        assert_eq!(
            merged,
            ["Please never run the full workspace build on this machine, always use eb for cargo [x2] (#40)"]
        );
    }

    #[test]
    fn repeat_count_survives_a_round_trip() {
        let text = summary(
            rules(&["always use eb (#1)", "never push main (#2)"]),
            Sections::default(),
        );
        let again = summary(parse(&text), rules(&["always use eb (#9)"]));
        assert!(again.contains("- always use eb [x2] (#9)\n"), "{again}");
        let back = parse(&again);
        assert_eq!(back.instructions, ["never push main (#2)", "always use eb [x2] (#9)"]);
        let third = summary(back, rules(&["always use eb (#12)"]));
        assert_eq!(
            parse(&third).instructions.last().map(String::as_str),
            Some("always use eb [x3] (#12)")
        );
    }

    #[test]
    fn old_summary_without_counts_reads_as_once() {
        let prev = "[Standing Instructions]\n- always run cargo through eb (#4)\n\n---\n\n[user]\nhi";
        let s = parse(prev);
        assert_eq!(s.instructions, ["always run cargo through eb (#4)"]);
        assert_eq!(Entry::of(&s.instructions[0]).count, 1);
        let merged = merge(s, rules(&["always run cargo through eb (#9)"])).instructions;
        assert_eq!(merged, ["always run cargo through eb [x2] (#9)"]);
    }

    #[test]
    fn long_pasted_messages_with_one_rule_sentence_do_not_collide() {
        // Two long pastes with the same rule sentence (the excerpt is all that is kept) and a short message with it.
        let paste = format!(
            "You must pass '--namespace=kube-system' to perform this operation. {}",
            "The command failed with a long error log. ".repeat(40)
        );
        let short = "You must pass '--namespace=kube-system' to perform this operation.";
        let msgs = [user(&paste), user(&paste), user(short)];
        let text = crate::compact(&crate::CompactInput {
            dropped: &sources(&msgs, 30_122),
            previous_summary: None,
            todo: None,
        });
        let kept = parse(&text).instructions;
        assert_eq!(kept.len(), 3, "{text}");
        assert!(kept.iter().all(|i| !i.contains("[x")), "{kept:?}");
    }

    // ---- mutation gaps: parser, entry and budget boundaries ------------------------------------------------------

    #[test]
    fn a_ref_needs_both_of_its_ends() {
        assert!(is_ref("(#12)"));
        assert!(!is_ref("(#12"));
        assert!(!is_ref("no)"));
    }

    #[test]
    fn a_count_is_positive_and_a_ref_is_the_last_word() {
        let zero = Entry::of("rule [x0] (#1)");
        assert_eq!(
            (zero.text.as_str(), zero.count, zero.reference.as_deref()),
            ("rule [x0]", 1, Some("(#1)"))
        );
        let plain = Entry::of("plain words");
        assert_eq!(
            (plain.text.as_str(), plain.count, plain.reference.as_deref()),
            ("plain words", 1, None)
        );
    }

    #[test]
    fn unbullet_keeps_a_leading_dot_that_is_not_a_number_marker() {
        assert_eq!(unbullet(".hidden"), ".hidden");
        assert_eq!(unbullet("12) x"), "x");
    }

    #[test]
    fn a_summary_that_starts_with_a_separator_is_structured() {
        let s = parse("---\na\n---\nb");
        assert_eq!(s.brief, ["a", "b"]);
        assert_eq!(s.earlier.len(), 0);
    }

    #[test]
    fn a_single_part_summary_mentioning_recall_is_not_dropped() {
        assert_eq!(
            parse("use recall to search").earlier,
            [(String::new(), lines("use recall to search"))]
        );
    }

    #[test]
    fn a_rendered_item_counts_its_bullet_and_its_newlines() {
        assert_eq!(tokens("aaaa"), 3);
        assert_eq!(tokens("aaaa\nbbbb"), 6);
    }

    #[test]
    fn trim_earlier_takes_lines_from_the_largest_block_and_counts_its_size() {
        let block = |lines: usize| (String::new(), vec!["word".to_owned(); lines]);
        // Each line is 1 token + 1 = 2; the headings are 1 each: 3 + 8 + 6 + 6 = 23, budget 17 frees three lines.
        let out = trim_earlier(vec![block(4), block(3), block(3)], 17);
        let lens: Vec<usize> = out.iter().map(|(_, l)| l.len()).collect();
        assert_eq!(lens, [2, 2, 3]);
    }

    #[test]
    fn the_final_clip_keeps_a_marker_past_the_short_prefix() {
        let first = format!("src/a.rs R {}MARKER-HERE", "x".repeat(15_000));
        let second = format!("src/b.rs R {}", "y".repeat(20_000));
        let text = summary(
            Sections::default(),
            Sections {
                working: vec![first, second],
                ..Default::default()
            },
        );
        assert!(text.contains("MARKER-HERE"), "len {}", text.len());
        assert!(estimate_tokens(&text) <= SUMMARY_MAX_TOKENS, "len {}", text.len());
    }

    /// Many short earlier lines were budgeted as larger than they are, so none was dropped, and the final clip cut the end off.
    #[test]
    fn many_short_earlier_lines_make_room_so_that_the_recall_note_stays() {
        let lines: Vec<String> = (0..900).map(|n| format!("line {n}")).collect();
        let text = summary(
            Sections {
                earlier: vec![("[Earlier]".into(), lines)],
                ..Default::default()
            },
            Sections {
                working: vec![format!("src/a.rs R {}", "x".repeat(26_000))],
                ..Default::default()
            },
        );
        assert!(
            text.contains("Before re-reading files"),
            "{}",
            &text[text.len() - 200..]
        );
        assert!(text.contains("line 0"), "the oldest lines stay, the last ones go");
        assert!(estimate_tokens(&text) <= SUMMARY_MAX_TOKENS);
    }

    #[test]
    fn a_summary_with_lists_but_no_brief_keeps_the_recall_note() {
        let text = summary(
            Sections::default(),
            Sections {
                user: vec!["hi (#0)".into()],
                ..Default::default()
            },
        );
        assert!(text.contains("[User Messages]"), "{text}");
        assert!(text.contains("Before re-reading files"), "{text}");
    }

    #[test]
    fn trimming_leaves_a_block_that_exactly_fits_the_budget() {
        let block = (String::new(), vec!["word".to_owned(); 2]);
        let out = trim_earlier(vec![block], 5);
        assert_eq!(out[0].1.len(), 2, "exactly at the budget is no overflow");
    }

    #[test]
    fn sections_at_their_own_caps_shrink_to_fit_the_total_cap() {
        // Each section is just under its own cap (100 tokens an item); together they are over the total cap, by more
        // than the brief holds.
        let list = |tag: &str, n: usize| -> Vec<String> {
            (0..n).map(|i| format!("{tag}{i:02} {}", "x".repeat(393))).collect()
        };
        let fresh = Sections {
            instructions: list("rule", 29),
            user: list("user", 19),
            brief: list("brief", 9),
            decisions: list("done", 6),
            ..Default::default()
        };
        let prev = Sections {
            earlier: vec![(String::new(), list("line", 29))],
            ..Default::default()
        };
        let text = summary(prev, fresh);
        let tokens = estimate_tokens(&text);
        assert!(tokens <= SUMMARY_MAX_TOKENS, "{tokens}");
        assert_eq!(text.matches("brief0").count(), 0, "the brief goes first");
        let users = text.matches("- user").count();
        assert!((1..19).contains(&users), "then some user messages: {users}");
        assert_eq!(text.matches("- rule").count(), 29);
        assert_eq!(text.lines().filter(|l| l.starts_with("line")).count(), 29);
    }

    #[test]
    fn an_oversized_summary_drops_only_as_many_earlier_lines_as_it_has_to_and_keeps_the_recall_note() {
        // 22 earlier lines of 100 tokens each, and many headings with nothing under them.
        let mut earlier = vec![("## Notes".to_owned(), vec!["l".repeat(399); 22])];
        earlier.extend(vec![("## s".to_owned(), Vec::new()); 101]);
        let summary_with_card = |len: usize| {
            let prev = Sections {
                earlier: earlier.clone(),
                ..Default::default()
            };
            let fresh = Sections {
                working: vec!["p".repeat(len)],
                ..Default::default()
            };
            summary(prev, fresh)
        };
        // A long working-set card brings the summary to 33,000 characters: 250 tokens over the 8,000 cap.
        let without_card = summary_with_card(1).chars().count() - 1;
        let text = summary_with_card(33_000 - without_card);
        let kept = text.lines().filter(|l| l.starts_with("lll")).count();
        assert_eq!(kept, 19, "three lines of 100 tokens cover the excess");
        assert!(estimate_tokens(&text) <= SUMMARY_MAX_TOKENS);
        assert!(text.ends_with(RECALL_NOTE));
    }
}
