//! When the provider cache has expired: the idle time after which a large re-send pays the full input price, and the
//! question to ask before it. Ported from `extensions/cache-control/expiry.ts`. The prompt itself belongs to the agent
//! (it needs the UI); this module holds the rule and the wording.

use std::time::Duration;

/// Anthropic keeps a prompt cache for 5 minutes.
pub const CACHE_TTL_SHORT: Duration = Duration::from_mins(5);
/// With long retention (`PI_CACHE_RETENTION=long`), 1 hour: the most Anthropic offers.
pub const CACHE_TTL_LONG: Duration = Duration::from_hours(1);
/// Below this context size a re-send is cheap; never ask.
pub const MIN_CONTEXT_TOKENS: u64 = 40_000;

/// The cache retention of the provider: 1 hour with long retention, else 5 minutes.
pub fn cache_ttl(long_retention: bool) -> Duration {
    if long_retention {
        CACHE_TTL_LONG
    } else {
        CACHE_TTL_SHORT
    }
}

/// Whether a prompt sent after `idle` should first ask "compact first?": the cache has expired and the context is
/// large enough that re-sending it matters.
pub fn should_ask_before_resend(idle: Duration, ttl: Duration, context_tokens: u64) -> bool {
    idle > ttl && context_tokens >= MIN_CONTEXT_TOKENS
}

/// Why a message after a pause costs more, e.g. `The provider cache expired: you were away for 75 min and it keeps a
/// conversation for 60 min. All of it, about 812,000 tokens, is sent again.` `tokens` is the size as text.
pub fn expiry_reason(idle: Duration, ttl: Duration, tokens: &str) -> String {
    format!(
        "The provider cache expired: it keeps a conversation for {}, and the last message was {} ago. \
         The whole conversation is sent again, about {tokens} tokens.",
        fmt_idle(ttl),
        fmt_idle(idle),
    )
}

#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "minutes and token counts for display only"
)]
fn fmt_idle(d: Duration) -> String {
    let minutes = (d.as_secs_f64() / 60.0).round() as u64;
    if minutes < 90 {
        format!("{minutes} min")
    } else {
        format!("{:.1} h", minutes as f64 / 60.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: u64 = 60;

    #[test]
    fn a_resend_is_questioned_only_after_the_cache_ttl() {
        let ttl = Duration::from_secs(3600);
        assert!(!should_ask_before_resend(ttl, ttl, MIN_CONTEXT_TOKENS));
        assert!(should_ask_before_resend(
            ttl + Duration::from_secs(1),
            ttl,
            MIN_CONTEXT_TOKENS
        ));
    }

    #[test]
    fn an_idle_time_from_ninety_minutes_is_shown_in_hours() {
        let question = |idle: u64| expiry_reason(Duration::from_secs(idle * 60), Duration::from_secs(3600), "1,000");
        assert!(question(90).contains("was 1.5 h ago"), "{}", question(90));
        assert!(question(89).contains("was 89 min ago"), "{}", question(89));
    }

    #[test]
    fn the_ttl_is_one_hour_with_long_retention_and_five_minutes_without() {
        assert_eq!(cache_ttl(true), CACHE_TTL_LONG);
        assert_eq!(cache_ttl(false), CACHE_TTL_SHORT);
    }

    #[test]
    fn asks_only_when_the_cache_has_expired_and_the_context_is_large() {
        let long = CACHE_TTL_LONG;
        assert!(should_ask_before_resend(Duration::from_secs(61 * MIN), long, 500_000));
        assert!(
            !should_ask_before_resend(Duration::from_secs(30 * MIN), long, 500_000),
            "still cached"
        );
        assert!(
            !should_ask_before_resend(Duration::from_secs(61 * MIN), long, 10_000),
            "small context"
        );
        assert!(
            !should_ask_before_resend(Duration::from_secs(61 * MIN), long, 39_999),
            "just below the minimum"
        );
        assert!(
            should_ask_before_resend(Duration::from_secs(61 * MIN), long, 40_000),
            "at the minimum"
        );
    }

    #[test]
    fn the_reason_gives_idle_time_ttl_and_tokens() {
        assert_eq!(
            expiry_reason(Duration::from_secs(75 * MIN), CACHE_TTL_LONG, "812,000"),
            "The provider cache expired: it keeps a conversation for 60 min, and the last message was 75 min ago. \
             The whole conversation is sent again, about 812,000 tokens."
        );
    }
}
