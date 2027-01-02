//! Prompt-cache accounting: for each request the usage the provider reported, its hit rate and its cache bust (if
//! any). The last [`RECENT`] requests and the totals are kept for the report (ported from `formatReport` and
//! `hitRate` in `extensions/cache-control/prefix.ts`). Nothing is emitted as an event: the agent or the TUI reads
//! [`CacheStats`].

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sha2::{Digest as _, Sha256};
use spidair_types::{Message, StopReason, convert_to_llm};

use crate::cache::CacheBust;
use crate::prefix::Fingerprint;

/// How many recent requests are kept.
pub const RECENT: usize = 10;

/// The input side of one response's usage, as the provider reported it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheUsage {
    /// Uncached input tokens.
    pub input: u64,
    /// Input tokens read from the prompt cache.
    pub cache_read: u64,
    /// Input tokens written to the prompt cache.
    pub cache_write: u64,
}

impl CacheUsage {
    /// Input tokens of all three kinds: uncached, read and written.
    pub(crate) fn total(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }

    /// Share of input tokens served from the cache, in percent. `None` when the request had no input tokens.
    #[expect(
        clippy::cast_precision_loss,
        reason = "token counts stay far below 2^52; the rate is a display value"
    )]
    pub fn hit_rate(&self) -> Option<f64> {
        let total = self.total();
        (total > 0).then(|| self.cache_read as f64 / total as f64 * 100.0)
    }
}

/// One request: its usage (zero until the response ends) and the bust it caused, if any.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheStat {
    /// Request number since the provider was created, from 1.
    pub seq: u64,
    /// The model id of the request.
    pub model: String,
    /// The usage the response reported.
    pub usage: CacheUsage,
    /// The bust, when the prompt prefix changed and the cache will be reprocessed.
    pub bust: Option<CacheBust>,
}

/// Request and bust counts since the provider was created.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheTotals {
    /// Requests sent.
    pub requests: u64,
    /// Requests whose prompt prefix changed in a way that busts the cache.
    pub busts: u64,
}

/// The request the next one is compared with (see `cache.rs`). It lives in the shared stats, not in a provider, so a
/// provider built for another model (a model switch) still compares with the last request before it.
#[derive(Debug)]
pub(crate) struct PreviousRequest {
    /// The session it was sent in: a request of another session is not compared with it.
    pub(crate) session: Option<String>,
    /// The model's API (`model.api`).
    pub(crate) api: String,
    /// The model's provider: each one has its own cache, also of a model that others serve under the same id.
    pub(crate) provider: String,
    /// The model id.
    pub(crate) model: String,
    pub(crate) fingerprint: Fingerprint,
    /// Its estimated tokens (Node's `lastEstimate`).
    pub(crate) estimate: u64,
}

/// How a conversation moved back (`/revert`, `/tree`, `/fork`, a dropped prompt): the kept messages and the cache mark
/// of the last answered request in them. The next request that starts with the kept messages unchanged is no bust as
/// long as the mark is within the provider's lifetime and look-back.
#[derive(Debug, Clone)]
pub(crate) struct Rewind {
    /// Count of the kept messages (converted for the model).
    pub(crate) len: usize,
    /// SHA-256 of the kept messages as JSON, to see that none of them changed before the next request.
    pub(crate) digest: [u8; 32],
    /// Index in the kept messages of the first message after the cache mark (the mark is on the message before it).
    pub(crate) after_mark: usize,
    /// When the request that wrote the mark was asked, Unix ms (the answer's timestamp is the request start).
    pub(crate) marked_at: u64,
    /// SHA-256 of the leading components of the request that wrote the mark, when it is known.
    pub(crate) leading: Option<[u8; 32]>,
    /// The messages of that request as it was sent and its answer: what the move back kept and the provider has. 0 when
    /// the request is not known.
    pub(crate) wire_len: usize,
    /// The model of the request that wrote the mark.
    pub(crate) provider: String,
    pub(crate) model: String,
    pub(crate) api: String,
}

