//! Replays every recorded compaction point of a session (VCC-COMPACTION.md, section 2).
//!
//! At a point, `dropped` = the lineage entries between the previous cut and this cut, and the previous summary is
//! our own summary of the previous point (chained like pi-vcc). A compaction that drops no message (a port seeded
//! with a foreign summary) is not a point: its recorded summary seeds the chain. Where the previous recorded summary
//! is model-written (markdown headings), a side chain starts from it to see which headings and constraint lines
//! survive 0, 1, 5 and 20 compactions later.

use std::collections::{HashMap, HashSet};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Instant;

use spidair_compact::{CompactInput, Source, compact};

use super::measure::{
    Summary, carries_heading, constraint_lines, is_directive, is_instruction, lookup_key, markdown_headings,
};
use super::session::{Act, Kind, Session};

/// Tool calls looked at after a compaction.
pub(crate) const WINDOW_CALLS: usize = 60;
/// The newest dropped user messages (pi-vcc's `[User Messages]` window).
pub(crate) const NEWEST_USERS: usize = 15;
/// Compactions after a foreign summary at which its constraint lines are checked.
pub(crate) const LATER: [usize; 4] = [0, 1, 5, 20];

/// A summary from the pi-vcc baseline for one point.
#[derive(Debug, Clone, Default)]
pub(crate) struct Baseline {
    /// Line of the compaction entry.
    pub(crate) line: u64,
    /// Messages pi-vcc got (must equal ours).
    pub(crate) dropped: usize,
    pub(crate) summary: String,
    pub(crate) ms: f64,
    pub(crate) error: Option<String>,
    /// Side chain from the foreign summary: (compactions later, summary).
    pub(crate) foreign: Vec<(usize, String)>,
}

/// (items, retained strict, retained loose) or (items, named, with card / with result).
pub(crate) type Tally = [usize; 3];

/// Measures of one summarizer over many points.
#[derive(Debug, Clone, Default)]
pub(crate) struct Score {
    pub(crate) points: usize,
    pub(crate) newest: Tally,
    pub(crate) older: Tally,
    /// The older instructions that are directives (see [`is_directive`]); a separate, corrected measure.
    pub(crate) older_directive: Tally,
    pub(crate) reread: Tally,
    pub(crate) reread_ro: Tally,
    pub(crate) lookups: Tally,
    /// (points with a todo list before the cut, todo present).
    pub(crate) todo: [usize; 2],
    pub(crate) decisions: usize,
    pub(crate) tokens: Vec<usize>,
    pub(crate) ms: Vec<f64>,
    /// Panics (ours) or thrown errors (pi-vcc).
    pub(crate) failures: usize,
    /// (headings in foreign summaries, carried).
    pub(crate) headings: [usize; 2],
    /// Per [`LATER`] offset: (constraint lines, retained strict).
    pub(crate) constraints: [[usize; 2]; 4],
}

/// One session's replay.
#[derive(Debug, Default)]
pub(crate) struct Report {
    pub(crate) name: String,
    pub(crate) bytes: u64,
    pub(crate) entries: usize,
    /// Compactions recorded, seeds among them.
    pub(crate) compactions: usize,
    pub(crate) seeds: usize,
    /// Messages that parse only as `Message::Other`.
    pub(crate) unparsed: usize,
    /// Shell calls with a non-string command in dropped ranges.
    pub(crate) bad_bash: usize,
    /// Baseline points matched, and those among them with a different number of dropped messages.
    pub(crate) matched: usize,
    pub(crate) mismatched: usize,
    pub(crate) ours: Score,
    pub(crate) vcc: Option<Score>,
}

/// What a point asks of any summary.
#[derive(Debug, Default)]
struct Context {
    newest: Vec<String>,
    older: Vec<String>,
    /// The older instructions that are directives.
    older_directive: Vec<String>,
    /// Re-read files and whether they stayed read-only.
    rereads: Vec<(String, bool)>,
    lookups: Vec<String>,
    todo: Option<Vec<String>>,
    /// Foreign previous summary: its headings and constraint lines.
    foreign: Option<(Vec<String>, Vec<String>)>,
}

/// A side chain from a foreign summary.
struct Chain {
    last: usize,
    step: usize,
    constraints: Vec<String>,
    summary: String,
}

