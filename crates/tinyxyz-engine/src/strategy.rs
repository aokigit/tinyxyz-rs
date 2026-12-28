//! Pure, synchronous strategy boundary.
//!
//! Strategies take an immutable [`MarketView`] and return [`OrderIntent`]s.
//! Because they hold no network handles or async state, the exact same strategy
//! implementation runs identically in Live, Paper, and Offline Replay modes.

use crate::types::{
    BookTop, ExecutionEvent, MarketWindow, OrderIntent, PositionSnapshot, SignalTick,
};

/// Immutable per-market snapshot passed to [`Strategy::on_tick`].
#[derive(Debug, Clone, Copy)]
pub struct MarketView<'a> {
    pub now_ms: u64,
    pub window: &'a MarketWindow,
    pub book: BookTop,
    pub signal: &'a SignalTick,
    pub sigma_per_sqrt_sec: f64,
    pub position: Option<&'a PositionSnapshot>,
    pub has_traded: bool,
}

impl<'a> MarketView<'a> {
    /// Seconds remaining until `window.close_ms` (clamped at 0.0).
    pub fn tau_secs(&self) -> f64 {
        if self.now_ms >= self.window.close_ms {
            0.0
        } else {
            ((self.window.close_ms - self.now_ms) as f64) / 1_000.0
        }
    }
}

/// Core strategy trait implemented by presets and custom user strategies.
pub trait Strategy: Send {
    /// Human-readable strategy identifier (used in logs, journals, and `EngineStatus`).
    fn name(&self) -> &str;

    /// Returns `true` if this strategy submits resting orders (`Gtc`, `Gtd`, `PostOnly`).
    /// When `true`, the live engine automatically enables Tiny's server-side heartbeat
    /// dead-man's switch so resting orders cancel if connectivity drops.
    fn uses_resting_orders(&self) -> bool {
        false
    }

    /// Volatility floor (`sigma / sqrt(sec)`) used for [`crate::vol::RangeVol`] calibration.
    /// Defaults to `0.000100` (15m crypto); short-horizon 2m strategies override lower (e.g. `0.000030`).
    fn min_sigma_per_sqrt_sec(&self) -> f64 {
        crate::vol::DEFAULT_MIN_SIGMA
    }

    /// Evaluates a single market snapshot and returns zero or more trading intents.
    fn on_tick(&mut self, view: &MarketView<'_>) -> Vec<OrderIntent>;

    /// Optional callback notified on fills, stop exits, cancels, and settlements.
    fn on_event(&mut self, _event: &ExecutionEvent) {}
}