/// SHA-256 of the messages as JSON.
pub(crate) fn digest(messages: &[Message]) -> [u8; 32] {
    Sha256::digest(serde_json::to_vec(messages).unwrap_or_default()).into()
}

#[derive(Debug, Clone)]
struct SentHeader {
    /// SHA-256 of the request messages when they were sent.
    messages: [u8; 32],
    /// SHA-256 of the leading components (settings, tools, system, thinking) of that request.
    leading: [u8; 32],
    /// The count of messages in the request body.
    wire_len: usize,
}

#[derive(Debug, Default)]
struct Log {
    seq: u64,
    totals: CacheTotals,
    recent: VecDeque<CacheStat>,
    /// Count of [`CacheStats::forget_previous`] calls.
    forgets: u64,
    previous: Option<PreviousRequest>,
    /// A move back that the next request checks (see [`CacheStats::rewind_to`]).
    rewind: Option<Rewind>,
    /// The digest of each request's messages and of its leading components (settings, tools, system, thinking).
    headers: Vec<SentHeader>,
    /// When this process first made the stats (Unix ms); a mark older than this came from a previous process.
    born_ms: u64,
    /// The previous request that the newest request took out, with the seq of the request that took it: put back when
    /// that request is refused and replaced, so its replacement is compared with the last request sent.
    replaced: Option<(u64, Option<PreviousRequest>)>,
}

/// The cache accounting of a provider. Clone it into [`crate::CacheOptions`] and keep a copy to read the report.
///
/// It also holds the session's native tool changes (which tools the first request declared and which came later as
/// `tool_addition` blocks): they belong to the conversation, not to one provider object. A provider rebuilt after
/// `/login` or for another model gets a clone of these stats and carries on the same record; with a record of its
/// own, its first request declared every loaded tool in the `tools` array and busted the whole cached prefix
/// (2026-12-09: "tool list changed (added subagent, recall)", ~686k tokens, right after a sign-in).
#[derive(Debug, Clone)]
pub struct CacheStats(Arc<Mutex<Log>>, Arc<crate::native_tools::ToolChanges>);

impl Default for CacheStats {
    fn default() -> Self {
        Self(
            Arc::new(Mutex::new(Log {
                born_ms: spidair_types::ids::now_ms(),
                ..Log::default()
            })),
            Arc::default(),
        )
    }
}

impl CacheStats {
    fn lock(&self) -> MutexGuard<'_, Log> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The native tool changes of the session these stats account for, shared by every provider built with them.
    pub(crate) fn tool_changes(&self) -> Arc<crate::native_tools::ToolChanges> {
        Arc::clone(&self.1)
    }

    /// The last [`RECENT`] requests, oldest first.
    pub fn recent(&self) -> Vec<CacheStat> {
        self.lock().recent.iter().cloned().collect()
    }

    /// Requests and busts since the provider was created.
    pub fn totals(&self) -> CacheTotals {
        self.lock().totals
    }

    /// The usage total of the latest request that reported one, 0 when none did (the "last real" of Node's scale).
    pub(crate) fn last_real(&self) -> u64 {
        self.lock()
            .recent
            .iter()
            .rev()
            .map(|s| s.usage.total())
            .find(|t| *t > 0)
            .unwrap_or(0)
    }

    /// Forgets the previous request: the next one is not compared with it. Call it after a compaction, which rewrites
    /// the conversation on purpose (Node's `session_compact`), so the rewrite is not reported as a bust.
    pub fn forget_previous(&self) {
        let mut log = self.lock();
        log.forgets += 1;
        log.previous = None;
        log.rewind = None;
        log.replaced = None;
    }

