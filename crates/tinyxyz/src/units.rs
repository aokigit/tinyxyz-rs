//! Exact integer units for the Tiny exchange API.
//!
//! - Prices are in parts per million (`ppm`) of $1, from `1_000` to `999_000`.
//! - Sizes are micro-shares (`1 share = 1_000_000`), in lots of `1_000`.
//! - Money is micro-dollars (`$1 = 1_000_000`).
//!
//! All parsing and formatting uses exact integer arithmetic with zero floating point.

use serde::{Deserialize, Serialize};
use std::fmt;

pub const PPM: u128 = 1_000_000;
pub const LOT: u64 = 1_000;
pub const MIN_PRICE: u32 = 1_000;
pub const MAX_PRICE: u32 = 999_000;
pub const PRICE_GRID: u32 = 1_000;
/// Minimum resting order (`gtc`, `gtd`, `post_only`): 5 shares.
pub const MIN_RESTING_AMOUNT: u64 = 5_000_000;
/// Minimum stake for immediate orders (`ioc`, `fok`, `market`): $1.
pub const MIN_IMMEDIATE_STAKE: u64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Buy => "buy",
            Self::Sell => "sell",
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Gtc,
    Gtd,
    PostOnly,
    Ioc,
    Fok,
    Market,
}

impl Kind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gtc => "gtc",
            Self::Gtd => "gtd",
            Self::PostOnly => "post_only",
            Self::Ioc => "ioc",
            Self::Fok => "fok",
            Self::Market => "market",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Yes,
    No,
}

/// Parses a canonical unsigned decimal string (no sign, no leading zeros except `"0"`).
pub fn parse_uint(value: &str, what: &str) -> Result<u64, String> {
    if value.is_empty()
        || !value.bytes().all(|b| b.is_ascii_digit())
        || (value.len() > 1 && value.starts_with('0'))
    {
        return Err(format!(
            "{what} must be a canonical unsigned integer string, got {value:?}"
        ));
    }
    value
        .parse::<u64>()
        .map_err(|_| format!("{what} does not fit in u64: {value:?}"))
}

/// Parses an exact non-negative decimal string (`"41"`, `"40.1"`, `"2.062"`) scaled by `10^decimals`.
pub fn parse_decimal_u64(input: &str, decimals: u32, what: &str) -> Result<u64, String> {
    let trimmed = input.trim();
    let unsigned = trimmed.strip_prefix('+').unwrap_or(trimmed);
    if unsigned.starts_with('-') {
        return Err(format!("{what} must not be negative: {input:?}"));
    }

    let (whole_str, frac_str) = match unsigned.split_once('.') {
        Some((w, f)) => (w, f),
        None => (unsigned, ""),
    };

    if (whole_str.is_empty() && frac_str.is_empty())
        || !whole_str.bytes().all(|b| b.is_ascii_digit())
        || !frac_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(format!("{what} is not a decimal number: {input:?}"));
    }

    let frac_trimmed = frac_str.trim_end_matches('0');
    if frac_trimmed.len() > decimals as usize {
        return Err(format!(
            "{what} has more precision than allowed ({decimals} decimal places): {input:?}"
        ));
    }

    let scale = 10_u128
        .checked_pow(decimals)
        .ok_or_else(|| format!("scale overflow for {what}"))?;
    let whole: u128 = if whole_str.is_empty() {
        0
    } else {
        whole_str
            .parse::<u128>()
            .map_err(|_| format!("{what} overflow: {input:?}"))?
    };

    let frac: u128 = if frac_trimmed.is_empty() {
        0
    } else {
        let mut padded = String::with_capacity(decimals as usize);
        padded.push_str(frac_trimmed);
        for _ in frac_trimmed.len()..decimals as usize {
            padded.push('0');
        }
        padded
            .parse::<u128>()
            .map_err(|_| format!("{what} fraction overflow: {input:?}"))?
    };

    let total = whole
        .checked_mul(scale)
        .and_then(|v| v.checked_add(frac))
        .ok_or_else(|| format!("{what} overflow: {input:?}"))?;

    u64::try_from(total).map_err(|_| format!("{what} exceeds u64 range: {input:?}"))
}

/// Formats `value / 10^decimals` as a plain decimal string, trimming trailing zeros
/// down to `min_fraction` digits.
pub fn format_scaled(value: u128, decimals: u32, min_fraction: usize) -> String {
    if decimals == 0 {
        return value.to_string();
    }
    let base = 10_u128.pow(decimals);
    let whole = value / base;
    let rem = value % base;
    let raw_frac = format!("{:0width$}", rem, width = decimals as usize);
    let mut frac = raw_frac.trim_end_matches('0').to_string();
    while frac.len() < min_fraction {
        frac.push('0');
    }
    if frac.is_empty() {
        whole.to_string()
    } else {
        format!("{whole}.{frac}")
    }
}

