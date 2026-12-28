//! Disconnect-proof external signal feeds (`PythHermesFeed`, `BinanceTickerFeed`,
//! `CompositeSpotFeed`) over lock-free `tokio::sync::watch` channels.

use futures_util::StreamExt;
use serde_json::Value;
use std::collections::VecDeque;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::env_config::EnvConfig;
use crate::types::{AssetId, SignalTick};

/// Default staleness threshold (ms) for external ticks.
pub const DEFAULT_MAX_STALE_MS: u64 = 5_000;
/// Pyth SSE staleness window (ms) before falling back to Binance mid.
pub const PYTH_STALE_MS: u64 = 15_000;
pub const DEFAULT_PYTH_HERMES_URL: &str = "https://hermes.pyth.network";
pub const DEFAULT_BINANCE_WS_BASES: [&str; 2] = [
    "wss://stream.binance.com:9443/ws",
    "wss://data-stream.binance.vision/ws",
];

/// Configurable external feed endpoints and symbol/feed-id overrides for [`CompositeSpotFeed`].
///
/// Decouples feed providers from hardcoded URLs so users can point at private Pyth Hermes
/// endpoints, regional exchange mirrors, or newly listed Tiny assets (e.g. SOL) without
/// modifying library code.
#[derive(Debug, Clone)]
pub struct FeedConfig {
    pub pyth_base_url: String,
    pub pyth_feed_id: Option<String>,
    pub pyth_token: Option<String>,
    pub binance_ws_bases: Vec<String>,
    pub binance_symbol: Option<String>,
    pub max_stale_ms: u64,
}

impl FeedConfig {
    pub fn for_asset(asset: &AssetId, pyth_token: Option<String>) -> Self {
        Self {
            pyth_base_url: DEFAULT_PYTH_HERMES_URL.to_string(),
            pyth_feed_id: asset.pyth_feed_id().map(ToString::to_string),
            pyth_token,
            binance_ws_bases: DEFAULT_BINANCE_WS_BASES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            binance_symbol: asset.binance_symbol(),
            max_stale_ms: DEFAULT_MAX_STALE_MS,
        }
    }

    pub fn with_pyth_base_url(mut self, url: impl Into<String>) -> Self {
        self.pyth_base_url = url.into().trim_end_matches('/').to_string();
        self
    }

    pub fn with_pyth_feed_id(mut self, feed_id: impl Into<String>) -> Self {
        self.pyth_feed_id = Some(feed_id.into());
        self
    }

    pub fn with_binance_ws_bases(mut self, bases: Vec<String>) -> Self {
        self.binance_ws_bases = bases;
        self
    }

    pub fn with_binance_symbol(mut self, sym: Option<String>) -> Self {
        self.binance_symbol = sym;
        self
    }

    pub fn with_max_stale_ms(mut self, ms: u64) -> Self {
        self.max_stale_ms = ms;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PythTick {
    pub price: f64,
    pub ts_ms: u64,
    pub drift_bps: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BinanceTick {
    pub mid: f64,
    pub drift_bps: f64,
    pub ts_ms: u64,
}

/// Abstract signal feed boundary for strategies and engines.
pub trait MarketSignalFeed: Send + Sync {
    fn asset(&self) -> &AssetId;
    fn subscribe(&self) -> watch::Receiver<Option<SignalTick>>;
    fn latest(&self, now_ms: u64) -> Option<SignalTick>;
}

fn local_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Pure parser for a single Pyth Hermes SSE `data:` line.
pub fn parse_pyth_sse_line(line: &str) -> Option<PythTick> {
    let js = line.trim().strip_prefix("data:")?;
    let v: Value = serde_json::from_str(js.trim()).ok()?;
    let p_obj = v
        .get("parsed")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|i| i.get("price"))?;
    let mantissa = p_obj
        .get("price")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f64>().ok())?;
    let expo = p_obj.get("expo").and_then(Value::as_i64)?;
    let ts_secs = p_obj.get("publish_time").and_then(Value::as_u64)?;
    let price = mantissa * 10_f64.powi(expo as i32);
    if !price.is_finite() || price <= 0.0 {
        return None;
    }
    Some(PythTick {
        price,
        ts_ms: ts_secs.saturating_mul(1_000),
        drift_bps: 0.0,
    })
}

/// Pure parser for a Binance `@bookTicker` JSON message, returning mid-price.
pub fn parse_binance_ticker(text: &str) -> Option<f64> {
    let v: Value = serde_json::from_str(text).ok()?;
    let bid = v
        .get("b")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f64>().ok())?;
    let ask = v
        .get("a")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f64>().ok())?;
    if !bid.is_finite() || !ask.is_finite() || bid <= 0.0 || ask <= 0.0 {
        return None;
    }
    Some(0.5 * (bid + ask))
}

