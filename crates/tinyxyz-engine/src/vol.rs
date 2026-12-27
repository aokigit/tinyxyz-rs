//! Shared quantitative primitives: Parkinson range volatility, Black-Scholes
//! digital probability `Phi(d2)`, tick snapping, and lot-aligned sizing.

use std::collections::VecDeque;
use tinyxyz::units::{LOT, MAX_PRICE, MIN_PRICE};

/// Default per-second crypto volatility floor (~56% annualized: `0.56 / sqrt(31_536_000)`).
pub const DEFAULT_MIN_SIGMA: f64 = 0.000100;
/// Default per-second crypto volatility cap.
pub const DEFAULT_MAX_SIGMA: f64 = 0.000600;
const BAR_MS: u64 = 30_000;
const MAX_BARS: usize = 20;
const FOUR_LN_2: f64 = 2.772588722239781;

#[derive(Debug, Clone, Copy)]
struct RangeBar {
    start_ms: u64,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
}

/// Rolling Parkinson high-low range volatility over 30-second bars (20 bars = 10 min).
#[derive(Debug, Clone)]
pub struct RangeVol {
    min_sigma: f64,
    max_sigma: f64,
    current: Option<RangeBar>,
    completed: VecDeque<RangeBar>,
}

impl Default for RangeVol {
    fn default() -> Self {
        Self::new()
    }
}

impl RangeVol {
    pub fn new() -> Self {
        Self::with_bounds(DEFAULT_MIN_SIGMA, DEFAULT_MAX_SIGMA)
    }

    pub fn with_bounds(min_sigma: f64, max_sigma: f64) -> Self {
        Self {
            min_sigma,
            max_sigma: max_sigma.max(min_sigma),
            current: None,
            completed: VecDeque::with_capacity(MAX_BARS + 1),
        }
    }

    pub fn update(&mut self, price: f64, ts_ms: u64) {
        if price <= 0.0 || !price.is_finite() {
            return;
        }
        match &mut self.current {
            None => {
                self.current = Some(RangeBar {
                    start_ms: ts_ms,
                    open: price,
                    high: price,
                    low: price,
                    close: price,
                });
            }
            Some(bar) => {
                if ts_ms >= bar.start_ms.saturating_add(BAR_MS) {
                    self.completed.push_back(*bar);
                    if self.completed.len() > MAX_BARS {
                        self.completed.pop_front();
                    }
                    *bar = RangeBar {
                        start_ms: ts_ms,
                        open: price,
                        high: price,
                        low: price,
                        close: price,
                    };
                } else {
                    if price > bar.high {
                        bar.high = price;
                    }
                    if price < bar.low {
                        bar.low = price;
                    }
                    bar.close = price;
                }
            }
        }
    }

    pub fn bars(&self) -> usize {
        self.completed.len()
    }

    pub fn sigma_per_sqrt_sec(&self) -> f64 {
        if self.completed.is_empty() {
            return self.min_sigma;
        }
        let n = self.completed.len() as f64;
        let bar_secs = (BAR_MS as f64) / 1_000.0;
        let mut p_sum = 0.0;
        let mut c_sum = 0.0;
        for b in &self.completed {
            let hl = (b.high / b.low).ln();
            p_sum += (hl * hl) / FOUR_LN_2;
            let oc = (b.close / b.open).ln();
            c_sum += oc * oc;
        }
        let vp = (p_sum / n) / bar_secs;
        let vc = (c_sum / n) / bar_secs;
        vp.max(vc).sqrt().clamp(self.min_sigma, self.max_sigma)
    }
}

/// Abramowitz & Stegun 7.1.26 approximation of standard normal CDF `Phi(x)`.
pub fn norm_cdf(x: f64) -> f64 {
    let z = x / std::f64::consts::SQRT_2;
    let sign = if z < 0.0 { -1.0 } else { 1.0 };
    let a = z.abs();
    let t = 1.0 / (1.0 + 0.3275911 * a);
    let poly = (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t
        + 0.254829592)
        * t;
    let erf = sign * (1.0 - poly * (-a * a).exp());
    (0.5 * (1.0 + erf)).clamp(0.0, 1.0)
}

/// Risk-neutral binary probability `P(S_T >= K)` and `d2` for short-horizon windows.
pub fn digital_yes_prob(spot: f64, strike: f64, sigma: f64, tau_secs: f64) -> (f64, f64) {
    if spot <= 0.0 || strike <= 0.0 || sigma <= 0.0 {
        return (0.5, 0.0);
    }
    if tau_secs <= 0.0 {
        return if spot >= strike {
            (1.0, 10.0)
        } else {
            (0.0, -10.0)
        };
    }
    let d2 = (spot / strike).ln() / (sigma * tau_secs.sqrt());
    (norm_cdf(d2), d2)
}

/// Floors a ppm price to the nearest valid tick within `[MIN_PRICE, MAX_PRICE]`.
pub fn snap_down(ppm: u32, tick_size: u32) -> u32 {
    let t = tick_size.max(1_000);
    ((ppm / t) * t).clamp(MIN_PRICE, MAX_PRICE)
}

/// Computes lot-aligned micro-shares for a target dollar stake (`stake_micro`) at `price_ppm`,
/// always satisfying Tiny's `$1.05` order floor.
pub fn compute_shares_micro(stake_micro: u64, price_ppm: u32) -> u64 {
    let p = u128::from(price_ppm.max(1_000));
    let raw = (u128::from(stake_micro) * 1_000_000) / p;
    let min_for_dollar = (1_050_000_u128 * 1_000_000).div_ceil(p) as u64;
    let rounded = (raw as u64).div_ceil(LOT) * LOT;
    let min_lot = min_for_dollar.div_ceil(LOT) * LOT;
    rounded.max(min_lot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm_cdf_matches_standard_quantiles() {
        assert!((norm_cdf(0.0) - 0.5).abs() < 1e-6);
        assert!((norm_cdf(1.959964) - 0.975).abs() < 1e-4);
        assert!((norm_cdf(-1.959964) - 0.025).abs() < 1e-4);
    }

    #[test]
    fn range_vol_clamps_floor_and_expands_on_swings() {
        let mut rv = RangeVol::new();
        assert_eq!(rv.sigma_per_sqrt_sec(), DEFAULT_MIN_SIGMA);
        rv.update(100.0, 0);
        rv.update(100.5, 10_000);
        rv.update(99.5, 20_000);
        rv.update(100.2, 30_000); // closes bar 1
        assert_eq!(rv.bars(), 1);
        assert!(rv.sigma_per_sqrt_sec() > DEFAULT_MIN_SIGMA);
        assert!(rv.sigma_per_sqrt_sec() <= DEFAULT_MAX_SIGMA);
    }

    #[test]
    fn compute_shares_micro_is_lot_aligned_and_meets_minimum() {
        let shares = compute_shares_micro(2_000_000, 650_000);
        assert_eq!(shares % LOT, 0);
        assert!(shares >= 3_000_000);

        // Even with a tiny requested stake, enforces the $1.05 exchange floor.
        let tiny = compute_shares_micro(100_000, 500_000);
        assert_eq!(tiny % LOT, 0);
        assert!((u128::from(tiny) * 500_000) / 1_000_000 >= 1_050_000);
    }

    #[test]
    fn snap_down_respects_tick_and_bounds() {
        assert_eq!(snap_down(653_500, 1_000), 653_000);
        assert_eq!(snap_down(653_500, 5_000), 650_000);
        assert_eq!(snap_down(0, 1_000), MIN_PRICE);
        assert_eq!(snap_down(1_500_000, 1_000), MAX_PRICE);
    }
}