/// Cents (`"41"`, `"40.1"`) to ppm. 1 cent = 10,000 ppm.
pub fn cents_to_ppm(cents: &str) -> Result<u32, String> {
    let v = parse_decimal_u64(cents, 4, "price in cents")?;
    u32::try_from(v).map_err(|_| format!("price in cents out of range: {cents:?}"))
}

/// ppm to a cents string: `410_000 -> "41"`, `401_000 -> "40.1"`.
pub fn ppm_to_cents(ppm: u32) -> String {
    format_scaled(u128::from(ppm), 4, 0)
}

/// The YES price equivalent to a NO price: `1_000_000 - ppm`.
pub const fn complement_price(ppm: u32) -> u32 {
    1_000_000 - ppm
}

/// Checks a price is on the 1,000-ppm grid within range and on `tick_size` when provided.
pub fn price_problem(ppm: u32, tick_size: Option<u32>) -> Option<String> {
    if !(MIN_PRICE..=MAX_PRICE).contains(&ppm) {
        return Some(format!(
            "price must be between {MIN_PRICE} and {MAX_PRICE} ppm (0.1 to 99.9 cents)"
        ));
    }
    if !ppm.is_multiple_of(PRICE_GRID) {
        return Some("price must be a multiple of 1,000 ppm (0.1 cent)".to_string());
    }
    if let Some(tick) = tick_size
        && tick > 0
        && !ppm.is_multiple_of(tick)
    {
        return Some(format!(
            "price must sit on the market's tick_size grid of {tick} ppm"
        ));
    }
    None
}

/// Shares (`"5"`, `"2.062"`) to micro-shares.
pub fn shares_to_micro(shares: &str) -> Result<u64, String> {
    parse_decimal_u64(shares, 6, "shares")
}

/// Micro-shares to a shares string: `2_062_000 -> "2.062"`.
pub fn micro_to_shares(micro: u64) -> String {
    format_scaled(u128::from(micro), 6, 0)
}

pub fn amount_problem(amount: u64) -> Option<String> {
    if amount == 0 {
        return Some("amount must be positive".to_string());
    }
    if !amount.is_multiple_of(LOT) {
        return Some("amount must be a multiple of 1,000 micro-shares (0.001 share)".to_string());
    }
    None
}

/// Dollars (`"2.05"`) to micro-dollars.
pub fn dollars_to_micro(dollars: &str) -> Result<u64, String> {
    parse_decimal_u64(dollars, 6, "dollars")
}

/// Micro-dollars to dollars string (`2_050_000 -> "2.05"`).
pub fn micro_to_dollars(micro: u128) -> String {
    format_scaled(micro, 6, 2)
}

/// The cost of `amount` micro-shares at `price` ppm, in micro-dollars.
pub fn fill_cost(amount: u64, price: u32) -> u64 {
    ((u128::from(amount) * u128::from(price)) / PPM) as u64
}

/// Your own stake in an order, used for the $1 immediate-order minimum.
pub fn stake(side: Side, amount: u64, price: u32) -> u64 {
    match side {
        Side::Buy => fill_cost(amount, price),
        Side::Sell => fill_cost(amount, complement_price(price)),
    }
}

/// Converts an outcome-level intent into the YES-native `(Side, price_ppm)` pair.
pub const fn yes_order_from_outcome(outcome: Outcome, action: Side, price_ppm: u32) -> (Side, u32) {
    match outcome {
        Outcome::Yes => (action, price_ppm),
        Outcome::No => {
            let side = match action {
                Side::Buy => Side::Sell,
                Side::Sell => Side::Buy,
            };
            (side, complement_price(price_ppm))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_conversions_are_exact() {
        assert_eq!(cents_to_ppm("41").unwrap(), 410_000);
        assert_eq!(cents_to_ppm("40.1").unwrap(), 401_000);
        assert_eq!(ppm_to_cents(410_000), "41");
        assert_eq!(ppm_to_cents(401_000), "40.1");
        assert_eq!(shares_to_micro("2.062").unwrap(), 2_062_000);
        assert_eq!(micro_to_shares(2_062_000), "2.062");
        assert_eq!(dollars_to_micro("2.05").unwrap(), 2_050_000);
        assert_eq!(micro_to_dollars(2_050_000), "2.05");
        assert!(cents_to_ppm("40.12345").is_err());
    }

    #[test]
    fn outcome_conversion_matches_tiny_yes_book() {
        assert_eq!(
            yes_order_from_outcome(Outcome::No, Side::Buy, 300_000),
            (Side::Sell, 700_000)
        );
        assert_eq!(
            yes_order_from_outcome(Outcome::No, Side::Sell, 300_000),
            (Side::Buy, 700_000)
        );
        assert_eq!(stake(Side::Buy, 5_000_000, 410_000), 2_050_000);
        assert_eq!(stake(Side::Sell, 5_000_000, 700_000), 1_500_000);
    }
}
