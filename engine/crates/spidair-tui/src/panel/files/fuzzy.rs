//! The Files tab's name search: the ranking of a query over the paths of a folder (see [`super::index`]).
//!
//! A query is matched against each path, lowercased, and the matches come back in three tiers: a match in the **file
//! name** first (`approval` in `approval.rs`), then a match of **whole words** of the path (`bust` in `src/bust/mod.rs`, a
//! word bounded by `/`, `.`, `_`, `-` or the ends), then a **loose** match, where the query's characters occur in order with
//! anything between them. Inside a tier a prefix of the name comes first, then the shorter path, then the path's own
//! order, so the same query always lists the same way.
//!
//! A home folder has a million paths, more than one frame can match. A [`Ranking`] goes through them a slice at a time, as
//! they arrive, and holds the best [`KEEP`] of the ones it has seen.

use std::cmp::Ordering;
use std::time::Instant;

use super::index::Entry;

/// Matches a ranking keeps, the best ones: more rows than anyone scrolls through. The rest are counted.
pub const KEEP: usize = 1000;
/// Paths matched between two looks at the clock.
const STEP: usize = 512;

/// Which part of a path a query matched, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// The query is inside the file name.
    Name,
    /// The query is a run of whole words of the path.
    Word,
    /// The query's characters occur in order in the path.
    Loose,
}

/// One path the query matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The index of the path in [`super::index::Index::entries`].
    pub at: usize,
    /// How it matched.
    pub tier: Tier,
    /// The characters of the path that matched (indices into its characters, ascending), for the highlight.
    pub hit: Vec<usize>,
}

/// One match while it is being ranked: what decides its place, best first, and the path's index.
#[derive(Debug, Clone, Copy)]
struct Place {
    tier: Tier,
    rank: usize,
    len: usize,
    at: usize,
}

impl Place {
    /// The order of two matches of `entries`, the better one first.
    fn cmp(&self, other: &Self, entries: &[Entry]) -> Ordering {
        let rel = |place: &Self| entries.get(place.at).map(|entry| entry.rel.as_str());
        (self.tier, self.rank, self.len)
            .cmp(&(other.tier, other.rank, other.len))
            .then_with(|| rel(self).cmp(&rel(other)))
    }
}

/// A query on its way through the paths of an index that may still be growing.
#[derive(Debug, Default)]
pub struct Ranking {
    /// The query, trimmed and lowercase. An empty one matches nothing: the caller shows the folder then.
    needle: String,
    /// How many of the index's paths were matched.
    next: usize,
    /// The best matches so far (no order), and the worst place a new one must beat once there are [`KEEP`].
    best: Vec<Place>,
    bar: Option<Place>,
    /// How many paths matched.
    total: usize,
}

impl Ranking {
    /// The ranking of `query`, at the start of the paths.
    #[must_use]
    pub fn new(query: &str) -> Self {
        Self {
            needle: query.trim().to_lowercase(),
            ..Self::default()
        }
    }

    /// Whether every path of `entries` was matched.
    #[must_use]
    pub fn done(&self, entries: &[Entry]) -> bool {
        self.needle.is_empty() || self.next >= entries.len()
    }

    /// How many paths matched so far, the ones past [`KEEP`] included.
    #[must_use]
    pub fn total(&self) -> usize {
        self.total
    }

    /// Goes on through `entries`, the paths `keep` lets through, until `until` or their end. At least one step is made.
    pub fn advance(&mut self, entries: &[Entry], keep: impl Fn(&str) -> bool, until: Option<Instant>) {
        let mut lower = String::new();
        while !self.done(entries) {
            let end = (self.next + STEP).min(entries.len());
            self.step(entries, &keep, end, &mut lower);
            self.next = end;
            if until.is_some_and(|until| Instant::now() >= until) {
                break;
            }
        }
    }

    /// Matches the paths from the next one up to `end`. `lower` is the room for a path in lowercase.
    fn step(&mut self, entries: &[Entry], keep: impl Fn(&str) -> bool, end: usize, lower: &mut String) {
        for (at, entry) in entries.iter().enumerate().take(end).skip(self.next) {
            lowercase(&entry.rel, lower);
            if let Some((tier, rank)) = place(&self.needle, lower).filter(|_| keep(entry.rel.as_str())) {
                let len = entry.rel.len();
                self.add(Place { tier, rank, len, at }, entries);
            }
        }
    }