    /// Records that the conversation moved back to `kept` (the messages now in place): if the next request starts with
    /// them unchanged, the diff of its tail is not a bust (`&[]` clears the record). The cache mark is the last answered
    /// request's in `kept`: the message before its answer.
    pub fn rewind_to(&self, kept: &[Message]) {
        let messages = convert_to_llm(kept);
        let mark = messages.iter().enumerate().rev().find_map(|(i, m)| match m {
            Message::Assistant(a)
                if i > 0
                    && !matches!(a.stop_reason, StopReason::Error | StopReason::Aborted)
                    && a.usage.context_tokens() > 0
                    && a.timestamp > 0 =>
            {
                Some((i, a))
            }
            _ => None,
        });
        let mut log = self.lock();
        let mut wire_len = 0;
        let born = log.born_ms;
        let leading = mark.and_then(|(i, a)| {
            if a.timestamp < born {
                // A resumed session's mark was written by an earlier process that kept no header; a header
                // recorded now for the same messages is not its header.
                return None;
            }
            let written = digest(&messages[..i]);
            // A request can be built and never sent, changing the header under the same messages; only a
            // leading digest shared by every matching header is safe to trust for the mark.
            let mut matching = log.headers.iter().filter(|h| h.messages == written);
            let first = matching.next()?;
            wire_len = first.wire_len + 1;
            matching.all(|h| h.leading == first.leading).then_some(first.leading)
        });
        log.rewind = mark.map(|(i, a)| Rewind {
            len: messages.len(),
            digest: digest(&messages),
            after_mark: i,
            marked_at: a.timestamp,
            leading,
            wire_len,
            provider: a.provider.clone(),
            model: a.model.clone(),
            api: a.api.clone(),
        });
    }

    /// Records the messages digest and the leading components digest of a request about to be sent, so a later move
    /// back can find the settings its cache mark was written under.
    pub(crate) fn remember_header(&self, messages: [u8; 32], leading: [u8; 32], wire_len: usize) {
        self.lock().headers.push(SentHeader {
            messages,
            leading,
            wire_len,
        });
    }

    /// The move back recorded by [`CacheStats::rewind_to`]: the request it applies to checks it. It stays until that
    /// request is sent (see [`CacheStats::finish`]), so a refused request rebuilt is still compared with the kept prefix.
    pub(crate) fn rewind(&self) -> Option<Rewind> {
        self.lock().rewind.clone()
    }

    /// Takes the previous request out, for the next request to compare with.
    pub(crate) fn take_previous(&self) -> Option<PreviousRequest> {
        self.lock().previous.take()
    }

    /// Keeps `request` as the one the next request is compared with.
    pub(crate) fn remember_previous(&self, request: PreviousRequest) {
        self.lock().previous = Some(request);
    }

    /// Keeps the previous request that request `seq` compared with and took out, so it is put back when `seq` is
    /// refused and replaced (see [`CacheStats::restore_previous`]).
    pub(crate) fn keep_replaced(&self, seq: u64, taken: Option<PreviousRequest>) {
        self.lock().replaced = Some((seq, taken));
    }

    /// Puts back the previous request that request `seq` took out: its replacement is compared with the last request
    /// sent, not with the refused one. Does nothing when `seq` did not take the newest one.
    pub(crate) fn restore_previous(&self, seq: u64) {
        let mut log = self.lock();
        if log.replaced.as_ref().is_some_and(|(at, _)| *at == seq)
            && let Some((_, taken)) = log.replaced.take()
        {
            log.previous = taken;
        }
    }

    /// How many times [`CacheStats::forget_previous`] was called.
    pub fn forgets(&self) -> u64 {
        self.lock().forgets
    }

    /// The report: hit rate over the recent requests, the totals, and one line per request.
    pub fn report(&self) -> String {
        format_report(&self.recent(), self.totals())
    }

    /// Records a request about to be sent; its usage is filled in by the ticket when the response ends.
    pub(crate) fn begin(&self, model: &str, bust: Option<CacheBust>) -> CacheTicket {
        let mut log = self.lock();
        log.seq += 1;
        let seq = log.seq;
        log.totals.requests += 1;
        if bust.is_some() {
            log.totals.busts += 1;
        }
        log.recent.push_back(CacheStat {
            seq,
            model: model.to_owned(),
            usage: CacheUsage::default(),
            bust,
        });
        while log.recent.len() > RECENT {
            log.recent.pop_front();
        }
        CacheTicket {
            stats: self.clone(),
            seq,
        }
    }

