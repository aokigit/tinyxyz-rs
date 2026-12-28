//! Shared domain types for `tinyxyz-engine`.

use serde::{Deserialize, Serialize};
use tinyxyz::fees::FeeTerms;
use tinyxyz::units::{Kind, Outcome, Side, complement_price};

/// Supported underlying assets (with extensible `Custom` variant for new Tiny markets).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AssetId {
    Btc,
    Eth,
    Zec,
    Custom(String),
}

impl AssetId {
    pub fn from_tag(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "btc" => Self::Btc,
            "eth" => Self::Eth,
            "zec" => Self::Zec,
            other => Self::Custom(other.to_string()),
        }
    }

    pub fn tag(&self) -> &str {
        match self {
            Self::Btc => "btc",
            Self::Eth => "eth",
            Self::Zec => "zec",
            Self::Custom(s) => s.as_str(),
        }
    }

    pub fn pyth_feed_id(&self) -> Option<&'static str> {
        match self {
            Self::Btc => Some("0xe62df6c8b4a85fe1a67db44dc12de5db330f7ac66b72dc658afedf0f4a415b43"),
            Self::Eth => Some("0xff61491a931112ddf1bd8147cd1b641375f79f5825126d665480874634fd0ace"),
            Self::Zec => Some("0xbe9b59d178f0d6a97ab4c343bff2aa69caa1eaae3e9048a65788c529b125bb24"),
            Self::Custom(_) => None,
        }
    }

    pub fn binance_symbol(&self) -> Option<String> {
        match self {
            Self::Btc => Some("btcusdt".to_string()),
            Self::Eth => Some("ethusdt".to_string()),
            Self::Zec => Some("zecusdt".to_string()),
            Self::Custom(s) if !s.is_empty() => Some(format!("{}usdt", s.to_ascii_lowercase())),
            Self::Custom(_) => None,
        }
    }
}

/// Latest external spot/signal observation for an asset.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct SignalTick {
    /// Primary spot price used for fair-value and strike comparisons (Pyth if live, else fallback).
    pub spot: f64,
    /// Timestamp (Unix ms) of the primary spot observation.
    pub spot_ts_ms: u64,
    pub pyth_price: Option<f64>,
    pub binance_mid: Option<f64>,
    /// Short-horizon spot drift in basis points (e.g. 10s Binance move).
    pub binance_drift_bps: Option<f64>,
}

/// Top-of-book YES quotes in parts-per-million (`1_000_000 = $1.00`).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct BookTop {
    pub best_yes_bid: Option<u32>,
    pub best_yes_ask: Option<u32>,
}

impl BookTop {
    /// Effective ask price (ppm) to buy `outcome`.
    pub fn best_ask_for(&self, outcome: Outcome) -> Option<u32> {
        match outcome {
            Outcome::Yes => self.best_yes_ask,
            Outcome::No => self.best_yes_bid.map(complement_price),
        }
    }

    /// Effective bid price (ppm) to sell `outcome`.
    pub fn best_bid_for(&self, outcome: Outcome) -> Option<u32> {
        match outcome {
            Outcome::Yes => self.best_yes_bid,
            Outcome::No => self.best_yes_ask.map(complement_price),
        }
    }
}

/// Metadata for an active binary market window on Tiny.
#[derive(Debug, Clone)]
pub struct MarketWindow {
    pub market_id: String,
    pub slug: String,
    pub asset: AssetId,
    pub window_start_ms: u64,
    pub close_ms: u64,
    pub strike: Option<f64>,
    pub tick_size: u32,
    pub fee_terms: FeeTerms,
}

/// Open position tracked by the engine for a single market.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PositionSnapshot {
    pub market_id: String,
    pub slug: String,
    pub outcome: Outcome,
    pub strike: f64,
    pub close_ms: u64,
    pub shares_micro: u64,
    pub cost_usd: f64,
    pub stop_sent: bool,
}