    /// Counts a match, and keeps it when it is one of the best.
    fn add(&mut self, place: Place, entries: &[Entry]) {
        self.total += 1;
        if self.bar.is_some_and(|bar| place.cmp(&bar, entries).is_gt()) {
            return;
        }
        self.best.push(place);
        if self.best.len() >= KEEP * 4 {
            self.best.select_nth_unstable_by(KEEP - 1, |a, b| a.cmp(b, entries));
            self.best.truncate(KEEP);
            self.bar = self.best.last().copied();
        }
    }

    /// The best matches so far, best first, with the characters that matched.
    #[must_use]
    pub fn found(&self, entries: &[Entry]) -> Vec<Found> {
        let mut best = self.best.clone();
        best.sort_unstable_by(|a, b| a.cmp(b, entries));
        best.truncate(KEEP);
        let mut lower = String::new();
        best.into_iter()
            .filter_map(|place| {
                lowercase(&entries.get(place.at)?.rel, &mut lower);
                Some(Found {
                    at: place.at,
                    tier: place.tier,
                    hit: hits(&self.needle, &lower, place),
                })
            })
            .collect()
    }
}

/// The paths of `entries` the `query` matches and `keep` lets through, best match first (the best [`KEEP`]).
#[must_use]
pub fn rank<F: Fn(&str) -> bool>(query: &str, entries: &[Entry], keep: F) -> Vec<Found> {
    let mut ranking = Ranking::new(query);
    ranking.advance(entries, keep, None);
    ranking.found(entries)
}

/// Writes `text` in lowercase into `out`, whose memory is used again for the next path.
fn lowercase(text: &str, out: &mut String) {
    out.clear();
    if text.is_ascii() {
        out.push_str(text);
        out.make_ascii_lowercase();
    } else {
        out.push_str(&text.to_lowercase());
    }
}

/// The byte the file name of the path `lower` starts at.
fn name_start(lower: &str) -> usize {
    lower.rfind('/').map_or(0, |at| at + 1)
}

/// The byte `needle` starts at in `lower`, inside the file name.
fn in_name(needle: &str, lower: &str) -> Option<usize> {
    let start = name_start(lower);
    Some(start + lower.get(start..)?.find(needle)?)
}

/// How `needle` matches the path `lower` (both lowercase, the needle not empty): its tier, and a rank inside the tier,
/// smaller first. `None` when it does not match at all.
fn place(needle: &str, lower: &str) -> Option<(Tier, usize)> {
    // A prefix of the name ranks first; the rest are equal, so that the shorter path decides (`.pdf` in a home folder
    // lists the near files, not every deep one with a short name).
    if let Some(at) = in_name(needle, lower) {
        return Some((Tier::Name, usize::from(at > name_start(lower))));
    }
    if let Some(at) = word(needle, lower) {
        return Some((Tier::Word, at));
    }
    let (first, last) = loose(needle, lower, |_| {})?;
    Some((Tier::Loose, last - first))
}

/// The byte `needle` starts at in `lower` as a run of whole words.
fn word(needle: &str, lower: &str) -> Option<usize> {
    lower
        .match_indices(needle)
        .find(|(at, _)| {
            let before = lower.get(..*at).and_then(|head| head.chars().next_back());
            let after = lower.get(*at + needle.len()..).and_then(|tail| tail.chars().next());
            before.is_none_or(|c| !c.is_alphanumeric()) && after.is_none_or(|c| !c.is_alphanumeric())
        })
        .map(|(at, _)| at)
}

/// Finds the characters of `needle` in order in `lower`, and tells `each` the index of every one. The first and the last
/// of them, or `None` when one is missing.
fn loose(needle: &str, lower: &str, mut each: impl FnMut(usize)) -> Option<(usize, usize)> {
    let mut wanted = needle.chars();
    let mut want = wanted.next()?;
    let mut first = None;
    for (index, c) in lower.chars().enumerate() {
        if c == want {
            each(index);
            let first = *first.get_or_insert(index);
            match wanted.next() {
                Some(next) => want = next,
                None => return Some((first, index)),
            }
        }
    }
    None
}

