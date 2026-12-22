//! Property tests and the seeded fuzz set of the voice agent path (design 8.3, 8.2, 4.3; VM-31, VM-35, VM-39, VM-40).

use proptest::prelude::*;
use spidair_voice::answer::SpokenParser;
use spidair_voice::speech;
use spidair_voice::turn::{Event, Turn};

/// The forbidden shapes of docs/VOICE.md (the speech gate, kept as the fuzz oracle), on the pass output.
/// Returns the name of the first shape found.
fn forbidden_shape(s: &str) -> Option<&'static str> {
    const CHARS: &str = "`<>{}[]|\\~#*_=@$^&\"()";
    if s.chars().any(|c| !(c == ' ' || c.is_ascii_graphic())) {
        return Some("plain ASCII only");
    }
    if s.chars().any(|c| CHARS.contains(c)) {
        return Some("code, markup, path, call or list shape");
    }
    if s.chars().any(|c| c.is_ascii_digit()) {
        return Some("a digit (numbers are read as words)");
    }
    if s.contains("  ") || s.starts_with(' ') || s.ends_with(' ') {
        return Some("spacing");
    }
    if s.contains("http") || s.to_ascii_lowercase().contains("www.") {
        return Some("web address");
    }
    let bytes: Vec<char> = s.chars().collect();
    for w in bytes.windows(3) {
        if w[0].is_ascii_alphanumeric() && w[1] == '.' && w[2].is_ascii_alphanumeric() {
            return Some("dotted name");
        }
    }
    for w in bytes.windows(2) {
        if w[0].is_ascii_alphanumeric() && w[1] == ':' {
            return Some("host:port or time");
        }
    }
    if s.split(' ').any(|t| t.starts_with('-')) {
        return Some("command-line flag");
    }
    if s.starts_with("- ") || s.starts_with("* ") || s.starts_with("+ ") {
        return Some("bullet start");
    }
    let mut run = 1;
    for w in bytes.windows(2) {
        if w[0] == w[1] {
            run += 1;
            if run >= 5 {
                return Some("flood");
            }
        } else {
            run = 1;
        }
    }
    if s.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|t| t.len() >= 24 || (t.len() >= 16 && t.bytes().any(|b| b.is_ascii_digit())))
    {
        return Some("id-like token");
    }
    if s.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| t.len() >= 24) {
        return Some("long token");
    }
    let sentences_without_letters = speech::sentences(s)
        .iter()
        .any(|x| !x.chars().any(|c| c.is_ascii_alphabetic()));
    if sentences_without_letters {
        return Some("a sentence without a letter");
    }
    None
}

/// A small seeded generator (xorshift64*): the fuzz set is the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n).unwrap_or(1)).unwrap_or(0)
    }
}

const FRAGMENTS: &[&str] = &[
    "```",
    "`",
    "fn main() {",
    "}",
    "<div>",
    "</p>",
    "[the docs](https://example.com/a)",
    "https://x.io/p?q=1",
    "src/lib/mod.rs",
    "C:\\Users\\me",
    "v1.2.3",
    "10:30-11:45",
    "42",
    "3.14",
    "99%",
    "1234567890123456789012",
    "\u{1F600}",
    "\u{1}",
    "\t",
    "\r\n",
    "- item",
    "1. item",
    "* bold *",
    "# Head",
    "| a | b |",
    "--verbose",
    "$HOME",
    "a@b.c",
    "x = y",
    "foo(bar)",
    "host:8080",
    "198.51.100.7",
    "hello",
    "world",
    ".",
    "!",
    "?",
    " ",
    "  ",
    "\u{e9}",
    "SPOKEN:",
    "---",
    "__init__",
    "~/x",
    "&amp;",
    "\"quoted\"",
    "'single'",
    "^",
    "%",
    "aaaaaaaaaaaaaaaaaaaa",
    "ab12cd34ef56gh78ij90",
    "\u{7}",
    "cargo.toml",
    "e.g.",
    "call_it()",
    "::",
    "a::b",
    "->",
    "2026-12-20",
    "+1",
    "=>",
    "x*y",
    "--",
];

fn fuzz_string(rng: &mut Rng) -> String {
    let parts = 1 + rng.below(12);
    let mut out = String::new();
    for _ in 0..parts {
        out.push_str(FRAGMENTS[rng.below(FRAGMENTS.len())]);
        out.push_str(["", " ", "\n"][rng.below(3)]);
    }
    out
}

#[test]
fn fuzz_speech_pass_has_no_forbidden_shape() {
    let mut rng = Rng(0x5EED_0053_2026_1220);
    let mut checked = 0;
    for _ in 0..5000 {
        let input = fuzz_string(&mut rng);
        let out = speech::pass(&input);
        if let Some(shape) = forbidden_shape(&out) {
            panic!("input {input:?} -> output {out:?} has a forbidden shape: {shape}");
        }
        let joined = speech::sentences(&out).join(" ");
        assert_eq!(joined, out, "the sentences join back to the output");
        checked += 1;
    }
    assert_eq!(checked, 5000);
}

#[test]
fn fuzz_speech_pass_is_deterministic() {
    let mut rng = Rng(7);
    for _ in 0..500 {
        let input = fuzz_string(&mut rng);
        assert_eq!(speech::pass(&input), speech::pass(&input));
    }
}

