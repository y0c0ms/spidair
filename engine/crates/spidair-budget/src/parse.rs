// Adapted from oh-my-pi (MIT, Copyright (c) 2025 Mario Zechner), packages/coding-agent/src/modes/turn-budget.ts @ v18.20.0.
//! CLI values: token counts (`500k`, `2M`, `1.5M`) and dollar amounts (`$1.50`).
//!
//! The `k` / `M` suffixes follow oh-my-pi's turn-budget directive (`+500k`, `+2m`).

use crate::error::BudgetError;

/// Parses a token count: a whole number with an optional `k` (thousand) or `M` (million) suffix, decimals allowed
/// when the result is a whole number of tokens. Zero, negative, NaN and infinite values are rejected.
pub fn parse_tokens(text: &str) -> Result<u64, BudgetError> {
    let invalid = |reason| BudgetError::InvalidValue {
        what: "token count",
        input: text.to_owned(),
        reason,
    };
    let trimmed = text.trim();
    let (number, factor): (&str, u32) = match trimmed.chars().last() {
        Some('k' | 'K') => (&trimmed[..trimmed.len() - 1], 1_000),
        Some('m' | 'M') => (&trimmed[..trimmed.len() - 1], 1_000_000),
        _ => (trimmed, 1),
    };
    let shape = "expected a number with an optional k or M suffix";
    if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return Err(invalid(shape));
    }
    let count = if number.contains('.') {
        decimal_tokens(number, factor).map_err(invalid)?
    } else {
        // Whole numbers stay exact: no f64 round trip.
        let value: u64 = number.parse().map_err(|_| invalid(shape))?;
        value
            .checked_mul(u64::from(factor))
            .ok_or_else(|| invalid("too large"))?
    };
    if count == 0 {
        return Err(invalid("must be greater than 0"));
    }
    Ok(count)
}

/// A decimal count times a suffix factor, when the product is a whole number of tokens below 2^64.
fn decimal_tokens(number: &str, factor: u32) -> Result<u64, &'static str> {
    let value: f64 = number
        .parse()
        .map_err(|_| "expected a number with an optional k or M suffix")?;
    let total = value * f64::from(factor);
    if (total - total.round()).abs() > 1e-9 {
        return Err("not a whole number of tokens");
    }
    // 2^64 is the first value a u64 cannot hold.
    if total.round() >= 2.0_f64.powi(64) {
        return Err("too large");
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked: rounded total is in [0, 2^64)"
    )]
    let count = total.round() as u64;
    Ok(count)
}

/// Parses a dollar amount such as `1.5` or `$1.50`. Zero, negative, NaN and infinite values are rejected.
pub fn parse_cost(text: &str) -> Result<f64, BudgetError> {
    let invalid = |reason| BudgetError::InvalidValue {
        what: "cost",
        input: text.to_owned(),
        reason,
    };
    let trimmed = text.trim();
    let number = trimmed.strip_prefix('$').unwrap_or(trimmed).trim();
    let value: f64 = number
        .parse()
        .map_err(|_| invalid("expected a dollar amount such as 1.50 or $1.50"))?;
    if !value.is_finite() {
        return Err(invalid("must be a finite number"));
    }
    if value < 0.0 {
        return Err(invalid("must not be negative"));
    }
    if value <= 0.0 {
        return Err(invalid("must be greater than 0"));
    }
    Ok(value)
}