/// Pure combiner that merges Pyth (primary) + Binance (fallback & drift) while filtering stale data.
pub fn compose_signal(
    pyth: Option<PythTick>,
    binance: Option<BinanceTick>,
    now_ms: u64,
    max_stale_ms: u64,
) -> Option<SignalTick> {
    let fresh_pyth =
        pyth.filter(|p| now_ms.saturating_sub(p.ts_ms) <= max_stale_ms.max(PYTH_STALE_MS));
    let fresh_bin = binance.filter(|b| now_ms.saturating_sub(b.ts_ms) <= max_stale_ms);

    let (spot, spot_ts_ms) = match (fresh_pyth, fresh_bin) {
        (Some(p), _) => (p.price, p.ts_ms),
        (None, Some(b)) => (b.mid, b.ts_ms),
        (None, None) => return None,
    };

    let drift_bps = fresh_bin
        .map(|b| b.drift_bps)
        .or_else(|| fresh_pyth.map(|p| p.drift_bps));

    Some(SignalTick {
        spot,
        spot_ts_ms,
        pyth_price: fresh_pyth.map(|p| p.price),
        binance_mid: fresh_bin.map(|b| b.mid),
        binance_drift_bps: drift_bps,
    })
}

fn spawn_pyth_task(
    base_url: String,
    feed_id: Option<String>,
    token: Option<String>,
) -> watch::Receiver<Option<PythTick>> {
    let (tx, rx) = watch::channel(None);
    let (Some(token), Some(feed_id)) = (
        token.filter(|v| !v.trim().is_empty()),
        feed_id.filter(|v| !v.trim().is_empty()),
    ) else {
        return rx;
    };
    let url = format!("{base_url}/v2/updates/price/stream?ids[]={feed_id}&parsed=true");
    tokio::spawn(async move {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_default();
        let mut history: VecDeque<(u64, f64)> = VecDeque::with_capacity(64);
        loop {
            if let Ok(Ok(resp)) = tokio::time::timeout(
                Duration::from_secs(15),
                http.get(&url).bearer_auth(&token).send(),
            )
            .await
                && resp.status().is_success()
            {
                let mut stream = resp.bytes_stream();
                let mut buf = String::new();
                while let Ok(Some(Ok(bytes))) =
                    tokio::time::timeout(Duration::from_secs(30), stream.next()).await
                {
                    buf.push_str(&String::from_utf8_lossy(&bytes));
                    while let Some(pos) = buf.find('\n') {
                        let line = buf[..pos].trim().to_string();
                        buf.drain(..=pos);
                        if let Some(mut tick) = parse_pyth_sse_line(&line) {
                            history.push_back((tick.ts_ms, tick.price));
                            while history.front().is_some_and(|(old_t, _)| {
                                tick.ts_ms.saturating_sub(*old_t) > 10_000
                            }) {
                                history.pop_front();
                            }
                            tick.drift_bps = history
                                .front()
                                .map(|(_, old_p)| ((tick.price - *old_p) / *old_p) * 10_000.0)
                                .unwrap_or(0.0);
                            let _ = tx.send(Some(tick));
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
    rx
}

fn spawn_binance_task(
    ws_bases: Vec<String>,
    symbol: Option<String>,
) -> watch::Receiver<Option<BinanceTick>> {
    let (tx, rx) = watch::channel(None);
    let Some(sym) = symbol.filter(|v| !v.trim().is_empty()) else {
        return rx;
    };
    if ws_bases.is_empty() {
        return rx;
    }
    let urls: Vec<String> = ws_bases
        .into_iter()
        .map(|base| format!("{}/{sym}@bookTicker", base.trim_end_matches('/')))
        .collect();
    tokio::spawn(async move {
        let mut idx = 0_usize;
        let mut history: VecDeque<(u64, f64)> = VecDeque::with_capacity(256);
        loop {
            let url = &urls[idx % urls.len()];
            match tokio::time::timeout(Duration::from_secs(15), connect_async(url.as_str())).await {
                Ok(Ok((ws, _))) => {
                    let (_, mut stream) = ws.split();
                    loop {
                        let msg = match tokio::time::timeout(Duration::from_secs(30), stream.next())
                            .await
                        {
                            Ok(Some(m)) => m,
                            _ => break,
                        };
                        let Ok(Message::Text(t)) = msg else {
                            if matches!(msg, Ok(Message::Close(_)) | Err(_)) {
                                break;
                            }
                            continue;
                        };
                        if let Some(mid) = parse_binance_ticker(&t) {
                            let ts = local_now_ms();
                            history.push_back((ts, mid));
                            while history
                                .front()
                                .is_some_and(|(old_t, _)| ts.saturating_sub(*old_t) > 10_000)
                            {
                                history.pop_front();
                            }
                            let drift_bps = history
                                .front()
                                .map(|(_, old_p)| ((mid - *old_p) / *old_p) * 10_000.0)
                                .unwrap_or(0.0);
                            let _ = tx.send(Some(BinanceTick {
                                mid,
                                drift_bps,
                                ts_ms: ts,
                            }));
                        }
                    }
                    idx = idx.wrapping_add(1);
                }
                _ => idx = idx.wrapping_add(1),
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
    rx
}

/// Disconnect-proof composite spot feed combining Pyth Hermes SSE + Binance `@bookTicker`.
pub struct CompositeSpotFeed {
    asset: AssetId,
    pyth_rx: watch::Receiver<Option<PythTick>>,
    binance_rx: watch::Receiver<Option<BinanceTick>>,
    combined_rx: watch::Receiver<Option<SignalTick>>,
    max_stale_ms: u64,
}

impl CompositeSpotFeed {
    pub fn spawn(asset: AssetId) -> Self {
        let token = EnvConfig::load().pyth_token();
        Self::spawn_with_config(asset.clone(), FeedConfig::for_asset(&asset, token))
    }

    pub fn spawn_with_token(asset: AssetId, pyth_token: Option<String>) -> Self {
        Self::spawn_with_config(asset.clone(), FeedConfig::for_asset(&asset, pyth_token))
    }

    pub fn spawn_with_config(asset: AssetId, cfg: FeedConfig) -> Self {
        let max_stale_ms = cfg.max_stale_ms;
        let pyth_rx = spawn_pyth_task(cfg.pyth_base_url, cfg.pyth_feed_id, cfg.pyth_token);
        let binance_rx = spawn_binance_task(cfg.binance_ws_bases, cfg.binance_symbol);
        let (combined_tx, combined_rx) = watch::channel(None);

        let mut p_rx = pyth_rx.clone();
        let mut b_rx = binance_rx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    res = p_rx.changed() => {
                        if res.is_err() { break; }
                    }
                    res = b_rx.changed() => {
                        if res.is_err() { break; }
                    }
                }
                let p = *p_rx.borrow();
                let b = *b_rx.borrow();
                let sig = compose_signal(p, b, local_now_ms(), max_stale_ms);
                if combined_tx.send(sig).is_err() {
                    break;
                }
            }
        });

        Self {
            asset,
            pyth_rx,
            binance_rx,
            combined_rx,
            max_stale_ms,
        }
    }
}

impl MarketSignalFeed for CompositeSpotFeed {
    fn asset(&self) -> &AssetId {
        &self.asset
    }

    fn subscribe(&self) -> watch::Receiver<Option<SignalTick>> {
        self.combined_rx.clone()
    }

    fn latest(&self, now_ms: u64) -> Option<SignalTick> {
        compose_signal(
            *self.pyth_rx.borrow(),
            *self.binance_rx.borrow(),
            now_ms,
            self.max_stale_ms,
        )
    }
}

/// Checks Pyth Hermes entitlement for `asset` with a quick non-streaming HTTP probe.
pub async fn probe_pyth_entitlement(asset: &AssetId, token: Option<&str>) -> String {
    let Some(feed_id) = asset.pyth_feed_id() else {
        return "no known Pyth feed_id (uses Binance fallback)".to_string();
    };
    let Some(tok) = token.filter(|v| !v.trim().is_empty()) else {
        return "skipped (PYTH_HERMES_TOKEN not set; Binance fallback active)".to_string();
    };
    let url =
        format!("https://hermes.pyth.network/v2/updates/price/latest?ids[]={feed_id}&parsed=true");
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap_or_default();
    match http.get(&url).bearer_auth(tok).send().await {
        Ok(resp) => {
            let status = resp.status();
            if status.is_success() {
                if let Ok(text) = resp.text().await
                    && let Some(tick) = parse_pyth_sse_line(&format!("data:{text}"))
                {
                    return format!("OK (live price=${:.2})", tick.price);
                }
                "OK (200)".to_string()
            } else {
                format!(
                    "HTTP {} (not entitled — will fall back to Binance)",
                    status.as_u16()
                )
            }
        }
        Err(e) => format!("unreachable ({e})"),
    }
}

/// Manual/mock signal feed for deterministic unit tests, replay, or custom external sources.
pub struct StaticSignalFeed {
    asset: AssetId,
    tx: watch::Sender<Option<SignalTick>>,
    rx: watch::Receiver<Option<SignalTick>>,
}

impl StaticSignalFeed {
    pub fn new(asset: AssetId) -> Self {
        let (tx, rx) = watch::channel(None);
        Self { asset, tx, rx }
    }

    pub fn push(&self, tick: SignalTick) {
        let _ = self.tx.send(Some(tick));
    }
}

impl MarketSignalFeed for StaticSignalFeed {
    fn asset(&self) -> &AssetId {
        &self.asset
    }

    fn subscribe(&self) -> watch::Receiver<Option<SignalTick>> {
        self.rx.clone()
    }

    fn latest(&self, _now_ms: u64) -> Option<SignalTick> {
        *self.rx.borrow()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pyth_sse_and_binance_bookticker() {
        let pyth_line = r#"data:{"parsed":[{"price":{"price":"9123450000000","expo":-8,"publish_time":1798300000}}]}"#;
        let pt = parse_pyth_sse_line(pyth_line).expect("pyth parse");
        assert!((pt.price - 91234.5).abs() < 1e-6);
        assert_eq!(pt.ts_ms, 1_798_300_000_000);

        let bin_msg = r#"{"u":123,"s":"ETHUSDT","b":"1580.40","B":"10","a":"1580.60","A":"12"}"#;
        let mid = parse_binance_ticker(bin_msg).expect("binance parse");
        assert!((mid - 1580.50).abs() < 1e-6);
    }

    #[test]
    fn compose_signal_prefers_fresh_pyth_and_rejects_stale_ticks() {
        let now = 100_000;
        let pyth = Some(PythTick {
            price: 50_000.0,
            ts_ms: 99_000,
            drift_bps: 0.5,
        });
        let bin = Some(BinanceTick {
            mid: 50_010.0,
            drift_bps: 1.8,
            ts_ms: 99_500,
        });

        let sig = compose_signal(pyth, bin, now, 5_000).expect("combined");
        assert_eq!(sig.spot, 50_000.0);
        assert_eq!(sig.pyth_price, Some(50_000.0));
        assert_eq!(sig.binance_drift_bps, Some(1.8));

        // Stale Pyth (>15s) falls back to fresh Binance.
        let stale_pyth = Some(PythTick {
            price: 49_000.0,
            ts_ms: 80_000,
            drift_bps: 0.0,
        });
        let fallback = compose_signal(stale_pyth, bin, now, 5_000).expect("fallback");
        assert_eq!(fallback.spot, 50_010.0);
        assert_eq!(fallback.pyth_price, None);

        // Both stale -> None (prevents trading on frozen feeds after disconnect).
        let stale_bin = Some(BinanceTick {
            mid: 50_010.0,
            drift_bps: 0.0,
            ts_ms: 90_000,
        });
        assert!(compose_signal(stale_pyth, stale_bin, now, 5_000).is_none());
    }

    #[test]
    fn feed_config_supports_custom_assets_and_endpoint_overrides() {
        let sol = AssetId::from_tag("sol");
        let cfg = FeedConfig::for_asset(&sol, None)
            .with_pyth_base_url("https://custom-hermes.example.com/")
            .with_pyth_feed_id("0xef0d8b6fda2ceba41da15d4095d1da392a0d2f8ed0c6c7bc0f4cfac8c280b56d")
            .with_max_stale_ms(3_000);
        assert_eq!(cfg.pyth_base_url, "https://custom-hermes.example.com");
        assert_eq!(cfg.binance_symbol.as_deref(), Some("solusdt"));
        assert_eq!(cfg.max_stale_ms, 3_000);
        assert!(cfg.pyth_feed_id.is_some());
    }
}