/// Single leg inside a batch quote intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuoteLeg {
    pub outcome: Outcome,
    pub side: Side,
    pub price_ppm: u32,
    pub shares_micro: u64,
    pub kind: Kind,
    pub reduce_only: bool,
}

/// Pure, venue-agnostic trading intent emitted by a [`crate::strategy::Strategy`].
#[derive(Debug, Clone, PartialEq)]
pub enum OrderIntent {
    Enter {
        market_id: String,
        outcome: Outcome,
        limit_price_ppm: u32,
        stake_micro: u64,
        kind: Kind,
        reason: String,
    },
    ExitReduceOnly {
        market_id: String,
        outcome: Outcome,
        limit_price_ppm: u32,
        shares_micro: u64,
        reason: String,
    },
    QuoteBatch {
        market_id: String,
        legs: Vec<QuoteLeg>,
    },
    CancelMarket {
        market_id: String,
        side: Option<Side>,
    },
}

impl OrderIntent {
    pub fn market_id(&self) -> &str {
        match self {
            Self::Enter { market_id, .. }
            | Self::ExitReduceOnly { market_id, .. }
            | Self::QuoteBatch { market_id, .. }
            | Self::CancelMarket { market_id, .. } => market_id,
        }
    }

    /// Returns true if this intent strictly reduces or cancels exposure.
    /// Risk guards must NEVER block risk-reducing intents.
    pub fn is_risk_reducing(&self) -> bool {
        matches!(
            self,
            Self::ExitReduceOnly { .. } | Self::CancelMarket { .. }
        )
    }
}

/// Normalized execution lifecycle event emitted by an execution venue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ExecutionEvent {
    Filled {
        market_id: String,
        slug: String,
        outcome: Outcome,
        side: Side,
        price_ppm: u32,
        shares_micro: u64,
        cost_usd: f64,
    },
    StopFilled {
        market_id: String,
        slug: String,
        outcome: Outcome,
        exit_price_ppm: u32,
        recovered_usd: f64,
        net_pnl_usd: f64,
    },
    CanceledUnfilled {
        market_id: String,
    },
    Settled {
        market_id: String,
        slug: String,
        outcome: Outcome,
        won: bool,
        payout_usd: f64,
        net_pnl_usd: f64,
    },
}

/// Single aggregated price level for L2 order book telemetry.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct BookLevelView {
    pub price_ppm: u32,
    pub size_micro: u64,
}

/// Live per-window market telemetry snapshot for UIs and external supervisors.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowTelemetry {
    pub market_id: String,
    pub slug: String,
    pub asset: AssetId,
    pub tau_secs: f64,
    pub strike: Option<f64>,
    pub spot: Option<f64>,
    pub pyth_price: Option<f64>,
    pub binance_drift_bps: Option<f64>,
    pub sigma: f64,
    pub d2: Option<f64>,
    pub fair_yes_pct: Option<f64>,
    pub best_yes_bid: Option<u32>,
    pub best_yes_ask: Option<u32>,
    pub top_bids: Vec<BookLevelView>,
    pub top_asks: Vec<BookLevelView>,
}

/// Lock-free status snapshot published via `ArcSwap` for telemetry, TUI, or MCP inspection.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EngineStatus {
    pub running: bool,
    pub paused: bool,
    pub mode: String,
    pub strategy: String,
    pub equity_usd: Option<f64>,
    pub realized_pnl_usd: f64,
    pub wins: u32,
    pub losses: u32,
    pub stops: u32,
    pub open_positions: usize,
    pub tracked_markets: usize,
    pub last_tick_ms: u64,
    pub halted_reason: Option<String>,
    #[serde(default)]
    pub active_windows: Vec<WindowTelemetry>,
    #[serde(default)]
    pub positions: Vec<PositionSnapshot>,
    #[serde(default)]
    pub recent_events: Vec<String>,
    #[serde(default)]
    pub pnl_history: Vec<f64>,
}
