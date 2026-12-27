//! Wallet-wide portfolio risk guard.
//!
//! Enforces daily drawdown halt (evaluated safely without false-tripping on open position cost),
//! max concurrent open positions across all sleeves/assets, per-market cancel cooldowns,
//! and single-order stake caps. Never blocks risk-reducing exits or cancels.

use std::collections::HashMap;

use crate::types::OrderIntent;

#[derive(Debug, Clone)]
pub struct RiskConfig {
    /// Hard daily loss limit in USD (positive number, e.g. `4.0` halts at `-$4.00`).
    pub max_daily_loss_usd: f64,
    /// Maximum concurrent open positions across all tracked markets.
    pub max_open_positions: usize,
    /// Hard cap on any single entry order's stake in micro-dollars (`1_000_000 = $1.00`).
    pub max_order_stake_micro: u64,
    /// Cooldown duration (ms) for a market after an unfilled IOC cancel.
    pub cancel_cooldown_ms: u64,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            max_daily_loss_usd: 4.0,
            max_open_positions: 2,
            max_order_stake_micro: 5_000_000,
            cancel_cooldown_ms: 5_000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskDecision {
    Approved,
    Rejected(&'static str),
}

#[derive(Debug, Clone)]
pub struct PortfolioRiskGuard {
    cfg: RiskConfig,
    start_equity_usd: Option<f64>,
    realized_pnl_usd: f64,
    halted_reason: Option<String>,
    cooldown_until_ms: HashMap<String, u64>,
}

impl PortfolioRiskGuard {
    pub fn new(cfg: RiskConfig) -> Self {
        Self {
            cfg,
            start_equity_usd: None,
            realized_pnl_usd: 0.0,
            halted_reason: None,
            cooldown_until_ms: HashMap::new(),
        }
    }

    pub fn set_start_equity(&mut self, equity_usd: f64) {
        self.start_equity_usd = Some(equity_usd);
    }

    pub fn realized_pnl_usd(&self) -> f64 {
        self.realized_pnl_usd
    }

    pub fn halted_reason(&self) -> Option<&str> {
        self.halted_reason.as_deref()
    }

    /// Updates realized PnL directly (used by paper/replay venues on settlement or stop exit).
    pub fn record_realized_pnl(&mut self, delta_usd: f64) {
        self.realized_pnl_usd += delta_usd;
    }

    /// Reconciles realized PnL from live exchange equity ONLY when flat (`open_positions == 0`)
    /// so open position cost never falsely trips the daily drawdown stop.
    pub fn sync_flat_equity(&mut self, current_equity_usd: f64, open_positions: usize) {
        if open_positions > 0 {
            return;
        }
        match self.start_equity_usd {
            Some(start) => self.realized_pnl_usd = current_equity_usd - start,
            None => self.start_equity_usd = Some(current_equity_usd),
        }
    }

    /// Evaluates whether the daily drawdown limit has been breached while flat.
    pub fn check_halt(&mut self, open_positions: usize) -> Option<&str> {
        if self.halted_reason.is_none()
            && open_positions == 0
            && self.realized_pnl_usd <= -self.cfg.max_daily_loss_usd
        {
            self.halted_reason = Some(format!(
                "daily drawdown limit hit (${:.2} <= -${:.2})",
                self.realized_pnl_usd, self.cfg.max_daily_loss_usd
            ));
        }
        self.halted_reason.as_deref()
    }

    pub fn set_cancel_cooldown(&mut self, market_id: String, now_ms: u64) {
        self.cooldown_until_ms.insert(
            market_id,
            now_ms.saturating_add(self.cfg.cancel_cooldown_ms),
        );
    }

    pub fn clear_market(&mut self, market_id: &str) {
        self.cooldown_until_ms.remove(market_id);
    }

    /// Validates an intent against all active risk limits.
    /// Risk-reducing intents (`ExitReduceOnly`, `CancelMarket`) are ALWAYS approved.
    pub fn check_intent(
        &self,
        intent: &OrderIntent,
        now_ms: u64,
        open_positions: usize,
    ) -> RiskDecision {
        if intent.is_risk_reducing() {
            return RiskDecision::Approved;
        }
        if self.halted_reason.is_some() {
            return RiskDecision::Rejected("risk_halted");
        }
        if open_positions >= self.cfg.max_open_positions {
            return RiskDecision::Rejected("max_open_positions");
        }
        let mid = intent.market_id();
        if self
            .cooldown_until_ms
            .get(mid)
            .is_some_and(|until| now_ms < *until)
        {
            return RiskDecision::Rejected("market_cooldown");
        }
        if let OrderIntent::Enter { stake_micro, .. } = intent
            && *stake_micro > self.cfg.max_order_stake_micro
        {
            return RiskDecision::Rejected("stake_exceeds_cap");
        }
        RiskDecision::Approved
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tinyxyz::units::{Kind, Outcome};

    fn sample_enter(market_id: &str, stake_micro: u64) -> OrderIntent {
        OrderIntent::Enter {
            market_id: market_id.to_string(),
            outcome: Outcome::Yes,
            limit_price_ppm: 650_000,
            stake_micro,
            kind: Kind::Ioc,
            reason: "test".to_string(),
        }
    }

    #[test]
    fn open_position_cost_does_not_false_trip_drawdown() {
        let mut guard = PortfolioRiskGuard::new(RiskConfig {
            max_daily_loss_usd: 4.0,
            ..Default::default()
        });
        guard.set_start_equity(10.0);

        // With 1 open position, available equity looks lower ($5.0), must NOT halt.
        guard.sync_flat_equity(5.0, 1);
        assert!(guard.check_halt(1).is_none());
        assert_eq!(guard.realized_pnl_usd(), 0.0);

        // Once flat with realized equity $5.90 (-$4.10), halt trips cleanly.
        guard.sync_flat_equity(5.9, 0);
        assert!(guard.check_halt(0).is_some());
        assert_eq!(
            guard.check_intent(&sample_enter("0xabc", 2_000_000), 1_000, 0),
            RiskDecision::Rejected("risk_halted")
        );

        // Even when halted, risk-reducing stop-loss exits are ALWAYS approved.
        let exit = OrderIntent::ExitReduceOnly {
            market_id: "0xabc".to_string(),
            outcome: Outcome::Yes,
            limit_price_ppm: 360_000,
            shares_micro: 3_000_000,
            reason: "stop".to_string(),
        };
        assert_eq!(guard.check_intent(&exit, 1_000, 1), RiskDecision::Approved);
    }

    #[test]
    fn enforces_max_positions_cooldown_and_stake_cap() {
        let mut guard = PortfolioRiskGuard::new(RiskConfig {
            max_daily_loss_usd: 4.0,
            max_open_positions: 2,
            max_order_stake_micro: 2_500_000,
            cancel_cooldown_ms: 5_000,
        });

        assert_eq!(
            guard.check_intent(&sample_enter("0x1", 2_000_000), 1_000, 1),
            RiskDecision::Approved
        );
        assert_eq!(
            guard.check_intent(&sample_enter("0x1", 2_000_000), 1_000, 2),
            RiskDecision::Rejected("max_open_positions")
        );
        assert_eq!(
            guard.check_intent(&sample_enter("0x1", 3_000_000), 1_000, 0),
            RiskDecision::Rejected("stake_exceeds_cap")
        );

        guard.set_cancel_cooldown("0x1".to_string(), 10_000);
        assert_eq!(
            guard.check_intent(&sample_enter("0x1", 2_000_000), 14_999, 0),
            RiskDecision::Rejected("market_cooldown")
        );
        assert_eq!(
            guard.check_intent(&sample_enter("0x1", 2_000_000), 15_000, 0),
            RiskDecision::Approved
        );
    }
}
