//! Timeframe-agnostic ITM Favorite + Active `reduce_only` Stop-Loss strategy.
//!
//! Works identically across any crypto asset (BTC, ETH, ZEC, ...) and any window duration
//! (`2m`, `15m`, `1h`, ...) by tuning `min_tau_secs` and `max_tau_secs` in [`FavoriteConfig`].

use tinyxyz::fees::taker_fee;
use tinyxyz::units::{Kind, Outcome, ppm_to_cents};

use crate::strategy::{MarketView, Strategy};
use crate::types::OrderIntent;
use crate::vol::{digital_yes_prob, snap_down};

#[derive(Debug, Clone)]
pub struct FavoriteConfig {
    pub stake_micro: u64,
    pub min_price_ppm: u32,
    pub max_price_ppm: u32,
    pub min_edge_ppm: i64,
    pub no_edge_gate: bool,
    pub ioc_slippage_ppm: u32,
    pub min_abs_d2: f64,
    pub stop_bid_ppm: u32,
    pub stop_slippage_ppm: u32,
    pub min_tau_secs: f64,
    pub max_tau_secs: f64,
    pub min_sigma_per_sqrt_sec: f64,
}

impl Default for FavoriteConfig {
    fn default() -> Self {
        Self::preset_15m()
    }
}

impl FavoriteConfig {
    /// Default 15-minute window parameters (`90s–420s` remaining, `58c–70c` band, `42c` stop).
    pub fn preset_15m() -> Self {
        Self {
            stake_micro: 2_000_000,   // $2.00 per trade
            min_price_ppm: 580_000,   // 58c
            max_price_ppm: 700_000,   // 70c (healthy payoff ratio)
            min_edge_ppm: 30_000,     // 3.0c post-fee edge when edge gate is on
            no_edge_gate: true,       // Trend-confirmed + active stop-loss mode
            ioc_slippage_ppm: 25_000, // 2.5c marketable buy cushion
            min_abs_d2: 0.45,
            stop_bid_ppm: 420_000,     // 42c active stop-loss bid floor
            stop_slippage_ppm: 60_000, // 6.0c marketable sell cushion for 1-2s RTT
            min_tau_secs: 90.0,        // 1:30 remaining
            max_tau_secs: 420.0,       // 7:00 remaining (8:00 elapsed)
            min_sigma_per_sqrt_sec: crate::vol::DEFAULT_MIN_SIGMA,
        }
    }

    /// 2-minute window parameters (`15s–65s` remaining, 2m vol floor, same favorite band + active stop-loss).
    pub fn preset_2m() -> Self {
        Self {
            min_tau_secs: 15.0,
            max_tau_secs: 65.0,
            min_sigma_per_sqrt_sec: 0.000030,
            ..Self::preset_15m()
        }
    }

    /// 1-hour window parameters (`300s–1800s` remaining, same favorite band + active stop-loss).
    pub fn preset_1h() -> Self {
        Self {
            min_tau_secs: 300.0,
            max_tau_secs: 1_800.0,
            ..Self::preset_15m()
        }
    }
}

#[derive(Debug, Clone)]
pub struct FavoriteStrategy {
    cfg: FavoriteConfig,
    name: &'static str,
}

impl Default for FavoriteStrategy {
    fn default() -> Self {
        Self::new(FavoriteConfig::default())
    }
}

impl FavoriteStrategy {
    /// Creates a [`FavoriteStrategy`] with the default `"favorite-15m"` label (backwards-compatible).
    pub fn new(cfg: FavoriteConfig) -> Self {
        Self {
            cfg,
            name: "favorite-15m",
        }
    }

    /// Creates a [`FavoriteStrategy`] with a custom label (e.g. `"favorite-2m"`, `"favorite-1h"`).
    pub fn with_name(cfg: FavoriteConfig, name: &'static str) -> Self {
        Self { cfg, name }
    }
}

impl Strategy for FavoriteStrategy {
    fn name(&self) -> &str {
        self.name
    }

    fn min_sigma_per_sqrt_sec(&self) -> f64 {
        self.cfg.min_sigma_per_sqrt_sec
    }

