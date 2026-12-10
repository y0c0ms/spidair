//! A seeded chaos run of the `spidair` binary in a pty, as an impatient operator drives it: resizes, key storms, bracketed
//! pastes with hostile payloads, and the Esc/Ctrl/F-key chords. The app must stay up and print no panic, on the terminal
//! or in `spidair.log`, at every size. The run is `#[ignore]`d (it takes seconds per seed); the nightly job runs it with
//! `CHAOS_SEEDS` (a count, default 3) and `CHAOS_STEPS` (actions per run, default 300):
//!
//! `cargo nextest run -p spidair --features gemini --test it --run-ignored only chaos_`
//!
//! A failing run prints its seed and size; `CHAOS_SEED=<n>` replays that one seed.
#![cfg(unix)]

use std::time::Duration;

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{ENTER, Harness, Term, WAIT};

/// The sizes every seed runs at: the smallest the layout must survive, a small one, the default and a large one.
const SIZES: [(u16, u16); 4] = [(20, 6), (40, 12), (80, 24), (213, 48)];

/// Text the operator types: ASCII, the `»«` pair, emoji with a variation selector, a ZWJ sequence, CJK, fullwidth,
/// an RTL mark, combining marks, and a lone control-free tab.
const TEXT: &[&str] = &[
    "hello",
    "»quoted«",
    "🎟\u{FE0F} ticket",
    "👩\u{200D}💻 dev",
    "中文字符",
    "ｆｕｌｌ",
    "\u{200F}rtl\u{200E}",
    "e\u{301}\u{302}",
    "a\tb",
    "/",
    "/resume",
    "@",
];

/// Single keys and chords the operator presses: Esc, Enter, Tab, Backspace, arrows, Home/End, PageUp/PageDown, F-keys,
/// Ctrl letters, and Alt-prefixed letters (ESC then the letter).
const KEYS: &[&[u8]] = &[
    b"\x1b",
    b"\r",
    b"\t",
    b"\x7f",
    b"\x1b[A",
    b"\x1b[B",
    b"\x1b[C",
    b"\x1b[D",
    b"\x1b[H",
    b"\x1b[F",
    b"\x1b[5~",
    b"\x1b[6~",
    b"\x1bOP",
    b"\x1b[15~",
    b"\x1b[17~",
    b"\x1b[21~",
    b"\x1b[24~",
    b"\x01",
    b"\x02",
    b"\x04",
    b"\x0f",
    b"\x12",
    b"\x14",
    b"\x17",
    b"\x1bb",
    b"\x1bf",
    b"\x1b\x1b\x1b",
];

/// Bracketed-paste payloads: huge, unicode, and control characters inside the brackets.
fn paste_payload(rng: &mut Rng) -> Vec<u8> {
    match rng.below(4) {
        0 => vec![b'x'; 64 * 1024],
        1 => "»«👩\u{200D}💻中文\u{200F}é\u{301}".repeat(200).into_bytes(),
        2 => b"line1\nline2\r\n\x07\x1b[31mred\x1b[0m\x00nul\x7f".to_vec(),
        _ => b"/rename \n/new\n".to_vec(),
    }
}

/// A small deterministic generator (xorshift64*): a seed replays the same run.
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub(crate) fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    pub(crate) fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        let index = usize::try_from(self.below(items.len() as u64)).unwrap_or(0);
        &items[index]
    }
}

/// One random terminal size: columns 1 to 213, rows 1 to 48 (a zero size is not a size a terminal reports).
fn random_size(rng: &mut Rng) -> (u16, u16) {
    let cols = u16::try_from(rng.below(213) + 1).unwrap_or(1);
    let rows = u16::try_from(rng.below(48) + 1).unwrap_or(1);
    (cols, rows)
}

/// The child's state and CPU ticks (utime, stime) from `/proc`: a child that is busy grows its ticks, one that stopped
/// reading does not.
fn proc_state(pid: u32) -> String {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    // Fields after the parenthesised command name: state is the first, utime and stime are the 12th and 13th.
    let fields: Vec<&str> = stat.rsplit(')').next().unwrap_or_default().split_whitespace().collect();
    format!(
        "state {} utime {} stime {}",
        fields.first().unwrap_or(&"?"),
        fields.get(11).unwrap_or(&"?"),
        fields.get(12).unwrap_or(&"?")
    )
}

