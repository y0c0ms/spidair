//! The voice check before speech (design 6.2; VM-36; F3).

/// The ten test sentences (plain words, no numbers, no symbols).
pub const CHECK_SENTENCES: [&str; 10] = [
    "The build finished without errors.",
    "Please open the settings panel and choose a voice.",
    "The file was saved to the shared folder this morning.",
    "Three tests failed after the last change to the cache.",
    "We can read the summary aloud when the answer is ready.",
    "The network connection came back after a short pause.",
    "Each request keeps the same prefix as the one before it.",
    "Stop speaking when the user starts to talk again.",
    "The review is waiting for a second opinion from the team.",
    "All checks passed and the branch is ready to merge.",
];

/// The largest word error rate that passes (VM-36).
pub const MAX_WER: f64 = 0.15;

/// The result of the check.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    /// Total word errors divided by total reference words.
    pub wer: f64,
    /// Words the transcript added that the sentence does not have.
    pub inserted: usize,
    /// Whether speech may turn on.
    pub passed: bool,
}

/// Word errors of `hypothesis` against `reference` after lower-casing and dropping punctuation:
/// (errors, inserted words, reference words).
#[must_use]
pub fn word_errors(reference: &str, hypothesis: &str) -> (usize, usize, usize) {
    let ref_words = words(reference);
    let hyp_words = words(hypothesis);
    let (ref_len, hyp_len) = (ref_words.len(), hyp_words.len());
    // table[a][b]: the cost of aligning the first a reference words with the first b hypothesis words.
    let mut table = vec![vec![0usize; hyp_len + 1]; ref_len + 1];
    for (a, row) in table.iter_mut().enumerate() {
        row[0] = a;
    }
    for (b, cell) in table[0].iter_mut().enumerate() {
        *cell = b;
    }
    for a in 1..=ref_len {
        for b in 1..=hyp_len {
            let diagonal = table[a - 1][b - 1] + usize::from(ref_words[a - 1] != hyp_words[b - 1]);
            table[a][b] = diagonal.min(table[a - 1][b] + 1).min(table[a][b - 1] + 1);
        }
    }
    // Backtrace: count the hypothesis words that have no reference word.
    let (mut a, mut b, mut inserted) = (ref_len, hyp_len, 0);
    while a > 0 || b > 0 {
        let diagonal =
            a > 0 && b > 0 && table[a][b] == table[a - 1][b - 1] + usize::from(ref_words[a - 1] != hyp_words[b - 1]);
        if diagonal {
            a -= 1;
            b -= 1;
        } else if a > 0 && table[a][b] == table[a - 1][b] + 1 {
            a -= 1;
        } else {
            inserted += 1;
            b -= 1;
        }
    }
    (table[ref_len][hyp_len], inserted, ref_len)
}

fn words(s: &str) -> Vec<String> {
    s.split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

fn ratio_of(a: usize, b: usize) -> f64 {
    f64::from(u32::try_from(a).unwrap_or(u32::MAX)) / f64::from(u32::try_from(b).unwrap_or(u32::MAX))
}

/// Judges the (reference, transcript) pairs of the ten sentences.
#[must_use]
pub fn judge(pairs: &[(String, String)]) -> Outcome {
    let (mut errors, mut inserted, mut words_total) = (0, 0, 0);
    for (reference, hypothesis) in pairs {
        let (e, ins, n) = word_errors(reference, hypothesis);
        errors += e;
        inserted += ins;
        words_total += n;
    }
    if words_total == 0 {
        return Outcome {
            wer: 1.0,
            inserted,
            passed: false,
        };
    }
    // errors / words <= 15 percent, in whole numbers (exact at the limit).
    let within = errors * 100 <= words_total * 15;
    Outcome {
        wer: ratio_of(errors, words_total),
        inserted,
        passed: within && inserted == 0,
    }
}

/// Runs the check: synthesises each sentence at `speed` and `voice`, transcribes it without the vocabulary
/// prompt, and judges the result. A synthesis or transcription error fails the check.
pub fn run<S, T>(speed: f32, voice: &str, synth: S, transcribe: T) -> Outcome
where
    S: Fn(&str, f32, &str) -> Result<Vec<u8>, String>,
    T: Fn(&[u8]) -> Result<String, String>,
{
    let mut pairs = Vec::with_capacity(CHECK_SENTENCES.len());
    for sentence in CHECK_SENTENCES {
        let Ok(audio) = synth(sentence, speed, voice) else {
            return Outcome {
                wer: 1.0,
                inserted: 0,
                passed: false,
            };
        };
        let Ok(heard) = transcribe(&audio) else {
            return Outcome {
                wer: 1.0,
                inserted: 0,
                passed: false,
            };
        };
        pairs.push((sentence.to_owned(), heard));
    }
    judge(&pairs)
}
