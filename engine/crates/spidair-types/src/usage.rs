//! Token usage, cost and stop reasons of a model response.

use serde::{Deserialize, Serialize, Serializer};

/// Largest integer a JS number holds exactly (2^53).
const JS_SAFE_INT: f64 = 9_007_199_254_740_992.0;

/// Serialises an `f64` the way `JSON.stringify` does: whole numbers without a fraction (`0`, not `0.0`), so files
/// written by Pi round-trip to the same JSON values.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's serialize_with passes a reference"
)]
pub(crate) fn js_number<S: Serializer>(v: &f64, s: S) -> Result<S::Ok, S::Error> {
    if v.fract() == 0.0 && v.abs() < JS_SAFE_INT {
        #[expect(clippy::cast_possible_truncation, reason = "whole number below 2^53, checked above")]
        let i = *v as i64;
        s.serialize_i64(i)
    } else {
        s.serialize_f64(*v)
    }
}

/// Why a model response stopped (Pi's `StopReason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StopReason {
    /// Still streaming.
    #[default]
    Pending,
    /// The model finished normally.
    Stop,
    /// The output token limit was reached.
    Length,
    /// The model wants tool calls executed.
    ToolUse,
    /// The request failed.
    Error,
    /// The request was cancelled.
    Aborted,
    /// The provider deferred the answer (batch / background response).
    Deferred,
}

impl StopReason {
    /// Pi's string for this reason (`"toolUse"`, ...).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Stop => "stop",
            Self::Length => "length",
            Self::ToolUse => "toolUse",
            Self::Error => "error",
            Self::Aborted => "aborted",
            Self::Deferred => "deferred",
        }
    }
}

/// Cost of a response in dollars, split like [`Usage`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cost {
    /// Cost of the input tokens.
    #[serde(serialize_with = "js_number")]
    pub input: f64,
    /// Cost of the output tokens.
    #[serde(serialize_with = "js_number")]
    pub output: f64,
    /// Cost of tokens read from the prompt cache.
    #[serde(serialize_with = "js_number")]
    pub cache_read: f64,
    /// Cost of tokens written to the prompt cache.
    #[serde(serialize_with = "js_number")]
    pub cache_write: f64,
    /// Sum of the above (or the provider's own total).
    #[serde(serialize_with = "js_number")]
    pub total: f64,
    /// True when `total` came from the provider instead of being computed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_from_provider: Option<bool>,
}

impl Cost {
    /// Adds `other` to `self`.
    pub fn add(&mut self, other: &Self) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.total += other.total;
        self.total_from_provider = match (self.total_from_provider, other.total_from_provider) {
            (Some(a), Some(b)) => Some(a && b),
            (a, b) => a.or(b),
        };
    }
}

/// Token counts and cost of one response (Pi's `Usage`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    /// Uncached input tokens.
    pub input: u64,
    /// Output tokens (including reasoning).
    pub output: u64,
    /// Input tokens read from the prompt cache.
    pub cache_read: u64,
    /// Input tokens written to the prompt cache.
    pub cache_write: u64,
    /// Of `cache_write`, tokens written with the 1 hour retention.
    #[serde(default, rename = "cacheWrite1h", skip_serializing_if = "Option::is_none")]
    pub cache_write_1h: Option<u64>,
    /// Of `output`, reasoning tokens when the provider reports them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u64>,
    /// All tokens of the request and response.
    pub total_tokens: u64,
    /// Dollar cost.
    #[serde(default)]
    pub cost: Cost,
}

fn add_opt(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)),
    }
}

impl Usage {
    /// Adds `other` to `self` (session totals, compaction, subagent roll-ups).
    pub fn add(&mut self, other: &Self) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.cache_write_1h = add_opt(self.cache_write_1h, other.cache_write_1h);
        self.reasoning = add_opt(self.reasoning, other.reasoning);
        self.total_tokens += other.total_tokens;
        self.cost.add(&other.cost);
    }

    /// Input tokens the model saw: uncached + cache read + cache write.
    pub fn context_tokens(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }
}

impl std::ops::AddAssign<&Usage> for Usage {
    fn add_assign(&mut self, rhs: &Usage) {
        self.add(rhs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn usage(n: u64, cost: f64) -> Usage {
        Usage {
            input: n,
            output: n * 2,
            cache_read: n * 3,
            cache_write: n * 4,
            cache_write_1h: None,
            reasoning: Some(n),
            total_tokens: n * 10,
            cost: Cost {
                input: cost,
                output: cost,
                cache_read: cost,
                cache_write: cost,
                total: cost * 4.0,
                ..Cost::default()
            },
        }
    }

    #[test]
    fn add_sums_every_field() {
        let mut a = usage(1, 0.5);
        let mut b = usage(2, 0.25);
        b.cache_write_1h = Some(7);
        b.cost.total_from_provider = Some(true);
        a += &b;
        assert_eq!(
            (a.input, a.output, a.cache_read, a.cache_write, a.total_tokens),
            (3, 6, 9, 12, 30)
        );
        assert_eq!(a.cache_write_1h, Some(7));
        assert_eq!(a.reasoning, Some(3));
        assert!((a.cost.total - 3.0).abs() < 1e-12);
        assert!((a.cost.cache_read - 0.75).abs() < 1e-12);
        assert_eq!(a.cost.total_from_provider, Some(true));
        a.cost.add(&Cost {
            total_from_provider: Some(false),
            ..Cost::default()
        });
        assert_eq!(a.cost.total_from_provider, Some(false));
        assert_eq!(a.context_tokens(), 3 + 9 + 12);
        let mut none = Usage::default();
        none.add(&Usage::default());
        assert_eq!(none.reasoning, None);
    }

    #[test]
    fn whole_costs_serialise_as_integers() {
        let v = serde_json::to_value(usage(0, 0.0)).unwrap();
        assert_eq!(v["cost"]["total"], json!(0));
        assert_eq!(serde_json::to_string(&v["cost"]["input"]).unwrap(), "0");
        let v = serde_json::to_value(usage(1, 2.5e-7)).unwrap();
        assert_eq!(v["cost"]["input"], json!(2.5e-7));
        assert_eq!(v["cost"]["total"], json!(1e-6));
        let v = serde_json::to_value(Cost {
            input: 1e300,
            ..Cost::default()
        })
        .unwrap();
        assert_eq!(v["input"], json!(1e300));
    }

    #[test]
    fn stop_reason_strings_match_pi() {
        let all = [
            StopReason::Pending,
            StopReason::Stop,
            StopReason::Length,
            StopReason::ToolUse,
            StopReason::Error,
            StopReason::Aborted,
            StopReason::Deferred,
        ];
        for r in all {
            assert_eq!(serde_json::to_value(r).unwrap(), json!(r.as_str()));
            assert_eq!(serde_json::from_value::<StopReason>(json!(r.as_str())).unwrap(), r);
        }
    }
}
