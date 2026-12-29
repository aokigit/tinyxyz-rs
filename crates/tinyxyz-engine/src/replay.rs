//! Deterministic offline replay runner and parameter grid sweeper.
//!
//! Runs any [`Strategy`] against recorded JSONL ticks using [`PaperVenue`] + [`PortfolioRiskGuard`]
//! at memory speed with zero network calls.

use std::collections::{HashMap, HashSet};
use tinyxyz::fees::FeeTerms;

use crate::journal::{JournalRecord, JournalSummary, summarize_records};
use crate::paper::PaperVenue;
use crate::presets::{FavoriteConfig, FavoriteStrategy};
use crate::recorder::RecordedTick;
use crate::risk::{PortfolioRiskGuard, RiskConfig, RiskDecision};
use crate::strategy::{MarketView, Strategy};
use crate::types::{AssetId, BookTop, ExecutionEvent, MarketWindow, OrderIntent};
use crate::venue::ExecutionVenue;
use crate::vol::RangeVol;

#[derive(Debug, Clone)]
pub struct ReplayReport {
    pub label: String,
    pub summary: JournalSummary,
    pub ticks_processed: usize,
    pub final_cash_usd: f64,
}

/// Deterministically replays `ticks` through `strategy`, `PaperVenue`, and `PortfolioRiskGuard`.
pub async fn run_replay(
    label: String,
    ticks: &[RecordedTick],
    strategy: &mut dyn Strategy,
    risk_cfg: RiskConfig,
    initial_cash_usd: f64,
) -> ReplayReport {
    let mut venue = PaperVenue::with_mode(initial_cash_usd, "replay");
    let mut risk = PortfolioRiskGuard::new(risk_cfg);
    risk.set_start_equity(initial_cash_usd);

    let mut vols: HashMap<AssetId, RangeVol> = HashMap::new();
    let mut windows: HashMap<String, MarketWindow> = HashMap::new();
    let mut traded_markets: HashSet<String> = HashSet::new();
    let mut spots_by_market: HashMap<String, f64> = HashMap::new();
    let mut journal_records: Vec<JournalRecord> = Vec::new();

    let min_sigma = strategy.min_sigma_per_sqrt_sec();
    for t in ticks {
        vols.entry(t.asset.clone())
            .or_insert_with(|| RangeVol::with_bounds(min_sigma, crate::vol::DEFAULT_MAX_SIGMA))
            .update(t.signal.spot, t.signal.spot_ts_ms);

        let w = MarketWindow {
            market_id: t.market_id.clone(),
            slug: t.slug.clone(),
            asset: t.asset.clone(),
            window_start_ms: t.window_start_ms,
            close_ms: t.close_ms,
            strike: t.strike,
            tick_size: t.tick_size,
            fee_terms: FeeTerms {
                fee_rate_bps: t.fee_rate_bps,
                fee_exponent: t.fee_exponent,
            },
        };
        windows.insert(t.market_id.clone(), w.clone());
        spots_by_market.insert(t.market_id.clone(), t.signal.spot);

        // 1. Poll settlements / pending fills.
        let events = venue.poll_events(t.ts_ms, &spots_by_market, &windows).await;
        for ev in events {
            match &ev {
                ExecutionEvent::CanceledUnfilled { market_id } => {
                    if !venue.positions().contains_key(market_id) {
                        traded_markets.remove(market_id);
                        risk.set_cancel_cooldown(market_id.clone(), t.ts_ms);
                    }
                }
                ExecutionEvent::StopFilled { net_pnl_usd, .. }
                | ExecutionEvent::Settled { net_pnl_usd, .. } => {
                    risk.record_realized_pnl(*net_pnl_usd);
                }
                ExecutionEvent::Filled { .. } => {}
            }
            strategy.on_event(&ev);
            journal_records.push(JournalRecord::Event {
                ts_ms: t.ts_ms,
                event: ev,
            });
        }

        if risk.check_halt(venue.positions().len()).is_some() {
            break;
        }

        // 2. Evaluate strategy on current tick.
        let book = BookTop {
            best_yes_bid: t.best_yes_bid,
            best_yes_ask: t.best_yes_ask,
        };
        let sigma = vols
            .get(&t.asset)
            .map_or(min_sigma, RangeVol::sigma_per_sqrt_sec);
        let view = MarketView {
            now_ms: t.ts_ms,
            window: &w,
            book,
            signal: &t.signal,
            sigma_per_sqrt_sec: sigma,
            position: venue.positions().get(&t.market_id),
            has_traded: traded_markets.contains(&t.market_id),
        };

        let intents = strategy.on_tick(&view);
        for intent in intents {
            let cur_open = venue.positions().len();
            if let RiskDecision::Rejected(_) = risk.check_intent(&intent, t.ts_ms, cur_open) {
                continue;
            }
            let mid = intent.market_id().to_string();
            match &intent {
                OrderIntent::Enter { reason, .. } => {
                    traded_markets.insert(mid.clone());
                    journal_records.push(JournalRecord::Signal {
                        ts_ms: t.ts_ms,
                        market_id: mid.clone(),
                        slug: w.slug.clone(),
                        reason: reason.clone(),
                    });
                }
                OrderIntent::ExitReduceOnly { .. } => {
                    venue.mark_stop_sent(&mid);
                }
                _ => {}
            }
            let _ = venue.submit(&intent, &w, book).await;
        }
    }

    // Drain any final settlements if ticks reached close + grace.
    if let Some(last) = ticks.last() {
        let final_events = venue
            .poll_events(last.ts_ms.saturating_add(2_000), &spots_by_market, &windows)
            .await;
        for ev in final_events {
            if let ExecutionEvent::StopFilled { net_pnl_usd, .. }
            | ExecutionEvent::Settled { net_pnl_usd, .. } = &ev
            {
                risk.record_realized_pnl(*net_pnl_usd);
            }
            journal_records.push(JournalRecord::Event {
                ts_ms: last.ts_ms,
                event: ev,
            });
        }
    }

    ReplayReport {
        label,
        summary: summarize_records(&journal_records),
        ticks_processed: ticks.len(),
        final_cash_usd: venue.cash_usd(),
    }
}