/// Plays `steps` random actions against `term`. Each action is logged before it is sent (and printed under
/// `CHAOS_TRACE`), so a send that blocks names its action. Returns the action log.
fn storm(term: &mut Term, rng: &mut Rng, steps: usize, seed: u64, size: (u16, u16)) -> Vec<String> {
    let trace = std::env::var("CHAOS_TRACE").is_ok();
    let mut log = Vec::new();
    for _ in 0..steps {
        let (label, bytes): (String, Vec<u8>) = match rng.below(10) {
            0 => {
                let (cols, rows) = random_size(rng);
                term.resize(cols, rows);
                (format!("resize {cols}x{rows}"), Vec::new())
            }
            1 | 2 => {
                let text = *rng.pick(TEXT);
                (format!("type {text:?}"), text.as_bytes().to_vec())
            }
            3 => {
                let key = *rng.pick(KEYS);
                (format!("key {key:?}"), key.to_vec())
            }
            4 => ("enter".into(), ENTER.to_vec()),
            5 => {
                let payload = paste_payload(rng);
                let mut bytes = b"\x1b[200~".to_vec();
                bytes.extend_from_slice(&payload);
                bytes.extend_from_slice(b"\x1b[201~");
                (format!("paste {} bytes", payload.len()), bytes)
            }
            _ => {
                let wait = Duration::from_millis(rng.below(40));
                std::thread::sleep(wait);
                (format!("sleep {wait:?}"), Vec::new())
            }
        };
        if trace {
            eprintln!("CHAOS {label}");
        }
        if !bytes.is_empty() && !term.send_within_wait(&bytes) {
            // The app quit on its own (Ctrl+D on an empty editor is a quit the storm sends): the pty is closed, so the
            // write fails. Not a failure; the run ends here.
            if term.exit_code() == Some(0) {
                break;
            }
            let exit = term.exit_code();
            let raw = term.raw();
            let dump = std::env::temp_dir().join(format!("chaos-raw-{seed}-{}x{}.txt", size.0, size.1));
            std::fs::write(&dump, &raw).ok();
            let dump_path = dump.display().to_string();
            let tail: String = raw
                .chars()
                .rev()
                .take(400)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            panic!(
                "a write did not finish (seed {seed} at {size:?}): `{label}` not written within {WAIT:?}; child {:?}, \
                 exit code {exit:?}, panic on the terminal: {}; actions so far: {:?}\nterminal output in {dump_path}; tail: {tail:?}\n{}",
                term.pid().map(proc_state),
                raw.contains("panicked"),
                log.iter().rev().take(12).collect::<Vec<_>>(),
                term.screen()
            );
        }
        log.push(label);
        if !term.is_running() {
            break;
        }
    }
    log
}

/// Runs one seed at one size: the splash, a random storm, then the no-panic check. Panics with the seed, the size and
/// the last actions when the app dies or prints a panic.
fn chaos_run(seed: u64, size: (u16, u16), steps: usize) {
    let h = Harness::new(vec![Reply::Text("ok".into()), Reply::Text("ok".into())]);
    // The storm presses `e` on a file in the edit pane, which runs `$VISUAL`/`$EDITOR` on the terminal. The operator's
    // editor (nano, in the night shell) would own the keys, so Esc and Ctrl+C never reach the app: `true` returns at once.
    let mut term = h.spawn_sized(&[], &[("VISUAL", "true"), ("EDITOR", "true")], size.0, size.1);
    term.wait_for("claud");
    let mut rng = Rng::new(seed ^ (u64::from(size.0) << 32) ^ u64::from(size.1));
    let actions = storm(&mut term, &mut rng, steps, seed, size);
    let tail: Vec<&String> = actions.iter().rev().take(12).collect();
    let log = std::fs::read_to_string(h.agent.join("spidair.log")).unwrap_or_default();
    let context = format!("seed {seed} at {size:?}, last actions {tail:?}");
    assert!(
        !term.raw().contains("panicked"),
        "a panic on the terminal ({context}):\n{}",
        term.raw()
    );
    assert!(!log.contains("panicked"), "a panic in spidair.log ({context}):\n{log}");
    // Ctrl+D on an empty editor is a quit the storm can send: an exit then is fine when its status is 0.
    if let Some(code) = term.exit_code() {
        assert_eq!(code, 0, "the app exited with {code} ({context}):\n{}", term.screen());
        return;
    }
    // The shutdown is part of the run: Esc closes whatever dialog or picker the storm opened, then two Ctrl+C presses
    // (the second within the quit window) must exit the app. An app still working through the storm (a large paste)
    // answers late, so the presses are repeated until it exits, within WAIT. The quit hint is not drawn when it does not
    // fit, so this does not wait for it.
    let deadline = std::time::Instant::now() + WAIT;
    while term.is_running() {
        assert!(
            std::time::Instant::now() < deadline,
            "Esc and Ctrl+C did not quit ({context}):\n{}",
            term.screen()
        );
        for key in [b"\x1b".as_slice(), b"\x1b", b"\x03", b"\x03"] {
            term.send(key);
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// The nightly chaos run: `CHAOS_SEEDS` seeds (default 3), or the one seed `CHAOS_SEED`, at every size.
#[test]
#[ignore = "chaos run: seconds per seed; the nightly job runs it with --run-ignored only"]
fn chaos_storm_all_sizes() {
    let steps: usize = std::env::var("CHAOS_STEPS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);
    let seeds: Vec<u64> = if let Some(seed) = std::env::var("CHAOS_SEED").ok().and_then(|s| s.parse().ok()) {
        vec![seed]
    } else {
        let count: u64 = std::env::var("CHAOS_SEEDS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(3);
        (1..=count).collect()
    };
    for seed in seeds {
        for size in SIZES {
            chaos_run(seed, size, steps);
        }
    }
}

/// A short fixed storm at every size: a quick check of the runner itself (the nightly run includes it).
#[test]
fn chaos_smoke_all_sizes() {
    for size in SIZES {
        chaos_run(7, size, 60);
    }
}
