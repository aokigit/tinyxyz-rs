//! 2-minute Underdog Reversion strategy preset ported from `tinyxyz-btc2m`.

use tinyxyz::fees::taker_fee;
use tinyxyz::units::{Kind, Outcome};

use crate::strategy::{MarketView, Strategy};
use crate::types::OrderIntent;
use crate::vol::{digital_yes_prob, snap_down};

#[derive(Debug, Clone)]
pub struct Underdog2mConfig {
    pub stake_micro: u64,
    pub min_price_ppm: u32,
    pub max_price_ppm: u32,
    pub min_edge_ppm: i64,
    pub ioc_slippage_ppm: u32,
    pub min_tau_secs: f64,
    pub max_tau_secs: f64,
}

impl Default for Underdog2mConfig {
    fn default() -> Self {
        Self {
            stake_micro: 1_200_000,
            min_price_ppm: 150_000,   // 15c floor (avoids 2-5c lottery dust)
            max_price_ppm: 380_000,   // 38c cap
            min_edge_ppm: 40_000,     // 4.0c post-fee edge
            ioc_slippage_ppm: 20_000, // 2.0c cushion
            min_tau_secs: 12.0,
            max_tau_secs: 45.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Underdog2m {
    cfg: Underdog2mConfig,
}

impl Underdog2m {
    pub fn new(cfg: Underdog2mConfig) -> Self {
        Self { cfg }
    }
}

impl Strategy for Underdog2m {
    fn name(&self) -> &str {
        "underdog-2m"
    }

    fn min_sigma_per_sqrt_sec(&self) -> f64 {
        0.000030
    }

    fn on_tick(&mut self, view: &MarketView<'_>) -> Vec<OrderIntent> {
        let mut intents = Vec::new();
        if view.has_traded || view.position.is_some() {
            return intents;
        }
        let Some(strike) = view.window.strike else {
            return intents;
        };
        if view.now_ms < view.window.window_start_ms || view.now_ms >= view.window.close_ms {
            return intents;
        }
        let tau_secs = view.tau_secs();
        if tau_secs < self.cfg.min_tau_secs || tau_secs > self.cfg.max_tau_secs {
            return intents;
        }

        let (p_yes, d2) =
            digital_yes_prob(view.signal.spot, strike, view.sigma_per_sqrt_sec, tau_secs);
        let p_no = 1.0 - p_yes;

        for (outcome, fair_prob) in [(Outcome::Yes, p_yes), (Outcome::No, p_no)] {
            // Underdog side must currently be OTM (fair < 50%)
            if fair_prob >= 0.48 {
                continue;
            }
            // Require short-horizon reversion drift turning back toward the underdog side.
            // Never bypass the drift gate if feed drift is unavailable.
            let Some(drift) = view.signal.binance_drift_bps else {
                return intents;
            };
            let reverting = match outcome {
                Outcome::Yes => drift > 0.8,
                Outcome::No => drift < -0.8,
            };
            if !reverting {
                continue;
            }
            let Some(ask_ppm) = view.book.best_ask_for(outcome) else {
                continue;
            };
            if ask_ppm < self.cfg.min_price_ppm || ask_ppm > self.cfg.max_price_ppm {
                continue;
            }
            let Ok(fee) = taker_fee(view.window.fee_terms, 1_000_000, ask_ppm) else {
                continue;
            };
            let fair_ppm = (fair_prob * 1_000_000.0).round() as i64;
            let net_edge = fair_ppm - i64::from(ask_ppm) - (fee as i64);
            if net_edge < self.cfg.min_edge_ppm {
                continue;
            }
            let padded = ask_ppm
                .saturating_add(self.cfg.ioc_slippage_ppm)
                .min(self.cfg.max_price_ppm);
            let limit_price_ppm = snap_down(padded, view.window.tick_size).max(ask_ppm);
            intents.push(OrderIntent::Enter {
                market_id: view.window.market_id.clone(),
                outcome,
                limit_price_ppm,
                stake_micro: self.cfg.stake_micro,
                kind: Kind::Ioc,
                reason: format!(
                    "underdog fair={:.1}c d2={:+.2} edge={:+.1}c tau={:.0}s",
                    fair_prob * 100.0,
                    d2,
                    (net_edge as f64) / 10_000.0,
                    tau_secs
                ),
            });
            break;
        }
        intents
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AssetId, BookTop, MarketWindow, SignalTick};
    use tinyxyz::fees::FeeTerms;

    #[test]
    fn underdog_blocks_missing_drift_and_uses_2m_sigma_floor() {
        let mut strat = Underdog2m::new(Underdog2mConfig::default());
        assert_eq!(strat.min_sigma_per_sqrt_sec(), 0.000030);

        let window = MarketWindow {
            market_id: "0x1".into(),
            slug: "btc-2m-test".into(),
            asset: AssetId::Btc,
            window_start_ms: 0,
            close_ms: 120_000,
            strike: Some(50_000.0),
            tick_size: 1_000,
            fee_terms: FeeTerms {
                fee_rate_bps: 350,
                fee_exponent: 1,
            },
        };
        let no_drift_sig = SignalTick {
            spot: 49_996.0,
            spot_ts_ms: 90_000,
            pyth_price: Some(49_996.0),
            binance_mid: None,
            binance_drift_bps: None,
        };
        let view = MarketView {
            now_ms: 90_000,
            window: &window,
            book: BookTop {
                best_yes_bid: Some(230_000),
                best_yes_ask: Some(250_000),
            },
            signal: &no_drift_sig,
            sigma_per_sqrt_sec: 0.000030,
            position: None,
            has_traded: false,
        };
        assert!(
            strat.on_tick(&view).is_empty(),
            "must block when drift is None"
        );

        let rev_sig = SignalTick {
            binance_drift_bps: Some(1.2),
            ..no_drift_sig
        };
        let view_ok = MarketView {
            signal: &rev_sig,
            ..view
        };
        assert_eq!(strat.on_tick(&view_ok).len(), 1);
    }
}