/// Sweeps `(max_price_cents, stop_bid_cents)` combinations for [`FavoriteStrategy`] over recorded ticks.
pub async fn sweep_favorite(
    ticks: &[RecordedTick],
    base_cfg: FavoriteConfig,
    max_prices_cents: &[u32],
    stop_bids_cents: &[u32],
    risk_cfg: RiskConfig,
    initial_cash_usd: f64,
) -> Vec<ReplayReport> {
    let mut reports = Vec::with_capacity(max_prices_cents.len() * stop_bids_cents.len());
    for &max_c in max_prices_cents {
        for &stop_c in stop_bids_cents {
            let mut cfg = base_cfg.clone();
            cfg.max_price_ppm = max_c * 10_000;
            cfg.stop_bid_ppm = stop_c * 10_000;
            let mut strat = FavoriteStrategy::new(cfg);
            let label = format!(
                "band={}c-{}c stop={}c",
                base_cfg.min_price_ppm / 10_000,
                max_c,
                stop_c
            );
            reports.push(
                run_replay(label, ticks, &mut strat, risk_cfg.clone(), initial_cash_usd).await,
            );
        }
    }
    reports.sort_by(|a, b| {
        b.summary
            .realized_pnl_usd
            .total_cmp(&a.summary.realized_pnl_usd)
    });
    reports
}

/// Backwards-compatible alias for [`sweep_favorite`].
#[deprecated(since = "0.3.1", note = "use sweep_favorite instead")]
pub async fn sweep_favorite_15m(
    ticks: &[RecordedTick],
    base_cfg: FavoriteConfig,
    max_prices_cents: &[u32],
    stop_bids_cents: &[u32],
    risk_cfg: RiskConfig,
    initial_cash_usd: f64,
) -> Vec<ReplayReport> {
    sweep_favorite(
        ticks,
        base_cfg,
        max_prices_cents,
        stop_bids_cents,
        risk_cfg,
        initial_cash_usd,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SignalTick;

    fn mk_tick(
        ts_ms: u64,
        market_id: &str,
        close_ms: u64,
        strike: f64,
        spot: f64,
        bid: u32,
        ask: u32,
    ) -> RecordedTick {
        RecordedTick {
            ts_ms,
            market_id: market_id.to_string(),
            slug: format!("btc-15m-{market_id}"),
            asset: AssetId::Btc,
            window_start_ms: close_ms - 900_000,
            close_ms,
            strike: Some(strike),
            tick_size: 1_000,
            fee_rate_bps: 250,
            fee_exponent: 1,
            best_yes_bid: Some(bid),
            best_yes_ask: Some(ask),
            signal: SignalTick {
                spot,
                spot_ts_ms: ts_ms,
                pyth_price: Some(spot),
                binance_mid: Some(spot),
                binance_drift_bps: Some(1.0),
            },
        }
    }

    #[tokio::test]
    async fn replay_is_bit_for_bit_deterministic_and_sweeps_cleanly() {
        // Window 1: enters YES @ 64c, settles WINNER at close.
        // Window 2: enters YES @ 66c, reverses below strike -> stopped out @ 40c.
        let ticks = vec![
            mk_tick(
                600_000, "0x1", 900_000, 90_000.0, 90_150.0, 610_000, 640_000,
            ),
            mk_tick(
                902_000, "0x1", 900_000, 90_000.0, 90_200.0, 980_000, 990_000,
            ),
            mk_tick(
                1_500_000, "0x2", 1_800_000, 90_200.0, 90_350.0, 630_000, 660_000,
            ),
            mk_tick(
                1_600_000, "0x2", 1_800_000, 90_200.0, 90_100.0, 400_000, 440_000,
            ),
            mk_tick(
                1_802_000, "0x2", 1_800_000, 90_200.0, 90_050.0, 10_000, 20_000,
            ),
        ];

        let mut s1 = FavoriteStrategy::new(FavoriteConfig::default());
        let mut s2 = FavoriteStrategy::new(FavoriteConfig::default());
        let r1 = run_replay("run1".into(), &ticks, &mut s1, RiskConfig::default(), 20.0).await;
        let r2 = run_replay("run2".into(), &ticks, &mut s2, RiskConfig::default(), 20.0).await;

        assert_eq!(r1.summary.fills, 2);
        assert_eq!(r1.summary.wins, 1);
        assert_eq!(r1.summary.stops, 1);
        assert_eq!(r1.summary.losses, 1);
        assert_eq!(r1.final_cash_usd.to_bits(), r2.final_cash_usd.to_bits());
        assert_eq!(
            r1.summary.realized_pnl_usd.to_bits(),
            r2.summary.realized_pnl_usd.to_bits()
        );

        let sweep = sweep_favorite(
            &ticks,
            FavoriteConfig::default(),
            &[65, 70],
            &[40, 42],
            RiskConfig::default(),
            20.0,
        )
        .await;
        assert_eq!(sweep.len(), 4);
    }
}
