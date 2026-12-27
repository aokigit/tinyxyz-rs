//! Lock-free Rust strategy runtime and execution engine for Tiny (`tiny.xyz`).
//!
//! # Quick Start (Custom Strategy)
//!
//! ```rust,no_run
//! use tinyxyz_engine::prelude::*;
//!
//! struct SimpleMomentum;
//!
//! impl Strategy for SimpleMomentum {
//!     fn name(&self) -> &str { "simple-momentum" }
//!     fn on_tick(&mut self, view: &MarketView<'_>) -> Vec<OrderIntent> {
//!         if view.has_traded || view.position.is_some() { return vec![]; }
//!         let Some(strike) = view.window.strike else { return vec![]; };
//!         if view.signal.spot > strike && view.tau_secs() <= 300.0 && view.tau_secs() >= 90.0
//!             && let Some(ask) = view.book.best_ask_for(Outcome::Yes)
//!             && (580_000..=700_000).contains(&ask)
//!         {
//!             return vec![OrderIntent::Enter {
//!                 market_id: view.window.market_id.clone(),
//!                 outcome: Outcome::Yes,
//!                 limit_price_ppm: ask + 20_000,
//!                 stake_micro: 2_000_000,
//!                 kind: Kind::Ioc,
//!                 reason: "spot above strike".into(),
//!             }];
//!         }
//!         vec![]
//!     }
//! }
//!
//! # async fn example() -> Result<(), String> {
//! EngineBuilder::new(SimpleMomentum)
//!     .assets([AssetId::Btc, AssetId::Eth])
//!     .timeframe_15m()
//!     .paper(20.0)
//!     .max_daily_loss_usd(4.0)
//!     .run()
//!     .await?;
//! # Ok(())
//! # }
//! ```
//!
//! Zero `Mutex` / `RwLock`, zero `unsafe`, exact integer unit & fee math via [`tinyxyz`].

#![forbid(unsafe_code)]
#![deny(dead_code, unused_imports, unused_variables, unused_mut)]

pub mod catalog;
pub mod engine;
pub mod env_config;
pub mod feeds;
pub mod journal;
pub mod live;
pub mod paper;
pub mod prelude;
pub mod presets;
pub mod recorder;
pub mod replay;
pub mod risk;
pub mod strategy;
pub mod types;
pub mod venue;
pub mod vol;
