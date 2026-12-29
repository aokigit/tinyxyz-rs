# `tinyxyz-engine` — Strategy Execution Runtime

Pluggable, lock-free strategy execution engine built on [`tinyxyz`](../tinyxyz). Implement the synchronous `Strategy` trait once and run it identically across Live, Paper, and Deterministic Replay modes.

## Installation

```toml
[dependencies]
tinyxyz-engine = { git = "https://github.com/ikwuoz/tinyxyz-rs" }
```

## Implementing a Custom Strategy

```rust
use tinyxyz_engine::prelude::*;

struct SpotCrossStrategy;

impl Strategy for SpotCrossStrategy {
    fn name(&self) -> &str {
        "spot-cross"
    }

    fn on_tick(&mut self, view: &MarketView<'_>) -> Vec<OrderIntent> {
        if view.has_traded || view.position.is_some() {
            return Vec::new();
        }
        let Some(strike) = view.window.strike else { return Vec::new(); };
        if !(90.0..=420.0).contains(&view.tau_secs()) {
            return Vec::new();
        }
        let outcome = if view.signal.spot >= strike { Outcome::Yes } else { Outcome::No };
        let Some(ask) = view.book.best_ask_for(outcome) else { return Vec::new(); };
        if !(580_000..=700_000).contains(&ask) {
            return Vec::new();
        }
        vec![OrderIntent::Enter {
            market_id: view.window.market_id.clone(),
            outcome,
            limit_price_ppm: ask.saturating_add(20_000).min(700_000),
            stake_micro: 2_000_000,
            kind: Kind::Ioc,
            reason: "spot cross".into(),
        }]
    }
}

#[tokio::main]
async fn main() -> Result<(), String> {
    EngineBuilder::new(SpotCrossStrategy)
        .assets([AssetId::Btc, AssetId::Eth])
        .timeframe_15m()
        .paper(20.0) // switch to `.live()` for real execution
        .max_daily_loss_usd(4.0)
        .journal("logs/custom.jsonl")
        .run()
        .await?;
    Ok(())
}
```

Run the included runnable example:

```bash
cargo run -p tinyxyz-engine --example custom_strategy
```

## Core Components

- **Built-In Presets:** `FavoriteStrategy` (timeframe-agnostic ITM trend/favorite entries with active stop-loss via `FavoriteConfig::preset_15m()`, `preset_2m()`, `preset_1h()`) and `Underdog2m` (2-minute late-window mean-reversion entries).
- **Configurable Feeds (`FeedConfig`):** Pyth Hermes SSE + Binance WebSocket composite feeds with automatic failover and custom asset/URL registration via `EngineBuilder::with_feed_config`.
- **Execution Venues (`ExecutionVenue`):** Swap between `PaperVenue` (simulated fills + settlement) and `TinyLiveVenue` (EIP-712 live orders + optional server-side `heartbeat` dead-man's switch).
- **Risk Guard (`RiskConfig`):** Wallet-wide daily loss halt and concurrent open-position cap shared across all assets.
- **Control Plane (`EngineHandle`):** Lock-free `Pause`, `Resume`, `TogglePause`, `CancelAll`, and `Shutdown` commands plus wait-free `EngineStatus` snapshots (L2 books, positions, events, PnL history).
- **Offline Research:** Record live sessions to JSONL (`TickRecorder`), deterministically replay (`run_replay`), grid-sweep parameters (`sweep_favorite`), and compute win rate, profit factor, expectancy, and max drawdown from journals.

## Benchmarks & API Docs

```bash
cargo bench -p tinyxyz-engine --bench hot_path
cargo doc -p tinyxyz-engine --no-deps --open
```
