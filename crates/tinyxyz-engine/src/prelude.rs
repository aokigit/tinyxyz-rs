//! Convenience re-exports for building custom Tiny strategies in a few lines of Rust.
//!
//! ```rust,no_run
//! use tinyxyz_engine::prelude::*;
//! ```

pub use crate::catalog::{MAX_WS_MARKETS, MarketFilter, MarketRegistry};
pub use crate::engine::{Engine, EngineBuilder, EngineCommand, EngineConfig, EngineHandle};
pub use crate::env_config::EnvConfig;
pub use crate::feeds::{CompositeSpotFeed, FeedConfig, MarketSignalFeed, StaticSignalFeed};
pub use crate::journal::{JournalRecord, JournalSummary, JournalWriter, summarize_jsonl_file};
pub use crate::live::TinyLiveVenue;
pub use crate::paper::PaperVenue;
#[allow(deprecated)]
pub use crate::presets::{
    Favorite15m, Favorite15mConfig, FavoriteConfig, FavoriteStrategy, Underdog2m, Underdog2mConfig,
};
pub use crate::recorder::{RecordedTick, TickRecorder, load_recorded_ticks};
#[allow(deprecated)]
pub use crate::replay::{ReplayReport, run_replay, sweep_favorite, sweep_favorite_15m};
pub use crate::risk::{PortfolioRiskGuard, RiskConfig, RiskDecision};
pub use crate::strategy::{MarketView, Strategy};
pub use crate::types::{
    AssetId, BookLevelView, BookTop, EngineStatus, ExecutionEvent, MarketWindow, OrderIntent,
    PositionSnapshot, QuoteLeg, SignalTick, WindowTelemetry,
};
pub use crate::venue::ExecutionVenue;
pub use crate::vol::{RangeVol, compute_shares_micro, digital_yes_prob, norm_cdf, snap_down};
pub use tinyxyz::units::{Kind, Outcome, Side, cents_to_ppm, dollars_to_micro, ppm_to_cents};
