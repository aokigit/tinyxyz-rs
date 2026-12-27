//! Exact Tiny exchange fee & fee-reserve arithmetic.

use crate::units::{Kind, MIN_IMMEDIATE_STAKE, MIN_RESTING_AMOUNT, Side, stake};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeeTerms {
    /// Fee rate in basis points of a share's $1 payout (`0..=10_000`).
    pub fee_rate_bps: u32,
    /// Shape of the fee curve: `0` flat, `1` follows `p*(1-p)`, `2` follows `(p*(1-p))^2`.
    pub fee_exponent: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrderCostEstimate {
    pub stake: u64,
    pub fee_reserve: u64,
    pub taker_fee_at_limit: u64,
    pub max_total: u64,
}

fn check_terms(terms: FeeTerms) -> Result<(), String> {
    if terms.fee_rate_bps > 10_000 {
        return Err(format!(
            "fee_rate_bps must be 0..=10000, got {}",
            terms.fee_rate_bps
        ));
    }
    if terms.fee_exponent > 2 {
        return Err(format!(
            "fee_exponent must be 0, 1 or 2, got {}",
            terms.fee_exponent
        ));
    }
    Ok(())
}

fn factor_at(price: u32) -> Result<u128, String> {
    if !(1_000..=999_000).contains(&price) {
        return Err(format!("price must be 1000..=999000 ppm, got {price}"));
    }
    let steps = u128::from(price / 1_000);
    Ok(steps * (1_000 - steps))
}

const fn worst_fee_price(side: Side, limit_price: u32) -> u32 {
    match side {
        Side::Buy => {
            if limit_price < 500_000 {
                limit_price
            } else {
                500_000
            }
        }
        Side::Sell => {
            if limit_price > 500_000 {
                limit_price
            } else {
                500_000
            }
        }
    }
}

/// Taker fee on one fill in micro-dollars, floored to a multiple of 10.
pub fn taker_fee(terms: FeeTerms, amount: u64, price: u32) -> Result<u64, String> {
    check_terms(terms)?;
    let e = u32::from(terms.fee_exponent);
    let factor = factor_at(price)?.pow(e);
    let raw = u128::from(amount) * u128::from(terms.fee_rate_bps) * factor;
    let divisor = 10_u128 * 10_u128.pow(4 + 6 * e);
    Ok(((raw / divisor) * 10) as u64)
}

/// One share's fee reserve in micro-dollars, rounded up to a multiple of 1,000.
pub fn fee_reserve_per_share(terms: FeeTerms, side: Side, limit_price: u32) -> Result<u64, String> {
    check_terms(terms)?;
    let e = u32::from(terms.fee_exponent);
    let factor = factor_at(worst_fee_price(side, limit_price))?.pow(e);
    let numerator = 1_000_000_u128 * u128::from(terms.fee_rate_bps) * factor;
    let denominator = 10_u128.pow(4 + 6 * e) * 1_000_u128;
    let ceiled = numerator.div_ceil(denominator) * 1_000;
    Ok(ceiled as u64)
}

/// Whole order fee reserve in micro-dollars.
pub fn fee_reserve(
    terms: FeeTerms,
    side: Side,
    limit_price: u32,
    amount: u64,
) -> Result<u64, String> {
    let per_share = fee_reserve_per_share(terms, side, limit_price)?;
    Ok(((u128::from(per_share) * u128::from(amount)) / 1_000_000) as u64)
}

/// Estimates stake, fee reserve, taker fee at limit, and worst-case total locked.
pub fn estimate_order_cost(
    terms: FeeTerms,
    side: Side,
    price: u32,
    amount: u64,
) -> Result<OrderCostEstimate, String> {
    let s = stake(side, amount, price);
    let reserve = fee_reserve(terms, side, price, amount)?;
    let fee = taker_fee(terms, amount, price)?;
    Ok(OrderCostEstimate {
        stake: s,
        fee_reserve: reserve,
        taker_fee_at_limit: fee,
        max_total: s.saturating_add(reserve),
    })
}

/// Returns a reason the exchange would refuse the order for size, or `None`.
pub fn minimum_size_problem(kind: Kind, side: Side, amount: u64, price: u32) -> Option<String> {
    match kind {
        Kind::Gtc | Kind::Gtd | Kind::PostOnly => {
            if amount < MIN_RESTING_AMOUNT {
                Some("below_min_amount: resting orders need at least 5 shares".to_string())
            } else {
                None
            }
        }
        Kind::Ioc | Kind::Fok | Kind::Market => {
            if stake(side, amount, price) < MIN_IMMEDIATE_STAKE {
                Some(
                    "below_min_value: ioc, fok and market orders need at least $1 of your own stake"
                        .to_string(),
                )
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fee_curve_and_reserve_math() {
        let terms = FeeTerms {
            fee_rate_bps: 250,
            fee_exponent: 1,
        };
        // At p=0.50, p*(1-p)=0.25 -> 1 share * 0.025 * 0.25 = $0.00625 -> 6250 micro-dollars
        assert_eq!(taker_fee(terms, 1_000_000, 500_000).unwrap(), 6_250);
        // Reserve per share rounds up to 1000 micro-dollars -> 7000
        assert_eq!(
            fee_reserve_per_share(terms, Side::Buy, 600_000).unwrap(),
            7_000
        );
        let est = estimate_order_cost(terms, Side::Buy, 600_000, 5_000_000).unwrap();
        assert_eq!(est.stake, 3_000_000);
        assert_eq!(est.fee_reserve, 35_000);
        assert_eq!(est.max_total, 3_035_000);
    }

    #[test]
    fn minimum_size_rules() {
        assert!(minimum_size_problem(Kind::PostOnly, Side::Buy, 4_999_000, 500_000).is_some());
        assert!(minimum_size_problem(Kind::PostOnly, Side::Buy, 5_000_000, 500_000).is_none());
        assert!(minimum_size_problem(Kind::Ioc, Side::Buy, 1_000_000, 500_000).is_some());
        assert!(minimum_size_problem(Kind::Ioc, Side::Buy, 2_000_000, 500_000).is_none());
    }
}
