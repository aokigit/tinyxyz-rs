//! NDJSON snapshot parser and integrity checker for `GET /v1/snapshot`.

use serde::Deserialize;
use serde_json::Value;

use crate::errors::TinyError;
use crate::types::{BalanceFigures, OrderRow, SubWalletRow};
use crate::units::Side;

#[derive(Debug, Clone)]
pub struct MarketLock {
    pub market_id: String,
    pub required: String,
}

#[derive(Debug, Clone)]
pub struct UnclearedFill {
    pub market_id: String,
    pub side: Side,
    pub qty: String,
}

#[derive(Debug, Clone)]
pub struct ParsedSnapshot {
    pub account: String,
    pub parent: Option<String>,
    pub incarnation: String,
    pub event_seq: String,
    pub orders: Vec<OrderRow>,
    pub locks: Vec<MarketLock>,
    pub uncleared: Vec<UnclearedFill>,
    pub balance: Option<BalanceFigures>,
    pub sub_wallets: Vec<SubWalletRow>,
}

#[derive(Deserialize)]
struct RawLine {
    #[serde(rename = "type")]
    kind: String,
    body: Value,
}

#[derive(Deserialize)]
struct SnapshotEndBody {
    account: String,
    parent: Option<String>,
    orders: usize,
    locks: usize,
    uncleared: usize,
    balances: usize,
    sub_wallets: usize,
    incarnation: String,
    event_seq: String,
}

#[derive(Deserialize)]
struct LockBody {
    market_id: String,
    required: String,
}

#[derive(Deserialize)]
struct UnclearedBody {
    market_id: String,
    side: Side,
    qty: String,
}

pub fn parse_snapshot(text: &str) -> Result<ParsedSnapshot, TinyError> {
    let mut lines = Vec::new();
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: RawLine = serde_json::from_str(trimmed)
            .map_err(|e| TinyError::Protocol(format!("snapshot line is not JSON: {e}")))?;
        lines.push(parsed);
    }

    if lines.first().map(|l| l.kind.as_str()) != Some("snapshot_begin") {
        return Err(TinyError::Protocol(
            "incomplete snapshot: does not start with snapshot_begin".to_string(),
        ));
    }
    let last = lines.last().ok_or_else(|| {
        TinyError::Protocol("incomplete snapshot: missing snapshot_end".to_string())
    })?;
    if last.kind != "snapshot_end" {
        return Err(TinyError::Protocol(
            "incomplete snapshot: does not end with snapshot_end".to_string(),
        ));
    }
    let end: SnapshotEndBody = serde_json::from_value(last.body.clone())
        .map_err(|e| TinyError::Protocol(format!("invalid snapshot_end: {e}")))?;

    let mut orders = Vec::new();
    let mut locks = Vec::new();
    let mut uncleared = Vec::new();
    let mut balance: Option<BalanceFigures> = None;
    let mut balance_count = 0_usize;
    let mut sub_wallets = Vec::new();

    for line in &lines[1..lines.len() - 1] {
        match line.kind.as_str() {
            "snapshot_order" => {
                let row: OrderRow = serde_json::from_value(line.body.clone())
                    .map_err(|e| TinyError::Protocol(format!("bad snapshot_order: {e}")))?;
                orders.push(row);
            }
            "snapshot_lock" => {
                let b: LockBody = serde_json::from_value(line.body.clone())
                    .map_err(|e| TinyError::Protocol(format!("bad snapshot_lock: {e}")))?;
                locks.push(MarketLock {
                    market_id: b.market_id,
                    required: b.required,
                });
            }
            "snapshot_uncleared" => {
                let b: UnclearedBody = serde_json::from_value(line.body.clone())
                    .map_err(|e| TinyError::Protocol(format!("bad snapshot_uncleared: {e}")))?;
                uncleared.push(UnclearedFill {
                    market_id: b.market_id,
                    side: b.side,
                    qty: b.qty,
                });
            }
            "snapshot_balance" => {
                let b: BalanceFigures = serde_json::from_value(line.body.clone())
                    .map_err(|e| TinyError::Protocol(format!("bad snapshot_balance: {e}")))?;
                balance = Some(b);
                balance_count += 1;
            }
            "snapshot_sub_wallet" => {
                let b: SubWalletRow = serde_json::from_value(line.body.clone())
                    .map_err(|e| TinyError::Protocol(format!("bad snapshot_sub_wallet: {e}")))?;
                sub_wallets.push(b);
            }
            _ => {}
        }
    }

    if orders.len() != end.orders
        || locks.len() != end.locks
        || uncleared.len() != end.uncleared
        || balance_count != end.balances
        || sub_wallets.len() != end.sub_wallets
    {
        return Err(TinyError::Protocol(
            "incomplete snapshot: line counts disagree with snapshot_end".to_string(),
        ));
    }

    Ok(ParsedSnapshot {
        account: end.account,
        parent: end.parent,
        incarnation: end.incarnation,
        event_seq: end.event_seq,
        orders,
        locks,
        uncleared,
        balance,
        sub_wallets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_ndjson_snapshot() {
        let ndjson = concat!(
            r#"{"type":"snapshot_begin","ts_ms":"1","body":{}}"#,
            "\n",
            r#"{"type":"snapshot_balance","ts_ms":"1","body":{"account":"0x1111111111111111111111111111111111111111","balance_seq":"5","available":"1000000","locked":"0","unverified":"0","withdrawable":"1000000","withdrawing":"0"}}"#,
            "\n",
            r#"{"type":"snapshot_end","ts_ms":"1","body":{"account":"0x1111111111111111111111111111111111111111","parent":null,"orders":0,"locks":0,"uncleared":0,"balances":1,"sub_wallets":0,"incarnation":"2","event_seq":"10"}}"#
        );
        let snap = parse_snapshot(ndjson).unwrap();
        assert_eq!(snap.incarnation, "2");
        assert_eq!(snap.event_seq, "10");
        assert_eq!(snap.balance.unwrap().available, "1000000");
    }
}
