//! A session file under random use: two handles that append and branch, reopens (through the index sidecar and without it),
//! a cut last newline or a torn line, and a replacement of the file. Whatever the order, no entry that was appended is lost
//! or doubled, and the file never turns read-only.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;
use std::io::Write as _;
use std::path::Path;

use spidair_session::Session;
use spidair_types::{Message, UserMessage};

/// A small seeded generator (xorshift): the seed of a failing round is in the panic message.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % u64::try_from(n).unwrap()).unwrap()
    }
}

fn append(session: &mut Session, ids: &mut Vec<String>, what: &str) {
    let text = format!("message {}", ids.len());
    let id = session
        .append_message(Message::User(UserMessage::new(text)))
        .unwrap_or_else(|e| panic!("{what}: append: {e}"));
    let leaf = session.leaf_id().map(str::to_owned);
    assert_eq!(leaf.as_deref(), Some(id.as_str()), "{what}: the new entry is the leaf");
    ids.push(id);
}

/// Every appended entry is in the file once, and reads.
fn check(path: &Path, ids: &[String], what: &str) {
    let session = Session::open(path).unwrap_or_else(|e| panic!("{what}: open: {e}"));
    assert!(!session.is_read_only(), "{what}: read-only");
    let mut found: Vec<String> = session.entries().unwrap().iter().map(|e| e.id().to_owned()).collect();
    let mut want = ids.to_vec();
    found.sort();
    want.sort();
    assert_eq!(found, want, "{what}");
    assert!(session.leaf_reaches_root(), "{what}: the chain is whole");
}

fn round(seed: u64) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.jsonl");
    let mut ids = Vec::new();
    let mut first = Session::create_at(&path, dir.path()).unwrap();
    // Half of the rounds are over the size from which a session has an index file.
    let filler = if seed.is_multiple_of(2) { 1_100_000 } else { 10 };
    ids.push(
        first
            .append_message(Message::User(UserMessage::new("x".repeat(filler))))
            .unwrap(),
    );
    let mut handles = [first, Session::open(&path).unwrap()];
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut steps = Vec::new();
    for _ in 0..24 {
        let which = rng.below(2);
        let step = rng.below(8);
        steps.push((which, step));
        let what = format!("seed {seed}, steps {steps:?}");
        match step {
            0..=2 => append(&mut handles[which], &mut ids, &what),
            3 => handles[which] = Session::open(&path).unwrap_or_else(|e| panic!("{what}: open: {e}")),
            4 => {
                let to = ids[rng.below(ids.len())].clone();
                // A handle knows the entries of the other one from its next append on: it can go to those only.
                let known = handles[which].entry(&to).is_ok();
                assert_eq!(handles[which].branch(&to).is_ok(), known, "{what}: branch");
            }
            5 => {
                // A power cut: the last newline is lost, or a part of a line is left. No handle outlives it.
                let bytes = fs::read(&path).unwrap();
                if !bytes.ends_with(b"\n") {
                    continue;
                }
                if rng.below(2) == 0 {
                    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
                    file.set_len(u64::try_from(bytes.len()).unwrap() - 1).unwrap();
                } else {
                    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
                    file.write_all(b"{\"type\":\"message\",\"id\":\"torn").unwrap();
                }
                handles = [Session::open(&path).unwrap(), Session::open(&path).unwrap()];
            }
            6 => {
                // Another program saves the file anew (a sync, an editor).
                let copy = dir.path().join("copy");
                fs::copy(&path, &copy).unwrap();
                fs::rename(&copy, &path).unwrap();
            }
            _ => check(&path, &ids, &what),
        }
    }
    drop(handles);
    check(&path, &ids, &format!("seed {seed}, all of {steps:?}"));
}

#[test]
fn random_use_of_a_session_file_loses_and_doubles_no_entry() {
    // Every append is synced, which takes a hundred times longer on the Windows machines of the gate.
    let rounds = if cfg!(windows) { 20 } else { 300 };
    for seed in 1..=rounds {
        round(seed);
    }
}