/// Answer pieces for the streaming property: markers, numbers, links, code, fences, lists, tables and sentence marks.
const ANSWER_PIECES: &[&str] = &[
    "SPOKEN:",
    " ",
    "\n",
    "\n\n",
    "---",
    ".",
    "!",
    "?",
    "0.2",
    "10",
    "word ",
    "Hi",
    "v1.2.3",
    "[a. b](https://x.io)",
    "[docs",
    "](u)",
    "`x. y`",
    "`",
    "(",
    ")",
    "f(a)",
    "- ",
    "1. ",
    "```",
    "| a |",
    "https://x.y/z",
    "a.b",
    "e.g. ",
    "Sentence one is plain. ",
    "~/x",
    "src/main.rs",
    "99%",
    "1234567890123456789012",
    "\u{e9}",
    "tail.",
];

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    #[test]
    fn proptest_streamed_deltas_match_one_push(
        pieces in proptest::collection::vec(prop::sample::select(ANSWER_PIECES), 0..30),
        cuts in proptest::collection::vec(0usize..400, 0..8),
    ) {
        let text: String = pieces.concat();
        let chars: Vec<char> = text.chars().collect();
        let mut points: Vec<usize> = cuts.iter().map(|c| c % (chars.len() + 1)).collect();
        points.sort_unstable();
        points.dedup();
        let mut streamed = SpokenParser::new();
        let mut got = Vec::new();
        let mut last = 0;
        for &p in points.iter().chain(std::iter::once(&chars.len())) {
            let piece: String = chars[last..p].iter().collect();
            got.extend(streamed.push(&piece));
            last = p;
        }
        got.extend(streamed.finish());
        let mut whole = SpokenParser::new();
        let mut expected = whole.push(&text);
        expected.extend(whole.finish());
        prop_assert_eq!(got, expected, "{:?}", text);
    }

    #[test]
    fn proptest_spoken_parser_never_panics(text in any::<String>(), step in 1usize..40) {
        let mut parser = SpokenParser::new();
        let mut start = 0;
        let chars: Vec<char> = text.chars().collect();
        while start < chars.len() {
            let end = (start + step).min(chars.len());
            let piece: String = chars[start..end].iter().collect();
            let _ = parser.push(&piece);
            start = end;
        }
        let _ = parser.finish();
    }

    #[test]
    fn proptest_speech_pass_has_no_forbidden_shape(text in "[ -~\\n\\t\u{1}-\u{1f}\u{e9}\u{1F600}]{0,200}") {
        let out = speech::pass(&text);
        prop_assert!(forbidden_shape(&out).is_none(), "{:?} -> {:?}", text, out);
    }

    #[test]
    fn proptest_long_letter_runs_are_not_read_out(word in "[a-z]{20,40}", ext in "[a-z]{1,4}", sep in "[.,/:-]") {
        let out = speech::pass(&format!("{word}{sep}{ext}"));
        prop_assert!(
            out.split(|c: char| !c.is_ascii_alphanumeric()).all(|t| t.len() < 24),
            "{:?} -> {:?}", word, out
        );
    }

    #[test]
    fn proptest_cut_rules_hold(sentences in proptest::collection::vec("[A-Za-z ]{1,140}[.!?]", 0..8)) {
        let kept = speech::cut(&sentences);
        prop_assert!(kept.len() <= 3);
        prop_assert!(kept.len() <= sentences.len());
        prop_assert_eq!(&kept[..], &sentences[..kept.len()], "a prefix, cut on a sentence boundary");
        let total: usize = kept.iter().map(|s| s.chars().count()).sum::<usize>() + kept.len().saturating_sub(1);
        prop_assert!(total <= 400, "{total}");
    }

    #[test]
    fn proptest_turn_model_invariants(events in proptest::collection::vec(event_strategy(), 0..80)) {
        let mut turn = Turn::new();
        for event in events {
            let was_running = turn.run_active();
            let delivered_before = turn.delivered().len();
            let is_answer = matches!(event, Event::AgentAnswer { .. });
            let is_tool_end = matches!(event, Event::ToolEnd);
            let is_voice_off = matches!(event, Event::VoiceOff);
            turn.apply(event);
            prop_assert!(turn.check().is_ok(), "{:?}", turn.check());
            if was_running && !is_answer {
                prop_assert!(turn.run_active(), "no event but the answer ends a run (VM-57)");
            }
            if !is_tool_end {
                // Voice off frees the transcript buffers (VM-195): the only other event that may shrink them.
                let after = turn.delivered().len();
                prop_assert!(after <= delivered_before, "steers wait for the tool boundary");
                prop_assert!(after == delivered_before || is_voice_off, "only voice off frees the steers");
            }
        }
    }
}

fn event_strategy() -> impl Strategy<Value = Event> {
    prop_oneof![
        Just(Event::VoiceOn),
        Just(Event::VoiceOff),
        Just(Event::UtteranceStart),
        (0u64..6, "[a-z ]{1,12}").prop_map(|(id, text)| Event::UtteranceEnd { id, text }),
        (0u64..6).prop_map(|id| Event::AckDone { id }),
        (0u64..4, "[A-Za-z ]{1,20}\\.").prop_map(|(generation, sentence)| Event::TtsReady { generation, sentence }),
        Just(Event::TtsFailed),
        Just(Event::AudioDone),
        Just(Event::Stop),
        Just(Event::ToolStart),
        Just(Event::ToolEnd),
        "[A-Za-z ]{1,20}".prop_map(|text| Event::AgentAnswer { text }),
        Just(Event::Resume),
    ]
}
