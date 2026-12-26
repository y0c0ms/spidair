//! Replay gate (docs/engine/VCC-REPLAY.md): replays the compaction points of a synthetic session
//! (`tests/fixtures/replay-session.jsonl`, written by `make_session.py`) and holds `compact()` and recall to the
//! thresholds the study set. The comparison against pi-vcc on real sessions is `examples/replay.rs`.

use crate::common;

use std::error::Error;
use std::path::PathBuf;

use common::measure::is_instruction;
use common::recall;
use common::replay::{self, Baseline, Report};
use common::report::table;
use common::session::{Kind, Session};
use spidair_compact::{CompactInput, SUMMARY_MAX_TOKENS, Source, compact};

/// A copy of the fixture in a temp dir of its own per test (the recall index is written next to it).
fn fixture(test: &str) -> Result<Session, Box<dyn Error>> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("replay").join(test);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("replay-session.jsonl");
    let src =
        PathBuf::from(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
            .join("tests/fixtures/replay-session.jsonl");
    std::fs::copy(src, &path)?;
    Ok(Session::load(&path)?)
}

fn replayed(test: &str) -> Result<Report, Box<dyn Error>> {
    Ok(replay::run(&fixture(test)?, "fixture", None)?)
}

#[expect(clippy::cast_precision_loss, reason = "small counts")]
fn share(t: [usize; 3], k: usize) -> f64 {
    t[k] as f64 / t[0].max(1) as f64
}

#[test]
fn fixture_has_what_the_gate_measures() -> Result<(), Box<dyn Error>> {
    let r = replayed("fixture_has_what_the_gate_measures")?;
    assert_eq!((r.compactions, r.ours.points, r.seeds), (3, 3, 0));
    assert!(r.ours.older[0] > 20, "{:?}", r.ours.older);
    assert!(r.ours.newest[0] >= 3 && r.ours.reread[0] >= 4 && r.ours.lookups[0] >= 3);
    assert!(r.ours.headings[0] >= 6 && r.ours.constraints[1][0] >= 2);
    assert_eq!(r.bad_bash, 1);
    assert_eq!(r.unparsed, 0);
    Ok(())
}

#[test]
fn standing_instructions_are_retained() -> Result<(), Box<dyn Error>> {
    let r = replayed("standing_instructions_are_retained")?;
    assert!(share(r.ours.older, 1) >= 0.9, "older {:?}", r.ours.older);
    assert_eq!(r.ours.newest[1], r.ours.newest[0], "newest {:?}", r.ours.newest);

    // Retained as instructions, not only as words somewhere in the summary: each of the fixture's 28 rules (all
    // dropped by the first compaction) is an entry of [Standing Instructions].
    let s = fixture("standing_instructions_section")?;
    let c = (0..s.entries.len())
        .find(|&i| matches!(s.entries[i].kind, Kind::Compaction { .. }))
        .ok_or("no compaction")?;
    let Kind::Compaction {
        first_kept: Some(kept), ..
    } = s.entries[c].kind
    else {
        return Err("no first kept entry".into());
    };
    let path = s.lineage(c);
    let cut = path.iter().position(|&i| i == kept).ok_or("kept entry off the path")?;
    let msgs = s.messages(&path[..cut], &mut 0)?;
    let dropped: Vec<Source<'_>> = msgs.iter().map(|(n, m)| Source { n: *n, message: m }).collect();
    let summary = compact(&CompactInput {
        dropped: &dropped,
        ..CompactInput::default()
    });
    let section = summary
        .split_once("[Standing Instructions]\n")
        .and_then(|(_, rest)| rest.split("\n\n").next())
        .ok_or("no instructions section")?;
    let rules: Vec<&str> = path[..cut]
        .iter()
        .filter_map(|&i| match &s.entries[i].kind {
            Kind::Message { user: Some(t), .. } if is_instruction(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(rules.len(), 28);
    for rule in rules {
        assert!(section.contains(&format!("- {rule} (#")), "{rule}\n{section}");
    }
    Ok(())
}

#[test]
fn foreign_summary_headings_and_constraints_are_carried() -> Result<(), Box<dyn Error>> {
    let r = replayed("foreign_summary_headings_and_constraints_are_carried")?;
    assert_eq!(r.ours.headings[1], r.ours.headings[0], "{:?}", r.ours.headings);
    assert_eq!(
        r.ours.constraints[1][1], r.ours.constraints[1][0],
        "{:?}",
        r.ours.constraints
    );
    Ok(())
}

#[test]
fn re_read_files_have_a_card() -> Result<(), Box<dyn Error>> {
    let r = replayed("re_read_files_have_a_card")?;
    assert!(share(r.ours.reread, 2) >= 0.8, "{:?}", r.ours.reread);
    Ok(())
}

#[test]
fn todo_survives_and_nothing_panics_or_overflows() -> Result<(), Box<dyn Error>> {
    let r = replayed("todo_survives_and_nothing_panics_or_overflows")?;
    assert!(
        r.ours.todo[0] > 0 && r.ours.todo[1] == r.ours.todo[0],
        "{:?}",
        r.ours.todo
    );
    assert_eq!(r.ours.failures, 0);
    assert!(
        r.ours.tokens.iter().all(|&t| t <= SUMMARY_MAX_TOKENS),
        "{:?}",
        r.ours.tokens
    );
    Ok(())
}

#[test]
fn recall_finds_every_instruction_by_three_rare_words() -> Result<(), Box<dyn Error>> {
    let s = fixture("recall")?;
    let instructions: Vec<usize> = (0..s.entries.len())
        .filter(|&i| matches!(&s.entries[i].kind, Kind::Message { user: Some(t), .. } if is_instruction(t)))
        .collect();
    assert!(instructions.len() > 25);
    let r = recall::run(&s, &instructions)?;
    assert_eq!(r.hits[0], r.targets, "{r:?}");
    // The sample also holds the near-identical "step N" messages, which no query can tell apart.
    let sampled = recall::run(&s, &recall::sample(&s))?;
    assert!(sampled.targets > 40 && sampled.hits[0] >= r.targets, "{sampled:?}");
    Ok(())
}

/// An empty baseline summary retains nothing: the measures are not satisfied by any text.
#[test]
fn empty_baseline_scores_zero_and_the_table_compares() -> Result<(), Box<dyn Error>> {
    let s = fixture("baseline")?;
    let lines = (0..s.entries.len()).filter(|&i| matches!(s.entries[i].kind, Kind::Compaction { .. }));
    let base: Vec<Baseline> = lines
        .map(|i| Baseline {
            line: i as u64,
            error: (i == 0).then(String::new),
            foreign: vec![(1, String::new())],
            ..Baseline::default()
        })
        .collect();
    let r = replay::run(&s, "fixture", Some(&base))?;
    let vcc = r.vcc.clone().ok_or("no baseline score")?;
    assert_eq!((r.matched, vcc.points), (3, 3));
    assert_eq!((vcc.older[1], vcc.newest[1], vcc.reread[1], vcc.todo[1]), (0, 0, 0, 0));
    assert!(r.mismatched > 0 && vcc.ms.iter().all(|&ms| ms == 0.0));
    let rc = recall::run(&s, &recall::sample(&s))?;
    let text = table(&[(r, rc)]);
    println!("{text}");
    assert!(text.contains("instructions, older, strict | 100%"), "{text}");
    Ok(())
}
