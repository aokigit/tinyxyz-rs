//! Minimal runnable example showing how to implement a custom [`Strategy`]
//! and run it on live Tiny books in paper mode using [`EngineBuilder`].
//!
//! Run with:
//! ```bash
//! cargo run -p tinyxyz-engine --example custom_strategy
//! ```

#![allow(clippy::print_stdout)]

use tinyxyz_engine::prelude::*;

struct SpotCrossStrategy {
    stake_micro: u64,
    min_price_ppm: u32,
    max_price_ppm: u32,
}

impl Strategy for SpotCrossStrategy {
    fn name(&self) -> &str {
        "spot-cross-example"
    }

    fn on_tick(&mut self, view: &MarketView<'_>) -> Vec<OrderIntent> {
        if view.has_traded || view.position.is_some() {
            return Vec::new();
        }
        let Some(strike) = view.window.strike else {
            return Vec::new();
        };
        let tau = view.tau_secs();
        if !(90.0..=420.0).contains(&tau) {
            return Vec::new();
        }

        let outcome = if view.signal.spot >= strike {
            Outcome::Yes
        } else {
            Outcome::No
        };
        let Some(ask) = view.book.best_ask_for(outcome) else {
            return Vec::new();
        };
        if ask < self.min_price_ppm || ask > self.max_price_ppm {
            return Vec::new();
        }

        vec![OrderIntent::Enter {
            market_id: view.window.market_id.clone(),
            outcome,
            limit_price_ppm: ask.saturating_add(20_000).min(self.max_price_ppm),
            stake_micro: self.stake_micro,
            kind: Kind::Ioc,
            reason: format!(
                "spot={:.2} vs strike={strike:.2} tau={tau:.0}s",
                view.signal.spot
            ),
        }]
    }
}

#[tokio::main]
async fn main() -> Result<(), String> {
    let status = EngineBuilder::new(SpotCrossStrategy {
        stake_micro: 2_000_000,
        min_price_ppm: 580_000,
        max_price_ppm: 700_000,
    })
    .assets([AssetId::Btc, AssetId::Eth])
    .timeframe_15m()
    .paper(20.0)
    .max_daily_loss_usd(4.0)
    .duration_secs(10)
    .run()
    .await?;

    println!(
        "Example finished: {}W-{}L pnl=${:+.2}",
        status.wins, status.losses, status.realized_pnl_usd
    );
    Ok(())
}
