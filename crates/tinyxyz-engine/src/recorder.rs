//! Append-only JSONL tick recorder capturing live Tiny top-of-book quotes and external spot ticks
//! for deterministic offline replay and parameter sweeps.

use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use crate::types::{AssetId, SignalTick};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedTick {
    pub ts_ms: u64,
    pub market_id: String,
    pub slug: String,
    pub asset: AssetId,
    pub window_start_ms: u64,
    pub close_ms: u64,
    pub strike: Option<f64>,
    pub tick_size: u32,
    pub fee_rate_bps: u32,
    pub fee_exponent: u8,
    pub best_yes_bid: Option<u32>,
    pub best_yes_ask: Option<u32>,
    pub signal: SignalTick,
}

pub struct TickRecorder {
    writer: BufWriter<File>,
}

impl TickRecorder {
    pub fn open_append(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create recorder dir failed: {e}"))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| format!("open recorder file failed: {e}"))?;
        Ok(Self {
            writer: BufWriter::new(file),
        })
    }

    pub fn write_tick(&mut self, tick: &RecordedTick) -> Result<(), String> {
        let line = serde_json::to_string(tick).map_err(|e| format!("serialize tick: {e}"))?;
        writeln!(self.writer, "{line}").map_err(|e| format!("write tick: {e}"))?;
        self.writer.flush().map_err(|e| format!("flush tick: {e}"))
    }
}

pub fn load_recorded_ticks(path: &Path) -> Result<Vec<RecordedTick>, String> {
    let file = File::open(path).map_err(|e| format!("open ticks file failed: {e}"))?;
    let reader = BufReader::new(file);
    let mut ticks = Vec::new();
    for line in reader.lines() {
        let line = line.map_err(|e| format!("read ticks line: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let rec: RecordedTick =
            serde_json::from_str(trimmed).map_err(|e| format!("parse tick json: {e}"))?;
        ticks.push(rec);
    }
    ticks.sort_by_key(|t| t.ts_ms);
    Ok(ticks)
}