    fn on_tick(&mut self, view: &MarketView<'_>) -> Vec<OrderIntent> {
        let mut intents = Vec::new();
        let spot = view.signal.spot;

        // 1. Active reduce_only stop-loss on open position while window is live.
        if let Some(pos) = view.position {
            if !pos.stop_sent
                && view.now_ms < pos.close_ms
                && let Some(outcome_bid) = view.book.best_bid_for(pos.outcome)
            {
                let strike_crossed = match pos.outcome {
                    Outcome::Yes => spot < pos.strike * 0.9998,
                    Outcome::No => spot > pos.strike * 1.0002,
                };
                let bid_breached = outcome_bid <= self.cfg.stop_bid_ppm;
                if strike_crossed || bid_breached {
                    let reason = if strike_crossed {
                        "strike_crossed"
                    } else {
                        "bid_stop"
                    };
                    let raw_limit = outcome_bid
                        .saturating_sub(self.cfg.stop_slippage_ppm)
                        .max(50_000);
                    let limit_price_ppm = snap_down(raw_limit, view.window.tick_size);
                    intents.push(OrderIntent::ExitReduceOnly {
                        market_id: view.window.market_id.clone(),
                        outcome: pos.outcome,
                        limit_price_ppm,
                        shares_micro: pos.shares_micro,
                        reason: format!("{reason} (bid={}c)", ppm_to_cents(outcome_bid)),
                    });
                }
            }
            return intents;
        }

        // 2. Entry evaluation (once per window, inside [min_tau_secs, max_tau_secs]).
        if view.has_traded {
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

        let (p_yes, d2) = digital_yes_prob(spot, strike, view.sigma_per_sqrt_sec, tau_secs);
        let p_no = 1.0 - p_yes;

        for (outcome, fair_prob) in [(Outcome::Yes, p_yes), (Outcome::No, p_no)] {
            let itm = match outcome {
                Outcome::Yes => d2 >= self.cfg.min_abs_d2,
                Outcome::No => d2 <= -self.cfg.min_abs_d2,
            };
            if !itm {
                continue;
            }
            if let Some(drift) = view.signal.binance_drift_bps {
                let ok = match outcome {
                    Outcome::Yes => drift >= -1.5,
                    Outcome::No => drift <= 1.5,
                };
                if !ok {
                    continue;
                }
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
            if !self.cfg.no_edge_gate && net_edge < self.cfg.min_edge_ppm {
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
                    "fair={:.1}c d2={:+.2} edge={:+.1}c tau={:.0}s",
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
    use crate::types::{AssetId, BookTop, MarketWindow, PositionSnapshot, SignalTick};
    use tinyxyz::fees::FeeTerms;

    #[test]
    fn parity_entry_and_stop_loss_match_tinyxyz_15m() {
        let mut strat = FavoriteStrategy::new(FavoriteConfig {
            min_price_ppm: 620_000,
            max_price_ppm: 800_000,
            no_edge_gate: false,
            ..Default::default()
        });
        let window = MarketWindow {
            market_id: "0xabc".into(),
            slug: "eth-15m-test".into(),
            asset: AssetId::Eth,
            window_start_ms: 0,
            close_ms: 900_000,
            strike: Some(809.70),
            tick_size: 1_000,
            fee_terms: FeeTerms {
                fee_rate_bps: 250,
                fee_exponent: 1,
            },
        };
        let signal = SignalTick {
            spot: 811.50,
            spot_ts_ms: 660_000,
            pyth_price: Some(811.50),
            binance_mid: Some(811.50),
            binance_drift_bps: Some(1.0),
        };
        let view = MarketView {
            now_ms: 660_000, // tau = 240s
            window: &window,
            book: BookTop {
                best_yes_bid: Some(710_000),
                best_yes_ask: Some(730_000),
            },
            signal: &signal,
            sigma_per_sqrt_sec: 0.00010,
            position: None,
            has_traded: false,
        };

        let intents = strat.on_tick(&view);
        assert_eq!(intents.len(), 1);
        match &intents[0] {
            OrderIntent::Enter {
                outcome,
                limit_price_ppm,
                ..
            } => {
                assert_eq!(*outcome, Outcome::Yes);
                assert_eq!(*limit_price_ppm, 755_000);
            }
            other => panic!("unexpected intent: {other:?}"),
        }

        // Reversal below strike triggers ExitReduceOnly @ bid - 6c = 37.5c
        let pos = PositionSnapshot {
            market_id: "0xabc".into(),
            slug: "eth-15m-test".into(),
            outcome: Outcome::Yes,
            strike: 809.70,
            close_ms: 900_000,
            shares_micro: 3_000_000,
            cost_usd: 2.20,
            stop_sent: false,
        };
        let rev_sig = SignalTick {
            spot: 809.40,
            ..signal
        };
        let stop_view = MarketView {
            now_ms: 700_000,
            window: &window,
            book: BookTop {
                best_yes_bid: Some(435_000),
                best_yes_ask: Some(465_000),
            },
            signal: &rev_sig,
            sigma_per_sqrt_sec: 0.00010,
            position: Some(&pos),
            has_traded: true,
        };
        let stop_intents = strat.on_tick(&stop_view);
        assert_eq!(stop_intents.len(), 1);
        match &stop_intents[0] {
            OrderIntent::ExitReduceOnly {
                limit_price_ppm, ..
            } => assert_eq!(*limit_price_ppm, 375_000),
            other => panic!("unexpected stop intent: {other:?}"),
        }
    }

    #[test]
    fn preset_constructors_preserve_defaults_and_scale_tau() {
        let c15 = FavoriteConfig::preset_15m();
        assert_eq!(c15.min_tau_secs, 90.0);
        assert_eq!(c15.max_tau_secs, 420.0);
        assert_eq!(c15.stake_micro, 2_000_000);

        let c2 = FavoriteConfig::preset_2m();
        assert_eq!(c2.min_tau_secs, 15.0);
        assert_eq!(c2.max_tau_secs, 65.0);
        assert_eq!(c2.min_sigma_per_sqrt_sec, 0.000030);
        assert_eq!(c2.min_price_ppm, c15.min_price_ppm);
        let s2 = FavoriteStrategy::with_name(c2, "favorite-2m");
        assert_eq!(s2.min_sigma_per_sqrt_sec(), 0.000030);

        let c1h = FavoriteConfig::preset_1h();
        assert_eq!(c1h.min_tau_secs, 300.0);
        assert_eq!(c1h.max_tau_secs, 1_800.0);
        assert_eq!(c1h.stop_bid_ppm, c15.stop_bid_ppm);
    }
}
