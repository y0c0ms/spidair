//! The mock's prompt cache of one session: a request writes the prefix up to each of its cache breakpoints, and a later request
//! reads the longest prefix written before that it still starts with, when it has a breakpoint at or after the end of it. A
//! request without breakpoints reads and writes nothing. Not modelled: the time a prefix lives, the smallest prefix the API
//! caches, and how many blocks before a breakpoint it looks back.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use crate::cache_invariant::Unit;

/// The input tokens of one request as the API's `usage` splits them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    /// `cache_read_input_tokens`.
    pub(crate) read: u64,
    /// `cache_creation_input_tokens`.
    pub(crate) written: u64,
    /// `input_tokens`: what comes after the last breakpoint.
    pub(crate) input: u64,
}

/// The prefixes the requests of a session wrote, each as the hash of its units.
#[derive(Default)]
pub(crate) struct PrefixCache {
    written: HashSet<u64>,
}

/// About four characters per token, as the engine estimates.
fn tokens(units: &[Unit]) -> u64 {
    units
        .iter()
        .map(|unit| (unit.text.chars().count() as u64).div_ceil(4))
        .sum()
}

impl PrefixCache {
    /// What the request made of `units` reads and writes; its prefixes are in the cache from then on.
    pub(crate) fn request(&mut self, units: &[Unit]) -> Usage {
        // Only what ends at a breakpoint is written, and nothing after the last one is looked for.
        let marked = units
            .iter()
            .rposition(|unit| unit.breakpoint)
            .map_or(0, |last| last + 1);
        let mut hasher = DefaultHasher::new();
        let mut read = 0;
        let mut prefixes = Vec::new();
        for (end, unit) in (1..).zip(&units[..marked]) {
            unit.text.hash(&mut hasher);
            let prefix = hasher.finish();
            if self.written.contains(&prefix) {
                read = end;
            }
            if unit.breakpoint {
                prefixes.push(prefix);
            }
        }
        self.written.extend(prefixes);
        Usage {
            read: tokens(&units[..read]),
            written: tokens(&units[read..marked]),
            input: tokens(&units[marked..]),
        }
    }
}