    fn finish(&self, seq: u64, usage: CacheUsage) {
        let mut log = self.lock();
        log.rewind = None;
        if let Some(stat) = log.recent.iter_mut().find(|s| s.seq == seq) {
            stat.usage = usage;
        }
    }

    /// Takes back a request that was replaced before it was sent (its entry and its counts). An entry already pushed
    /// out of the recent list is left in the totals.
    fn withdraw(&self, seq: u64) {
        self.restore_previous(seq);
        let mut log = self.lock();
        if let Some(pos) = log.recent.iter().position(|s| s.seq == seq)
            && let Some(stat) = log.recent.remove(pos)
        {
            log.totals.requests = log.totals.requests.saturating_sub(1);
            if stat.bust.is_some() {
                log.totals.busts = log.totals.busts.saturating_sub(1);
            }
        }
    }
}

/// Links one in-flight request to its entry in [`CacheStats`].
#[derive(Debug)]
pub(crate) struct CacheTicket {
    stats: CacheStats,
    seq: u64,
}

impl CacheTicket {
    /// Records the usage of the response (an entry already pushed out of the recent list is left alone).
    pub(crate) fn finish(self, usage: CacheUsage) {
        self.stats.finish(self.seq, usage);
    }

    /// The request's number in the cache stats.
    pub(crate) fn seq(&self) -> u64 {
        self.seq
    }

    /// Puts back the previous request the refused one took out (see [`CacheStats::restore_previous`]): the rebuilt
    /// request is compared with the last request sent, not with the refused one.
    pub(crate) fn restore_previous(&self) {
        self.stats.restore_previous(self.seq);
    }

    /// Takes the request back: it was rejected and replaced by a rebuilt one, which records its own ticket.
    pub(crate) fn withdraw(self) {
        self.stats.withdraw(self.seq);
    }
}

fn pct(v: Option<f64>) -> String {
    v.map_or_else(|| "n/a".to_owned(), |v| format!("{v:.1}%"))
}