/// Replays `session`; `baseline` holds pi-vcc's summaries for the same points.
pub(crate) fn run(session: &Session, name: &str, baseline: Option<&[Baseline]>) -> io::Result<Report> {
    let by_line: HashMap<u64, &Baseline> = baseline.unwrap_or_default().iter().map(|b| (b.line, b)).collect();
    let mut r = Report {
        name: name.to_owned(),
        bytes: session.bytes,
        entries: session.entries.len(),
        vcc: baseline.map(|_| Score::default()),
        ..Report::default()
    };
    let mut ours: HashMap<usize, String> = HashMap::new();
    let mut chains: Vec<Chain> = Vec::new();
    let compactions = session.entries.iter().enumerate();
    for (c, _) in compactions.filter(|(_, e)| matches!(e.kind, Kind::Compaction { .. })) {
        r.compactions += 1;
        let p = Plan::of(session, c);
        let mut unparsed = 0;
        let msgs = session.messages(&p.path[p.prev_cut..p.cut], &mut unparsed)?;
        r.unparsed += unparsed;
        if msgs.is_empty() {
            r.seeds += 1;
            ours.insert(c, recorded(session, c).to_owned());
            continue;
        }
        let dropped: Vec<Source<'_>> = msgs.iter().map(|(n, m)| Source { n: *n, message: m }).collect();
        let ctx = p.context(session);
        r.bad_bash += p
            .acts(session, p.prev_cut..p.cut)
            .filter(|a| **a == Act::BadBash)
            .count();
        let prev_ours = p.prev.and_then(|q| ours.get(&q)).map(String::as_str);
        let (summary, ms, failed) = timed(&dropped, prev_ours);
        r.ours.add(&ctx, &summary, ms, failed);
        advance(&mut chains, &mut r.ours, &dropped, p.prev, c);
        if let (Some((headings, constraints)), Some(q)) = (&ctx.foreign, p.prev) {
            // The side chain only matters for constraint lines; the headings are measured here.
            let (first, ..) = timed(&dropped, Some(recorded(session, q)));
            r.ours.foreign(headings, constraints, 0, &first);
            let chain = (!constraints.is_empty()).then(|| Chain {
                last: c,
                step: 0,
                constraints: constraints.clone(),
                summary: first,
            });
            chains.extend(chain);
        }
        if let (Some(vcc), Some(b)) = (r.vcc.as_mut(), by_line.get(&(c as u64))) {
            r.matched += 1;
            r.mismatched += usize::from(b.dropped != msgs.len());
            vcc.baseline(&ctx, b);
        }
        ours.insert(c, summary);
    }
    Ok(r)
}

/// The recorded summary of compaction `c`.
fn recorded(session: &Session, c: usize) -> &str {
    match &session.entries[c].kind {
        Kind::Compaction { summary, .. } => summary,
        _ => "",
    }
}

/// True for a model-written summary: markdown headings, not pi-vcc / our `[Header]` form.
pub(crate) fn is_foreign(summary: &str) -> bool {
    let first = summary.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    !first.starts_with('[') && !markdown_headings(summary).is_empty()
}

