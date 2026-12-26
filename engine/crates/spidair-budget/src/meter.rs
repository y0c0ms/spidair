// Adapted from oh-my-pi (MIT, Copyright (c) 2025 Mario Zechner), packages/coding-agent/src/session/cost-gate.ts @ v18.20.0.
//! One meter: the turns, tokens and dollars of a scope (a run or a session), checked against [`Limits`].
//!
//! Warning at [`WARN_PERCENT`] of a limit, refusal at 100%. Warnings fire once per kind per meter, as oh-my-pi's
//! cost gate warns once when the spend first reaches `session.warnCost`. Cost arithmetic follows its `usd` format.

use spidair_types::{ModelCost, Usage};

use crate::commitments::Commitment;
use crate::limits::Limits;

/// Percent of a limit at which a warning is due.
pub const WARN_PERCENT: u32 = 80;

/// Relative slack for cost comparisons: decimal dollar amounts are not exact in binary floating point.
const COST_TOLERANCE: f64 = 1e-9;

/// The axis of a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Model turns.
    Turns,
    /// Tokens (input + output + cache writes).
    Tokens,
    /// Dollars.
    Cost,
}

impl Kind {
    fn index(self) -> usize {
        self as usize
    }

    fn label(self) -> &'static str {
        match self {
            Self::Turns => "turns",
            Self::Tokens => "tokens",
            Self::Cost => "cost",
        }
    }
}

/// A warning or a stop for one limit, with its message ready to show.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    /// The limit's axis.
    pub kind: Kind,
    /// Used so far.
    pub used: f64,
    /// The limit.
    pub limit: f64,
    /// `budget: turns 8/10 (80%)` or `budget exceeded: turns 10/10, the run is stopped`.
    pub message: String,
}

/// The state of a meter against a set of limits.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// Every limit is below [`WARN_PERCENT`].
    Ok,
    /// Some limits are at or above [`WARN_PERCENT`] but none is reached.
    Warn(Vec<Notice>),
    /// A limit is reached (100%); the first such limit, in the order turns, tokens, cost.
    Exceeded(Notice),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Ok,
    Warn,
    Over,
}

struct Gauge {
    kind: Kind,
    used: f64,
    limit: f64,
    level: Level,
}

/// Totals of one scope. Read with the getters; change only with [`Meter::record_turn`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Meter {
    turns: u32,
    tokens: u64,
    cost_usd: f64,
    cost_unknown_turns: u32,
    warned: [bool; 3],
    exceeded: [bool; 3],
}

impl Meter {
    /// Adds one model response.
    ///
    /// Tokens are `input + output + cache_write`. Cache reads are left out: they are context reused from an earlier
    /// request, and counting them would charge a long cached conversation against the budget on every turn. Cache
    /// writes are counted: they are new prompt tokens the provider processed and bills at a premium.
    ///
    /// Cost is `usage.cost.total` when the provider reported it (`total_from_provider == Some(true)`), or when it was
    /// computed by the caller from `price` (`Some(false)`, and `price` is known). Without a price a computed cost
    /// is not trusted: it was priced from the same missing prices, so it would count as zero. A turn with no known
    /// cost is cost-unknown ([`Meter::cost_unknown_turns`]); it is left out of the total, never counted as zero.
    /// With no usage cost, the cost is computed from `price` at the base rates; model cost tiers are not applied.
    pub fn record_turn(&mut self, usage: &Usage, price: Option<&ModelCost>) {
        self.turns = self.turns.saturating_add(1);
        self.tokens = self
            .tokens
            .saturating_add(usage.input)
            .saturating_add(usage.output)
            .saturating_add(usage.cache_write);
        match (usage.cost.total_from_provider, price) {
            (Some(true), _) | (Some(false), Some(_)) => self.cost_usd += usage.cost.total,
            (None, Some(p)) => {
                self.cost_usd += per_million(p.input, usage.input)
                    + per_million(p.output, usage.output)
                    + per_million(p.cache_read, usage.cache_read)
                    + per_million(p.cache_write, usage.cache_write);
            }
            (_, None) => {
                self.cost_unknown_turns = self.cost_unknown_turns.saturating_add(1);
            }
        }
    }

    /// This meter with `committed` tokens and dollars added to its totals, for checks: what the process has promised to
    /// its children counts as spent (see [`crate::Commitments`]). The meter itself is not changed.
    #[must_use]
    pub fn with_commitment(&self, committed: &Commitment) -> Self {
        let mut out = self.clone();
        out.tokens = out.tokens.saturating_add(committed.tokens);
        out.cost_usd += committed.cost_usd;
        out
    }

    /// Model turns recorded.
    pub fn turns(&self) -> u32 {
        self.turns
    }