fn format_report(recent: &[CacheStat], totals: CacheTotals) -> String {
    if recent.is_empty() {
        return "Prompt cache: no requests recorded yet.".to_owned();
    }
    let sum = recent.iter().fold(CacheUsage::default(), |acc, s| CacheUsage {
        input: acc.input + s.usage.input,
        cache_read: acc.cache_read + s.usage.cache_read,
        cache_write: acc.cache_write + s.usage.cache_write,
    });
    let mut lines = vec![format!(
        "Prompt cache: last {} requests, hit rate {}. Total {} requests, {} busts.",
        recent.len(),
        pct(sum.hit_rate()),
        totals.requests,
        totals.busts
    )];
    for s in recent {
        let u = &s.usage;
        let mut line = format!(
            "#{} {}  hit {}  input {}  read {}  write {}",
            s.seq,
            s.model,
            pct(u.hit_rate()),
            u.input,
            u.cache_read,
            u.cache_write
        );
        if let Some(b) = &s.bust {
            let _ = write!(
                line,
                "  BUST: {} (about {} tokens reprocessed)",
                b.reason, b.reprocessed_tokens
            );
        }
        lines.push(line);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(input: u64, cache_read: u64, cache_write: u64) -> CacheUsage {
        CacheUsage {
            input,
            cache_read,
            cache_write,
        }
    }

    fn stat(seq: u64, u: CacheUsage, bust: Option<CacheBust>) -> CacheStat {
        CacheStat {
            seq,
            model: "claude-opus".into(),
            usage: u,
            bust,
        }
    }

    #[test]
    fn hit_rate_counts_cache_reads_over_all_input_tokens() {
        assert_eq!(usage(100, 900, 0).hit_rate(), Some(90.0));
        assert_eq!(usage(50, 150, 100).hit_rate(), Some(50.0));
        assert_eq!(usage(200, 0, 800).hit_rate(), Some(0.0));
        assert_eq!(usage(0, 0, 0).hit_rate(), None);
    }

    #[test]
    fn the_empty_report_says_so() {
        assert_eq!(
            format_report(&[], CacheTotals::default()),
            "Prompt cache: no requests recorded yet."
        );
    }

    #[test]
    fn the_report_shows_hit_rate_totals_and_busts() {
        let recent = vec![
            stat(1, usage(100, 900, 0), None),
            stat(
                2,
                usage(0, 0, 1000),
                Some(CacheBust {
                    reason: "system prompt changed".into(),
                    reprocessed_tokens: 3000,
                }),
            ),
        ];
        let text = format_report(&recent, CacheTotals { requests: 7, busts: 1 });
        assert!(text.contains("last 2 requests, hit rate 45.0%"), "{text}");
        assert!(text.contains("Total 7 requests, 1 busts"), "{text}");
        assert!(text.contains("#1 claude-opus  hit 90.0%"), "{text}");
        assert!(
            text.contains("#2 claude-opus  hit 0.0%")
                && text.contains("BUST: system prompt changed (about 3000 tokens reprocessed)"),
            "{text}"
        );
    }

    #[test]
    fn a_request_without_input_tokens_reports_n_a() {
        let recent = vec![stat(1, usage(0, 0, 0), None)];
        assert!(format_report(&recent, CacheTotals { requests: 1, busts: 0 }).contains("hit n/a"));
    }

    #[test]
    fn the_ticket_fills_the_usage_and_only_the_last_ten_are_kept() {
        let stats = CacheStats::default();
        let first = stats.begin("m", None);
        first.finish(usage(10, 90, 0));
        for _ in 0..RECENT {
            let _ = stats.begin("m", None);
        }
        let recent = stats.recent();
        assert_eq!(recent.len(), RECENT);
        assert_eq!(recent[0].seq, 2, "the first request was pushed out");
        assert_eq!(stats.totals(), CacheTotals { requests: 11, busts: 0 });
    }

    #[test]
    fn busts_count_in_the_totals_and_the_report() {
        let stats = CacheStats::default();
        let bust = CacheBust {
            reason: "tool list changed (tool order changed)".into(),
            reprocessed_tokens: 2048,
        };
        let _ = stats.begin("m", Some(bust.clone()));
        assert_eq!(stats.totals(), CacheTotals { requests: 1, busts: 1 });
        assert_eq!(stats.recent()[0].bust, Some(bust));
        assert!(
            stats
                .report()
                .contains("BUST: tool list changed (tool order changed) (about 2048 tokens reprocessed)")
        );
    }

    #[test]
    fn the_tool_changes_are_one_record_per_stats() {
        let stats = CacheStats::default();
        assert!(Arc::ptr_eq(&stats.tool_changes(), &stats.tool_changes()));
    }

    #[test]
    fn the_last_real_total_is_the_latest_reported_one_not_a_request_still_waiting() {
        let stats = CacheStats::default();
        stats.begin("m", None).finish(usage(10, 90, 0));
        let _waiting = stats.begin("m", None);
        assert_eq!(stats.last_real(), 100);
    }

    #[test]
    fn every_forgotten_previous_request_is_counted() {
        let stats = CacheStats::default();
        assert_eq!(stats.forgets(), 0);
        stats.forget_previous();
        assert_eq!(stats.forgets(), 1);
        stats.forget_previous();
        assert_eq!(stats.forgets(), 2);
    }

    #[test]
    fn withdrawing_a_request_takes_back_its_own_entry_and_counts() {
        let stats = CacheStats::default();
        let kept = stats.begin("m", None);
        let bust = CacheBust {
            reason: "tool list changed (added grep)".into(),
            reprocessed_tokens: 5,
        };
        stats.begin("m", Some(bust)).withdraw();
        let seqs: Vec<u64> = stats.recent().iter().map(|s| s.seq).collect();
        assert_eq!(seqs, vec![1], "only the request kept is recorded");
        assert_eq!(stats.totals(), CacheTotals { requests: 1, busts: 0 });
        kept.finish(usage(1, 0, 0));
    }
}
