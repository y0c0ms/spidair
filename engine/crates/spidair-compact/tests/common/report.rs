//! The plain-text table: ours vs pi-vcc vs delta, plus the study's pi-vcc numbers (VCC-COMPACTION.md, section 3).

use std::fmt::Write;

use super::recall::Recall;
use super::replay::{LATER, Report, Score};

/// A measured value.
#[derive(Clone, Copy)]
enum Val {
    /// hits / items
    Ratio(usize, usize),
    Num(f64),
    None,
}

impl Val {
    #[expect(clippy::cast_precision_loss, reason = "counts are small")]
    fn value(self) -> Option<f64> {
        match self {
            Val::Ratio(_, 0) | Val::None => None,
            Val::Ratio(a, b) => Some(100.0 * a as f64 / b as f64),
            Val::Num(x) => Some(x),
        }
    }

    fn show(self) -> String {
        match (self, self.value()) {
            (Val::Ratio(a, b), Some(p)) => format!("{p:.0}% ({a}/{b})"),
            (Val::Num(_), Some(x)) => format!("{x:.1}"),
            _ => "-".to_owned(),
        }
    }
}

fn delta(ours: Val, vcc: Val) -> String {
    match (ours.value(), vcc.value(), ours) {
        (Some(a), Some(b), Val::Ratio(..)) => format!("{:+.0} pp", a - b),
        (Some(a), Some(b), _) => format!("{:+.1}", a - b),
        _ => "-".to_owned(),
    }
}

/// Median and maximum.
pub(crate) fn median_max(values: &[f64]) -> (f64, f64) {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let med = v.get(v.len() / 2).copied().unwrap_or(0.0);
    (med, v.last().copied().unwrap_or(0.0))
}

#[expect(clippy::cast_precision_loss, reason = "token counts")]
fn tokens(s: &Score) -> Vec<f64> {
    s.tokens.iter().map(|&t| t as f64).collect()
}

type Metric = (&'static str, fn(&Score) -> Val, &'static str);

const METRICS: [Metric; 23] = [
    ("points", |s| Val::Num(f(s.points)), "207"),
    (
        "instructions, 15 newest, strict",
        |s| Val::Ratio(s.newest[1], s.newest[0]),
        "97% (75/77)",
    ),
    (
        "instructions, 15 newest, loose",
        |s| Val::Ratio(s.newest[2], s.newest[0]),
        "-",
    ),
    (
        "instructions, older, strict",
        |s| Val::Ratio(s.older[1], s.older[0]),
        "4% (149/3935)",
    ),
    (
        "instructions, older, loose",
        |s| Val::Ratio(s.older[2], s.older[0]),
        "18% (705/3935)",
    ),
    (
        "instructions, older, strict, directive-only (corrected)",
        |s| Val::Ratio(s.older_directive[1], s.older_directive[0]),
        "-",
    ),
    (
        "instructions, older, loose, directive-only (corrected)",
        |s| Val::Ratio(s.older_directive[2], s.older_directive[0]),
        "-",
    ),
    (
        "re-read files named",
        |s| Val::Ratio(s.reread[1], s.reread[0]),
        "34% (183/543)",
    ),
    (
        "re-read files with a card",
        |s| Val::Ratio(s.reread[2], s.reread[0]),
        "-",
    ),
    (
        "read-only re-reads named",
        |s| Val::Ratio(s.reread_ro[1], s.reread_ro[0]),
        "-",
    ),
    (
        "read-only re-reads with a card",
        |s| Val::Ratio(s.reread_ro[2], s.reread_ro[0]),
        "-",
    ),
    (
        "repeated lookups in summary",
        |s| Val::Ratio(s.lookups[1], s.lookups[0]),
        "20% (51/259)",
    ),
    (
        "repeated lookups with a result",
        |s| Val::Ratio(s.lookups[2], s.lookups[0]),
        "-",
    ),
    (
        "todo present (todo before cut)",
        |s| Val::Ratio(s.todo[1], s.todo[0]),
        "-",
    ),
    (
        "decision lines per point",
        |s| Val::Num(f(s.decisions) / f(s.points.max(1))),
        "-",
    ),
    (
        "foreign headings carried",
        |s| Val::Ratio(s.headings[1], s.headings[0]),
        "0% (0/23)",
    ),
    (
        "foreign constraints, same point",
        |s| Val::Ratio(s.constraints[0][1], s.constraints[0][0]),
        "-",
    ),
    (
        "foreign constraints, +1",
        |s| Val::Ratio(s.constraints[1][1], s.constraints[1][0]),
        "-",
    ),
    (
        "foreign constraints, +5",
        |s| Val::Ratio(s.constraints[2][1], s.constraints[2][0]),
        "-",
    ),
    (
        "foreign constraints, +20",
        |s| Val::Ratio(s.constraints[3][1], s.constraints[3][0]),
        "-",
    ),
    (
        "summary tokens, median",
        |s| Val::Num(median_max(&tokens(s)).0),
        "~2.8k (11.1k chars)",
    ),
    ("summary tokens, max", |s| Val::Num(median_max(&tokens(s)).1), "-"),
    (
        "panics / errors",
        |s| Val::Num(f(s.failures)),
        "throws on non-string bash",
    ),
];
const _: () = assert!(LATER.len() == 4);

