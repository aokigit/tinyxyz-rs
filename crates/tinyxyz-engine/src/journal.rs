//! Append-only JSONL execution journal and session performance summarizer.

use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use crate::types::ExecutionEvent;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JournalRecord {
    Signal {
        ts_ms: u64,
        market_id: String,
        slug: String,
        reason: String,
    },
    Event {
        ts_ms: u64,
        event: ExecutionEvent,
    },
    RiskHalt {
        ts_ms: u64,
        reason: String,
        realized_pnl_usd: f64,
    },
}

pub struct JournalWriter {
    writer: BufWriter<File>,
}

impl JournalWriter {
    pub fn open_append(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create journal dir failed: {e}"))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| format!("open journal failed: {e}"))?;
        Ok(Self {
            writer: BufWriter::new(file),
        })
    }

    pub fn write(&mut self, rec: &JournalRecord) -> Result<(), String> {
        let line = serde_json::to_string(rec).map_err(|e| format!("journal serialize: {e}"))?;
        writeln!(self.writer, "{line}").map_err(|e| format!("journal write: {e}"))?;
        self.writer
            .flush()
            .map_err(|e| format!("journal flush: {e}"))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JournalSummary {
    pub signals: u32,
    pub fills: u32,
    pub wins: u32,
    pub losses: u32,
    pub stops: u32,
    pub win_rate_pct: f64,
    pub avg_entry_cents: f64,
    pub avg_win_usd: f64,
    pub avg_loss_usd: f64,
    pub profit_factor: f64,
    pub expectancy_usd: f64,
    pub realized_pnl_usd: f64,
    pub max_drawdown_usd: f64,
}

pub fn summarize_records(records: &[JournalRecord]) -> JournalSummary {
    let mut s = JournalSummary::default();
    let mut entry_cents_sum = 0.0;
    let mut gross_win_usd = 0.0_f64;
    let mut gross_loss_usd = 0.0_f64;
    let mut cum_pnl = 0.0_f64;
    let mut peak_pnl = 0.0_f64;

    for rec in records {
        match rec {
            JournalRecord::Signal { .. } => s.signals += 1,
            JournalRecord::RiskHalt { .. } => {}
            JournalRecord::Event { event, .. } => match event {
                ExecutionEvent::Filled { price_ppm, .. } => {
                    s.fills += 1;
                    entry_cents_sum += f64::from(*price_ppm) / 10_000.0;
                }
                ExecutionEvent::StopFilled { net_pnl_usd, .. } => {
                    s.stops += 1;
                    s.losses += 1;
                    if *net_pnl_usd >= 0.0 {
                        gross_win_usd += net_pnl_usd;
                    } else {
                        gross_loss_usd += net_pnl_usd.abs();
                    }
                    cum_pnl += net_pnl_usd;
                    peak_pnl = peak_pnl.max(cum_pnl);
                    s.max_drawdown_usd = s.max_drawdown_usd.max(peak_pnl - cum_pnl);
                }
                ExecutionEvent::Settled {
                    won, net_pnl_usd, ..
                } => {
                    if *won {
                        s.wins += 1;
                        gross_win_usd += net_pnl_usd.max(0.0);
                    } else {
                        s.losses += 1;
                        gross_loss_usd += net_pnl_usd.abs();
                    }
                    cum_pnl += net_pnl_usd;
                    peak_pnl = peak_pnl.max(cum_pnl);
                    s.max_drawdown_usd = s.max_drawdown_usd.max(peak_pnl - cum_pnl);
                }
                ExecutionEvent::CanceledUnfilled { .. } => {}
            },
        }
    }

    let decided = s.wins + s.losses;
    s.win_rate_pct = if decided > 0 {
        (f64::from(s.wins) / f64::from(decided)) * 100.0
    } else {
        0.0
    };
    s.avg_entry_cents = if s.fills > 0 {
        entry_cents_sum / f64::from(s.fills)
    } else {
        0.0
    };
    s.avg_win_usd = if s.wins > 0 {
        gross_win_usd / f64::from(s.wins)
    } else {
        0.0
    };
    s.avg_loss_usd = if s.losses > 0 {
        gross_loss_usd / f64::from(s.losses)
    } else {
        0.0
    };
    s.profit_factor = if gross_loss_usd > 0.0 {
        gross_win_usd / gross_loss_usd
    } else if gross_win_usd > 0.0 {
        f64::INFINITY
    } else {
        0.0
    };
    s.expectancy_usd = if decided > 0 {
        cum_pnl / f64::from(decided)
    } else {
        0.0
    };
    s.realized_pnl_usd = cum_pnl;
    s
}

pub fn summarize_jsonl_file(path: &Path) -> Result<JournalSummary, String> {
    let file = File::open(path).map_err(|e| format!("open journal failed: {e}"))?;
    let reader = BufReader::new(file);
    let mut records = Vec::new();
    for line in reader.lines() {
        let line = line.map_err(|e| format!("read journal line: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(rec) = serde_json::from_str::<JournalRecord>(trimmed) {
            records.push(rec);
        }
    }
    Ok(summarize_records(&records))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tinyxyz::units::{Outcome, Side};

    #[test]
    fn summarizes_wins_stops_avg_entry_and_drawdown() {
        let recs = vec![
            JournalRecord::Event {
                ts_ms: 1,
                event: ExecutionEvent::Filled {
                    market_id: "0x1".into(),
                    slug: "btc-15m-1".into(),
                    outcome: Outcome::Yes,
                    side: Side::Buy,
                    price_ppm: 640_000,
                    shares_micro: 3_000_000,
                    cost_usd: 1.94,
                },
            },
            JournalRecord::Event {
                ts_ms: 2,
                event: ExecutionEvent::Settled {
                    market_id: "0x1".into(),
                    slug: "btc-15m-1".into(),
                    outcome: Outcome::Yes,
                    won: true,
                    payout_usd: 3.0,
                    net_pnl_usd: 1.06,
                },
            },
            JournalRecord::Event {
                ts_ms: 3,
                event: ExecutionEvent::Filled {
                    market_id: "0x2".into(),
                    slug: "btc-15m-2".into(),
                    outcome: Outcome::No,
                    side: Side::Sell,
                    price_ppm: 680_000,
                    shares_micro: 3_000_000,
                    cost_usd: 2.06,
                },
            },
            JournalRecord::Event {
                ts_ms: 4,
                event: ExecutionEvent::StopFilled {
                    market_id: "0x2".into(),
                    slug: "btc-15m-2".into(),
                    outcome: Outcome::No,
                    exit_price_ppm: 400_000,
                    recovered_usd: 1.20,
                    net_pnl_usd: -0.86,
                },
            },
        ];

        let sum = summarize_records(&recs);
        assert_eq!(sum.fills, 2);
        assert_eq!(sum.wins, 1);
        assert_eq!(sum.losses, 1);
        assert_eq!(sum.stops, 1);
        assert!((sum.win_rate_pct - 50.0).abs() < 1e-6);
        assert!((sum.avg_entry_cents - 66.0).abs() < 1e-6);
        assert!((sum.avg_win_usd - 1.06).abs() < 1e-6);
        assert!((sum.avg_loss_usd - 0.86).abs() < 1e-6);
        assert!((sum.profit_factor - (1.06 / 0.86)).abs() < 1e-6);
        assert!((sum.expectancy_usd - 0.10).abs() < 1e-6);
        assert!((sum.realized_pnl_usd - 0.20).abs() < 1e-6);
        assert!((sum.max_drawdown_usd - 0.86).abs() < 1e-6);
    }
}
