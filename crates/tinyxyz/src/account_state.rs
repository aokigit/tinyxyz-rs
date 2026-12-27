//! Live account state reconstructed from an NDJSON snapshot + user-channel events.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::snapshot::ParsedSnapshot;
use crate::types::{BalanceFigures, SubWalletRow, UserEvent};
use crate::units::Side;

#[derive(Debug, Clone)]
pub struct OpenOrder {
    pub order_id: String,
    pub market_id: String,
    pub side: Side,
    pub price: u32,
    pub amount: String,
    pub remaining: String,
}

#[derive(Debug, Clone)]
pub struct PositionInfo {
    pub position: String,
    pub known: bool,
}

#[derive(Debug, Clone)]
struct BoundedSet {
    max: usize,
    set: HashSet<String>,
    queue: VecDeque<String>,
}

impl BoundedSet {
    fn new(max: usize) -> Self {
        Self {
            max,
            set: HashSet::new(),
            queue: VecDeque::new(),
        }
    }

    fn insert(&mut self, value: String) -> bool {
        if !self.set.insert(value.clone()) {
            return false;
        }
        self.queue.push_back(value);
        if self.queue.len() > self.max
            && let Some(oldest) = self.queue.pop_front()
        {
            self.set.remove(&oldest);
        }
        true
    }
}

#[derive(Debug, Clone)]
pub struct AccountState {
    pub account: String,
    pub parent: Option<String>,
    pub incarnation: String,
    pub event_seq: String,
    pub orders: HashMap<String, OpenOrder>,
    pub balance: Option<BalanceFigures>,
    pub locks: HashMap<String, String>,
    pub uncleared: HashMap<String, String>,
    pub positions: HashMap<String, PositionInfo>,
    pub sub_wallets: HashMap<String, SubWalletRow>,
    seen_trades: BoundedSet,
}

impl AccountState {
    pub fn from_snapshot(snap: &ParsedSnapshot, previous: Option<&AccountState>) -> Self {
        let mut orders = HashMap::with_capacity(snap.orders.len());
        for o in &snap.orders {
            orders.insert(
                o.order_id.clone(),
                OpenOrder {
                    order_id: o.order_id.clone(),
                    market_id: o.market_id.clone(),
                    side: o.side,
                    price: o.price,
                    amount: o.amount.clone(),
                    remaining: o.remaining.clone(),
                },
            );
        }
        let mut locks = HashMap::with_capacity(snap.locks.len());
        for l in &snap.locks {
            locks.insert(l.market_id.clone(), l.required.clone());
        }
        let mut uncleared = HashMap::with_capacity(snap.uncleared.len());
        for u in &snap.uncleared {
            uncleared.insert(format!("{}:{}", u.market_id, u.side), u.qty.clone());
        }
        let mut sub_wallets = HashMap::with_capacity(snap.sub_wallets.len());
        for s in &snap.sub_wallets {
            sub_wallets.insert(s.sub_account.clone(), s.clone());
        }
        let mut positions = HashMap::new();
        if let Some(prev) = previous {
            for (m, p) in &prev.positions {
                positions.insert(
                    m.clone(),
                    PositionInfo {
                        position: p.position.clone(),
                        known: false,
                    },
                );
            }
        }
        Self {
            account: snap.account.to_ascii_lowercase(),
            parent: snap.parent.clone(),
            incarnation: snap.incarnation.clone(),
            event_seq: snap.event_seq.clone(),
            orders,
            balance: snap.balance.clone(),
            locks,
            uncleared,
            positions,
            sub_wallets,
            seen_trades: BoundedSet::new(10_000),
        }
    }

    pub fn apply(&mut self, event: &UserEvent) -> bool {
        match event.event_type.as_str() {
            "order" => self.apply_order(event),
            "trade" => {
                if !self.apply_trade(event) {
                    return false;
                }
            }
            "balance" => {
                if let Ok(b) = serde_json::from_value::<BalanceFigures>(event.extra.clone()) {
                    let newer = self.balance.as_ref().is_none_or(|cur| {
                        b.balance_seq.parse::<u64>().unwrap_or(0)
                            >= cur.balance_seq.parse::<u64>().unwrap_or(0)
                    });
                    if newer {
                        self.balance = Some(b);
                    }
                }
            }
            _ => {}
        }
        if event.event_type != "event_tail" {
            self.event_seq = event.event_seq.clone();
        }
        true
    }

    fn set_lock(&mut self, market_id: &str, required: Option<&str>) {
        if let Some(req) = required {
            if req == "0" {
                self.locks.remove(market_id);
            } else {
                self.locks.insert(market_id.to_string(), req.to_string());
            }
        }
    }

    fn apply_order(&mut self, event: &UserEvent) {
        let status = event
            .extra
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if status == "cancel_rejected" {
            return;
        }
        let market_id = event
            .extra
            .get("market_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let order_id = event
            .extra
            .get("order_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        self.set_lock(
            market_id,
            event.extra.get("required").and_then(|v| v.as_str()),
        );
        match status {
            "placed" | "reduced" => {
                let side = match event.extra.get("side").and_then(|v| v.as_str()) {
                    Some("sell") => Side::Sell,
                    _ => Side::Buy,
                };
                let price = event
                    .extra
                    .get("price")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u32;
                let remaining = event
                    .extra
                    .get("remaining")
                    .and_then(|v| v.as_str())
                    .unwrap_or("0")
                    .to_string();
                let amount = event
                    .extra
                    .get("original_size")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| remaining.clone());
                self.orders.insert(
                    order_id.to_string(),
                    OpenOrder {
                        order_id: order_id.to_string(),
                        market_id: market_id.to_string(),
                        side,
                        price,
                        amount,
                        remaining,
                    },
                );
            }
            "canceled" | "rejected" => {
                self.orders.remove(order_id);
            }
            _ => {}
        }
    }

    fn apply_trade(&mut self, event: &UserEvent) -> bool {
        let id = event.extra.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let status = event
            .extra
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !self.seen_trades.insert(format!("{id} {status}")) {
            return false;
        }
        let market_id = event
            .extra
            .get("market_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let order_id = event
            .extra
            .get("order_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let side = event
            .extra
            .get("side")
            .and_then(|v| v.as_str())
            .unwrap_or("buy");
        self.set_lock(
            market_id,
            event.extra.get("required").and_then(|v| v.as_str()),
        );
        if let Some(uq) = event.extra.get("uncleared_qty").and_then(|v| v.as_str()) {
            let k = format!("{market_id}:{side}");
            if uq == "0" {
                self.uncleared.remove(&k);
            } else {
                self.uncleared.insert(k, uq.to_string());
            }
        }
        if status == "matched"
            && let Some(rem) = event.extra.get("remaining").and_then(|v| v.as_str())
        {
            if rem == "0" {
                self.orders.remove(order_id);
            } else if let Some(ord) = self.orders.get_mut(order_id) {
                ord.remaining = rem.to_string();
            }
        }
        if status == "cleared"
            && let Some(pos) = event.extra.get("position").and_then(|v| v.as_str())
        {
            self.positions.insert(
                market_id.to_string(),
                PositionInfo {
                    position: pos.to_string(),
                    known: true,
                },
            );
        }
        true
    }
}