#[expect(clippy::cast_precision_loss, reason = "counts")]
fn f(n: usize) -> f64 {
    n as f64
}

/// The comparison table for the total of `reports` (one line per session first).
pub(crate) fn table(reports: &[(Report, Recall)]) -> String {
    let mut out = String::new();
    let mut ours = Score::default();
    let mut vcc: Option<Score> = None;
    let mut recall = Recall::default();
    out += "session | MB | entries | compactions | points | seeds | baseline matched/mismatched | unparsed msgs | non-string bash | \
            index build ms | recall ms median/max\n";
    for (r, rc) in reports {
        let (med, max) = median_max(&rc.ms);
        let _ = writeln!(
            out,
            "{} | {:.0} | {} | {} | {} | {} | {}/{} | {} | {} | {:.0} | {med:.1}/{max:.1}",
            r.name,
            f(usize::try_from(r.bytes).unwrap_or(usize::MAX)) / 1e6,
            r.entries,
            r.compactions,
            r.ours.points,
            r.seeds,
            r.matched,
            r.mismatched,
            r.unparsed,
            r.bad_bash,
            rc.open_ms,
        );
        ours.merge(&r.ours);
        if let Some(v) = &r.vcc {
            vcc.get_or_insert_with(Score::default).merge(v);
        }
        recall.merge(rc);
    }
    out += "\nmetric | ours | pi-vcc | delta | study pi-vcc\n";
    for (name, m, study) in METRICS {
        let (a, b) = (m(&ours), vcc.as_ref().map_or(Val::None, m));
        let _ = writeln!(out, "{name} | {} | {} | {} | {study}", a.show(), b.show(), delta(a, b));
    }
    let times = |s: &Score| median_max(&s.ms);
    let (om, ox) = times(&ours);
    let (vm, vx) = vcc.as_ref().map_or((f64::NAN, f64::NAN), times);
    let _ = writeln!(
        out,
        "compact ms, median/max | {om:.1}/{ox:.1} | {vm:.1}/{vx:.1} | - | 8-58/84"
    );
    recall_rows(&mut out, &recall);
    out
}

fn recall_rows(out: &mut String, r: &Recall) {
    let rows = [
        ("recall top-5, 3 rare words", 0, "97% (124/128)"),
        ("recall top-5, 2 common session words", 1, "34% (44/128)"),
        ("recall top-5, 2 most frequent message words", 2, "34% (44/128)"),
    ];
    for (name, k, study) in rows {
        let _ = writeln!(
            out,
            "{name} | {} | - | - | {study}",
            Val::Ratio(r.hits[k], r.targets).show()
        );
    }
    let (med, max) = median_max(&r.ms);
    let _ = writeln!(
        out,
        "recall ms per query, median/max | {med:.1}/{max:.1} | - | - | 155 ms-3.2 s by size"
    );
}