/// The characters of the path `lower` that `needle` matched as `place` says.
fn hits(needle: &str, lower: &str, place: Place) -> Vec<usize> {
    match place.tier {
        Tier::Name => in_name(needle, lower).map_or_else(Vec::new, |at| span(char_index(lower, at), needle)),
        Tier::Word => span(char_index(lower, place.rank), needle),
        Tier::Loose => {
            let mut hit = Vec::new();
            loose(needle, lower, |index| hit.push(index));
            hit
        }
    }
}

/// The characters from `from` (a character index) that a `needle` of `needle`'s length covers.
fn span(from: usize, needle: &str) -> Vec<usize> {
    (from..from + needle.chars().count()).collect()
}

/// The character index of byte `at` in `text`.
fn char_index(text: &str, at: usize) -> usize {
    text.get(..at).map_or(0, |head| head.chars().count())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn index_of(paths: &[&str]) -> Vec<Entry> {
        paths.iter().map(|rel| Entry::new((*rel).to_owned(), false)).collect()
    }

    fn names(entries: &[Entry], found: &[Found]) -> Vec<String> {
        found.iter().map(|f| entries[f.at].rel.clone()).collect()
    }

    #[test]
    fn a_file_name_match_ranks_before_a_loose_match() {
        let entries = index_of(&[
            "src/predicted_bust.rs",
            "a/p/p/r/o/v/a/l.txt",
            "docs/approval-flow.md",
            "a/b/approval.rs",
        ]);
        let found = rank("approval", &entries, |_| true);
        assert_eq!(
            names(&entries, &found),
            ["a/b/approval.rs", "docs/approval-flow.md", "a/p/p/r/o/v/a/l.txt"],
            "two name matches, the shorter path first, then the loose one"
        );
        assert_eq!(found[0].tier, Tier::Name);
        assert_eq!(found[2].tier, Tier::Loose);
    }

    #[test]
    fn approval_rs_ranks_before_predicted_bust_rs() {
        // `e` is in the name of `predicted_bust.rs` and only in the path of `approval.rs`'s folder: the name wins.
        let entries = index_of(&["engine/approval.rs", "engine/predicted_bust.rs"]);
        let found = rank("e", &entries, |_| true);
        assert_eq!(
            names(&entries, &found),
            ["engine/predicted_bust.rs", "engine/approval.rs"]
        );
        assert_eq!(found[0].tier, Tier::Name);
        assert_eq!(found[1].tier, Tier::Loose);
    }

    #[test]
    fn a_whole_word_of_the_path_ranks_between_a_name_and_a_loose_match() {
        let entries = index_of(&["bustle/x.rs", "a/bust/mod.rs", "b/cbust.rs", "c/rebus-tool.rs"]);
        let found = rank("bust", &entries, |_| true);
        assert_eq!(
            names(&entries, &found),
            ["b/cbust.rs", "a/bust/mod.rs", "bustle/x.rs", "c/rebus-tool.rs"],
            "the name, then the whole word, then the loose matches by how tight they are"
        );
        assert_eq!(
            found.iter().map(|f| f.tier).collect::<Vec<_>>(),
            [Tier::Name, Tier::Word, Tier::Loose, Tier::Loose]
        );
    }

    #[test]
    fn the_query_is_case_insensitive_and_trimmed() {
        let entries = index_of(&["Docs/README.md"]);
        assert_eq!(rank("  readme ", &entries, |_| true).len(), 1);
        assert!(
            rank("   ", &entries, |_| true).is_empty(),
            "an empty query matches nothing"
        );
    }

    #[test]
    fn a_loose_match_needs_every_character_in_order() {
        let entries = index_of(&["src/panel/files.rs", "src/files/panel.rs"]);
        let found = rank("fpf", &entries, |_| true);
        assert!(
            found.is_empty(),
            "f, p, f in order: `files` then `panel` has no second f"
        );
        let found = rank("spf", &entries, |_| true);
        assert_eq!(
            names(&entries, &found),
            ["src/panel/files.rs"],
            "s, p, f: only the first has an f after its p"
        );
        assert_eq!(found[0].tier, Tier::Loose);
    }

    #[test]
    fn the_matched_characters_are_the_highlight() {
        let entries = index_of(&["engine/approval.rs"]);
        let found = rank("appr", &entries, |_| true);
        // `appr` is at the start of the name `approval.rs`, which begins at character 7.
        assert_eq!(found[0].hit, vec![7, 8, 9, 10]);
    }

    #[test]
    fn keep_drops_the_paths_it_does_not_let_through() {
        let entries = index_of(&["a/one.rs", "a/two.rs"]);
        let changed: HashSet<String> = ["a/two.rs".to_owned()].into_iter().collect();
        let found = rank("a", &entries, |rel| changed.contains(rel));
        assert_eq!(names(&entries, &found), ["a/two.rs"]);
    }

    #[test]
    fn an_extension_lists_the_shorter_path_first_whatever_the_length_of_the_name() {
        let entries = index_of(&["src/work/copy/papers/ucc.pdf", "Downloads/timetable.pdf"]);
        let found = rank(".pdf", &entries, |_| true);
        assert_eq!(
            names(&entries, &found),
            ["Downloads/timetable.pdf", "src/work/copy/papers/ucc.pdf"]
        );
        assert_eq!(found[0].hit, [19, 20, 21, 22]);
    }

    #[test]
    fn a_name_that_starts_with_the_query_comes_before_a_shorter_path() {
        let entries = index_of(&["docs/my-report.md", "docs/report-of-the-year.md"]);
        let found = rank("report", &entries, |_| true);
        assert_eq!(
            names(&entries, &found),
            ["docs/report-of-the-year.md", "docs/my-report.md"]
        );
    }

    #[test]
    fn letters_close_together_rank_before_letters_far_apart_wherever_they_are() {
        // `p` and `f` are two characters apart in the first path and six in the second, which is shorter and earlier.
        let entries = index_of(&["docs/crates/p/f.rs", "panel/files.rs"]);
        let found = rank("pf", &entries, |_| true);
        assert_eq!(names(&entries, &found), ["docs/crates/p/f.rs", "panel/files.rs"]);
    }

    /// The best thousand are the right ones in whatever order the paths arrive. `report-0998.txt` arrives last here, when
    /// the ranking has already thrown the worst ones away: it has a place in the list, though near the end of it.
    #[test]
    fn a_match_that_arrives_late_still_takes_its_place_among_the_best_thousand() {
        let best: Vec<String> = (0..1000).map(|i| format!("d/report-{i:04}.txt")).collect();
        for stride in 1..=40 {
            // 4001 is prime, so each stride visits every number once, 998 as the last one.
            let entries: Vec<Entry> = (1..=4001)
                .map(|i| Entry::new(format!("d/report-{:04}.txt", (i * stride * 97 + 998) % 4001), false))
                .collect();
            assert_eq!(entries[4000].rel, "d/report-0998.txt");
            let found = rank("report", &entries, |_| true);
            assert_eq!(names(&entries, &found), best, "stride {stride}");
        }
    }

    /// A ranking that stops at every step and sees the paths in batches ends with what one pass gives, and it keeps the
    /// best thousand while it counts them all.
    #[test]
    fn a_ranking_in_slices_over_a_growing_index_ends_as_one_pass_does() {
        let mut all: Vec<Entry> = (0..9000)
            .map(|i| Entry::new(format!("d{}/Report-{:04}.txt", i % 13, (i * 7919) % 9000), false))
            .collect();
        all.push(Entry::new("deep/down/report".into(), true));
        let whole = rank("report", &all, |_| true);
        assert_eq!(whole.len(), KEEP);
        assert_eq!(
            all[whole[0].at].rel, "deep/down/report",
            "the last path read is the best match"
        );

        let mut ranking = Ranking::new(" Report ");
        let mut steps = 0;
        for end in [10, 700, 4000, all.len()] {
            while !ranking.done(&all[..end]) {
                ranking.advance(&all[..end], |_| true, Some(Instant::now()));
                steps += 1;
            }
        }
        assert!(steps > 10, "each call stops at the clock: {steps}");
        assert_eq!(ranking.found(&all), whole);
        assert_eq!(ranking.total(), all.len());
    }
}