/// `compact()` timed, a panic caught.
fn timed(dropped: &[Source<'_>], previous_summary: Option<&str>) -> (String, f64, bool) {
    let start = Instant::now();
    let out = catch_unwind(AssertUnwindSafe(|| {
        compact(&CompactInput {
            dropped,
            previous_summary,
            todo: None,
        })
    }));
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    match out {
        Ok(s) => (s, ms, false),
        Err(_) => (String::new(), ms, true),
    }
}

/// Moves every side chain whose last point is `prev` on to `point`.
fn advance(chains: &mut Vec<Chain>, score: &mut Score, dropped: &[Source<'_>], prev: Option<usize>, point: usize) {
    for chain in chains.iter_mut().filter(|ch| Some(ch.last) == prev) {
        let (next, ..) = timed(dropped, Some(&chain.summary));
        chain.step += 1;
        chain.last = point;
        chain.summary = next;
        score.foreign(&[], &chain.constraints, chain.step, &chain.summary);
    }
    chains.retain(|ch| ch.step < LATER[3]);
}

/// Where one compaction cuts its lineage.
struct Plan {
    path: Vec<usize>,
    /// Positions in `path`: previous cut, this cut, the compaction entry.
    prev_cut: usize,
    cut: usize,
    at: usize,
    prev: Option<usize>,
}

impl Plan {
    fn of(session: &Session, c: usize) -> Self {
        let path = session.lineage(c);
        let at = path.len() - 1;
        let cut_of = |pos: usize| match session.entries[path[pos]].kind {
            Kind::Compaction { first_kept, .. } => first_kept.and_then(|k| path[..pos].iter().position(|&i| i == k)),
            _ => None,
        };
        let prev_pos = path[..at]
            .iter()
            .rposition(|&i| matches!(session.entries[i].kind, Kind::Compaction { .. }));
        let prev_cut = prev_pos.map_or(0, |q| cut_of(q).unwrap_or(q));
        let cut = cut_of(at).unwrap_or(at).max(prev_cut);
        let prev = prev_pos.map(|q| path[q]);
        Self {
            path,
            prev_cut,
            cut,
            at,
            prev,
        }
    }

    fn acts<'s>(&self, session: &'s Session, range: std::ops::Range<usize>) -> impl Iterator<Item = &'s Act> {
        self.path[range]
            .iter()
            .flat_map(move |&i| match &session.entries[i].kind {
                Kind::Message { acts, .. } => acts.as_slice(),
                _ => &[],
            })
    }

    fn context(&self, session: &Session) -> Context {
        let users: Vec<&str> = self.path[..self.cut]
            .iter()
            .filter_map(|&i| match &session.entries[i].kind {
                Kind::Message { user, .. } => user.as_deref(),
                _ => None,
            })
            .collect();
        let split = users.len().saturating_sub(NEWEST_USERS);
        let instructions = |s: &[&str]| {
            s.iter()
                .filter(|t| is_instruction(t))
                .map(|t| (*t).to_owned())
                .collect()
        };
        let older: Vec<String> = instructions(&users[..split]);
        let older_directive = older.iter().filter(|t| is_directive(t)).cloned().collect();
        let foreign = self.prev.map(|q| recorded(session, q)).filter(|s| is_foreign(s));
        Context {
            newest: instructions(&users[split..]),
            older,
            older_directive,
            todo: self.todo(session),
            foreign: foreign.map(|s| (markdown_headings(s), constraint_lines(s))),
            ..self.window(session)
        }
    }

    /// Task texts of the last five todo calls before the cut (`None`: no todo call).
    fn todo(&self, session: &Session) -> Option<Vec<String>> {
        let calls: Vec<&Vec<String>> = self
            .acts(session, 0..self.cut)
            .filter_map(|a| match a {
                Act::Todo(t) => Some(t),
                _ => None,
            })
            .collect();
        let last = calls.iter().rev().take(5).flat_map(|t| t.iter().cloned());
        (!calls.is_empty()).then(|| last.collect())
    }

    /// Re-read files and repeated lookups in the window after the compaction.
    fn window(&self, session: &Session) -> Context {
        let (mut read_before, mut run_before) = (HashSet::new(), HashSet::new());
        for a in self.acts(session, 0..self.cut) {
            match a {
                Act::Read(p) => drop(read_before.insert(p.clone())),
                Act::Bash(c) => run_before.extend(lookup_key(c)),
                _ => {}
            }
        }
        let tail: HashSet<String> = self.acts(session, self.cut..self.at).filter_map(Act::target).collect();
        let window = window_acts(session, self.path[self.at]);
        let mut rereads: Vec<(String, bool)> = Vec::new();
        let mut lookups: Vec<String> = Vec::new();
        for a in &window {
            match a {
                Act::Read(p)
                    if read_before.contains(p) && !tail.contains(p) && !rereads.iter().any(|(r, _)| r == p) =>
                {
                    rereads.push((p.clone(), true));
                }
                Act::Edit(p) => rereads.iter_mut().filter(|(r, _)| r == p).for_each(|r| r.1 = false),
                Act::Bash(c) => {
                    let key = lookup_key(c).filter(|k| run_before.contains(k) && !tail.contains(k));
                    let new = key.filter(|k| !lookups.contains(k));
                    lookups.extend(new);
                }
                _ => {}
            }
        }
        Context {
            rereads,
            lookups,
            ..Context::default()
        }
    }
}