    /// Tokens recorded (see [`Meter::record_turn`] for what counts).
    pub fn tokens(&self) -> u64 {
        self.tokens
    }

    /// Dollars recorded, over the turns whose cost was known.
    pub fn cost_usd(&self) -> f64 {
        self.cost_usd
    }

    /// Turns whose cost was neither reported nor computable (no price). They are left out of [`Meter::cost_usd`].
    pub fn cost_unknown_turns(&self) -> u32 {
        self.cost_unknown_turns
    }

    /// The state against `limits`: [`Status::Exceeded`] if any limit is reached, else [`Status::Warn`] if any is
    /// at 80%, else [`Status::Ok`].
    pub fn check(&self, limits: &Limits) -> Status {
        let gauges = self.gauges(limits);
        if let Some(g) = gauges.iter().find(|g| g.level == Level::Over) {
            return Status::Exceeded(notice(g));
        }
        let warns: Vec<Notice> = gauges.iter().filter(|g| g.level == Level::Warn).map(notice).collect();
        if warns.is_empty() {
            Status::Ok
        } else {
            Status::Warn(warns)
        }
    }

    /// The notices not given before: a warning the first time a limit is at 80%, an exceeded notice the first time
    /// it is reached. Each kind gets each notice at most once per meter.
    pub fn take_new_warnings(&mut self, limits: &Limits) -> Vec<Notice> {
        let mut out = Vec::new();
        for g in self.gauges(limits) {
            let i = g.kind.index();
            match g.level {
                Level::Over if !self.exceeded[i] => {
                    self.exceeded[i] = true;
                    self.warned[i] = true;
                    out.push(notice(&g));
                }
                Level::Warn if !self.warned[i] => {
                    self.warned[i] = true;
                    out.push(notice(&g));
                }
                _ => {}
            }
        }
        out
    }

    fn gauges(&self, limits: &Limits) -> Vec<Gauge> {
        let mut out = Vec::with_capacity(3);
        if let Some(limit) = limits.max_turns {
            let (used, level) = (
                u64::from(self.turns),
                int_level(u64::from(self.turns), u64::from(limit)),
            );
            out.push(Gauge {
                kind: Kind::Turns,
                used: to_f64(used),
                limit: f64::from(limit),
                level,
            });
        }
        if let Some(limit) = limits.max_tokens {
            let level = int_level(self.tokens, limit);
            out.push(Gauge {
                kind: Kind::Tokens,
                used: to_f64(self.tokens),
                limit: to_f64(limit),
                level,
            });
        }
        if let Some(limit) = limits.max_cost_usd {
            let level = cost_level(self.cost_usd, limit);
            out.push(Gauge {
                kind: Kind::Cost,
                used: self.cost_usd,
                limit,
                level,
            });
        }
        out
    }
}

fn int_level(used: u64, limit: u64) -> Level {
    if used >= limit {
        Level::Over
    } else if u128::from(used) * 100 >= u128::from(limit) * u128::from(WARN_PERCENT) {
        Level::Warn
    } else {
        Level::Ok
    }
}

fn cost_level(used: f64, limit: f64) -> Level {
    let warn = limit * f64::from(WARN_PERCENT) / 100.0 * (1.0 - COST_TOLERANCE);
    if used >= limit * (1.0 - COST_TOLERANCE) {
        Level::Over
    } else if used >= warn {
        Level::Warn
    } else {
        Level::Ok
    }
}

fn notice(g: &Gauge) -> Notice {
    let (used, limit) = (show(g.kind, g.used), show(g.kind, g.limit));
    let message = if g.level == Level::Over {
        format!("budget exceeded: {} {used}/{limit}, the run is stopped", g.kind.label())
    } else {
        let pct = (g.used / g.limit * 100.0 + 1e-9).floor();
        format!("budget: {} {used}/{limit} ({pct:.0}%)", g.kind.label())
    };
    Notice {
        kind: g.kind,
        used: g.used,
        limit: g.limit,
        message,
    }
}

/// A value as the message shows it: whole numbers for turns and tokens, dollars for cost.
fn show(kind: Kind, v: f64) -> String {
    match kind {
        Kind::Cost => usd(v),
        Kind::Turns | Kind::Tokens => format!("{v:.0}"),
    }
}

/// Pi's cost-gate `usd`: four decimals below a cent, two otherwise.
fn usd(amount: f64) -> String {
    if amount < 0.01 {
        format!("${amount:.4}")
    } else {
        format!("${amount:.2}")
    }
}

fn per_million(rate: f64, tokens: u64) -> f64 {
    rate * to_f64(tokens) / 1e6
}

#[expect(clippy::cast_precision_loss, reason = "token counts are far below 2^53")]
fn to_f64(n: u64) -> f64 {
    n as f64
}