impl Act {
    /// The file an act touches, or the lookup key of its command.
    fn target(&self) -> Option<String> {
        match self {
            Act::Read(p) | Act::Edit(p) => Some(p.clone()),
            Act::Bash(c) => lookup_key(c),
            _ => None,
        }
    }
}

/// The first [`WINDOW_CALLS`] tool calls after compaction `c` (up to the next compaction).
fn window_acts(session: &Session, c: usize) -> Vec<Act> {
    let mut out = Vec::new();
    for i in session.continuation(c) {
        match &session.entries[i].kind {
            Kind::Compaction { .. } => break,
            Kind::Message { acts, .. } => out.extend(acts.iter().cloned()),
            Kind::Other => {}
        }
        if out.len() >= WINDOW_CALLS {
            break;
        }
    }
    out.truncate(WINDOW_CALLS);
    out
}

impl Score {
    fn add(&mut self, ctx: &Context, text: &str, ms: f64, failed: bool) {
        let s = Summary::new(text);
        self.points += 1;
        self.failures += usize::from(failed);
        self.ms.push(ms);
        self.tokens.push(spidair_compact::estimate_tokens(text));
        retain(&mut self.newest, &s, &ctx.newest);
        retain(&mut self.older, &s, &ctx.older);
        retain(&mut self.older_directive, &s, &ctx.older_directive);
        for (path, read_only) in &ctx.rereads {
            let t = [1, usize::from(s.names(path)), usize::from(s.has_card(path))];
            add(&mut self.reread, t);
            if *read_only {
                add(&mut self.reread_ro, t);
            }
        }
        for c in &ctx.lookups {
            let (named, result) = s.command(c);
            add(&mut self.lookups, [1, usize::from(named), usize::from(result)]);
        }
        if let Some(texts) = ctx.todo.as_ref().filter(|t| !t.is_empty()) {
            let present = texts.iter().any(|t| s.retains(t).is_some_and(|r| r.0));
            self.todo[0] += 1;
            self.todo[1] += usize::from(present);
        }
        self.decisions += s.decisions();
    }

    /// Scores a pi-vcc baseline point: its summary and its side chain from the foreign summary.
    fn baseline(&mut self, ctx: &Context, b: &Baseline) {
        self.add(ctx, &b.summary, b.ms, b.error.is_some());
        let (headings, constraints) = ctx.foreign.clone().unwrap_or_default();
        for (later, text) in &b.foreign {
            let h = if *later == 0 { &headings[..] } else { &[] };
            self.foreign(h, &constraints, *later, text);
        }
    }

    /// Foreign headings (at offset 0) and constraint lines `later` compactions after the foreign summary.
    fn foreign(&mut self, headings: &[String], constraints: &[String], later: usize, text: &str) {
        let s = Summary::new(text);
        for h in headings {
            self.headings[0] += 1;
            self.headings[1] += usize::from(carries_heading(text, h));
        }
        if let Some(slot) = LATER.iter().position(|&l| l == later) {
            for c in constraints {
                self.constraints[slot][0] += 1;
                self.constraints[slot][1] += usize::from(s.retains(c).is_some_and(|r| r.0));
            }
        }
    }

    /// Adds another score (sessions into a total).
    pub(crate) fn merge(&mut self, o: &Score) {
        self.points += o.points;
        for (a, b) in [
            (&mut self.newest, o.newest),
            (&mut self.older, o.older),
            (&mut self.older_directive, o.older_directive),
            (&mut self.reread, o.reread),
            (&mut self.reread_ro, o.reread_ro),
            (&mut self.lookups, o.lookups),
        ] {
            add(a, b);
        }
        (0..2).for_each(|i| {
            self.todo[i] += o.todo[i];
            self.headings[i] += o.headings[i];
        });
        for (a, b) in self.constraints.iter_mut().zip(o.constraints) {
            (0..2).for_each(|i| a[i] += b[i]);
        }
        self.decisions += o.decisions;
        self.tokens.extend(&o.tokens);
        self.ms.extend(&o.ms);
        self.failures += o.failures;
    }
}

fn add(a: &mut Tally, b: Tally) {
    (0..3).for_each(|i| a[i] += b[i]);
}

fn retain(t: &mut Tally, s: &Summary<'_>, items: &[String]) {
    for (strict, loose) in items.iter().filter_map(|i| s.retains(i)) {
        add(t, [1, usize::from(strict), usize::from(loose)]);
    }
}
