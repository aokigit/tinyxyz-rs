//! Multi-asset market discovery, strike locking, and Tiny 24-market WS cap enforcement.

use std::collections::HashMap;
use tinyxyz::client::TinyClient;
use tinyxyz::fees::FeeTerms;
use tinyxyz::market_stream::MarketStreamHandle;
use tinyxyz::types::CatalogQuery;

use crate::types::{AssetId, MarketWindow};

/// Tiny enforces a hard ceiling of 24 subscribed markets per WebSocket connection.
pub const MAX_WS_MARKETS: usize = 24;

#[derive(Debug, Clone)]
pub struct MarketFilter {
    pub asset: AssetId,
    pub slug_prefix: String,
    pub window_duration_ms: u64,
}

impl MarketFilter {
    pub fn crypto_15m(asset: AssetId) -> Self {
        let slug_prefix = format!("{}-15m-", asset.tag());
        Self {
            asset,
            slug_prefix,
            window_duration_ms: 900_000,
        }
    }

    pub fn crypto_2m(asset: AssetId) -> Self {
        let slug_prefix = format!("{}-2m-", asset.tag());
        Self {
            asset,
            slug_prefix,
            window_duration_ms: 120_000,
        }
    }

    pub fn crypto_1h(asset: AssetId) -> Self {
        let slug_prefix = format!("{}-1h-", asset.tag());
        Self {
            asset,
            slug_prefix,
            window_duration_ms: 3_600_000,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RefreshSummary {
    pub subscribed: Vec<String>,
    pub unsubscribed: Vec<String>,
    pub strikes_synced: usize,
}

/// Exact RFC3339 UTC timestamp parser (`YYYY-MM-DDTHH:MM:SS(.fff)Z`) -> Unix ms.
pub fn parse_rfc3339_utc_ms(s: &str) -> Option<u64> {
    let trimmed = s.trim().strip_suffix('Z')?;
    let (date, time) = trimmed.split_once('T')?;
    let mut d = date.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: i64 = d.next()?.parse().ok()?;
    let day: i64 = d.next()?.parse().ok()?;
    let mut t = time.split('.').next()?.split(':');
    let hour: i64 = t.next()?.parse().ok()?;
    let min: i64 = t.next()?.parse().ok()?;
    let sec: i64 = t.next()?.parse().ok()?;
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m_adj = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * m_adj + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hour * 3_600 + min * 60 + sec;
    u64::try_from(secs).ok().map(|v| v * 1_000)
}

/// Manages active Tiny markets across one or more [`MarketFilter`]s while respecting
/// Tiny's 24-market WebSocket subscription cap.
#[derive(Debug, Clone)]
pub struct MarketRegistry {
    filters: Vec<MarketFilter>,
    windows: HashMap<String, MarketWindow>,
    max_ws_markets: usize,
}

impl MarketRegistry {
    pub fn new(filters: Vec<MarketFilter>) -> Self {
        Self::with_cap(filters, MAX_WS_MARKETS)
    }

    pub fn with_cap(filters: Vec<MarketFilter>, max_ws_markets: usize) -> Self {
        Self {
            filters,
            windows: HashMap::new(),
            max_ws_markets: max_ws_markets.clamp(1, MAX_WS_MARKETS),
        }
    }

    pub fn filters(&self) -> &[MarketFilter] {
        &self.filters
    }

    pub fn windows(&self) -> &HashMap<String, MarketWindow> {
        &self.windows
    }

    pub fn get(&self, market_id: &str) -> Option<&MarketWindow> {
        self.windows.get(market_id)
    }

    pub fn len(&self) -> usize {
        self.windows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    /// Inserts a newly discovered window or upgrades an existing window's strike if it was missing.
    /// Returns `(inserted_new, strike_upgraded)`.
    pub fn upsert_window(&mut self, window: MarketWindow) -> (bool, bool) {
        if let Some(existing) = self.windows.get_mut(&window.market_id) {
            if existing.strike.is_none() && window.strike.is_some() {
                existing.strike = window.strike;
                return (false, true);
            }
            return (false, false);
        }
        self.windows.insert(window.market_id.clone(), window);
        (true, false)
    }

    /// Locks a live spot price as fallback strike within the first 10 seconds of window open.
    pub fn lock_live_strike(&mut self, market_id: &str, spot: f64, now_ms: u64) -> bool {
        if !spot.is_finite() || spot <= 0.0 {
            return false;
        }
        if let Some(w) = self.windows.get_mut(market_id)
            && w.strike.is_none()
            && now_ms >= w.window_start_ms
            && now_ms <= w.window_start_ms.saturating_add(10_000)
        {
            w.strike = Some(spot);
            return true;
        }
        false
    }

    /// Removes expired windows (`now_ms >= close_ms + grace_ms`) and returns their `market_id`s.
    pub fn prune_expired(&mut self, now_ms: u64, grace_ms: u64) -> Vec<String> {
        let expired: Vec<String> = self
            .windows
            .iter()
            .filter(|(_, w)| now_ms >= w.close_ms.saturating_add(grace_ms))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &expired {
            self.windows.remove(id);
        }
        expired
    }

    /// Enforces `max_ws_markets` by evicting the farthest-future markets first (keeping active
    /// and soonest-closing windows subscribed). Returns evicted `market_id`s.
    pub fn enforce_cap(&mut self) -> Vec<String> {
        if self.windows.len() <= self.max_ws_markets {
            return Vec::new();
        }
        let mut by_close: Vec<(String, u64)> = self
            .windows
            .iter()
            .map(|(id, w)| (id.clone(), w.close_ms))
            .collect();
        // Sort descending by close_ms so farthest-out windows are evicted first.
        by_close.sort_by_key(|a| std::cmp::Reverse(a.1));
        let excess = self.windows.len() - self.max_ws_markets;
        let mut evicted = Vec::with_capacity(excess);
        for (id, _) in by_close.into_iter().take(excess) {
            self.windows.remove(&id);
            evicted.push(id);
        }
        evicted
    }

    /// Polls Tiny's catalog for all configured filters, updates strikes, prunes expired markets,
    /// enforces the 24-market WS cap, and syncs subscriptions on `MarketStreamHandle`.
    pub async fn refresh(
        &mut self,
        client: &TinyClient,
        stream: &MarketStreamHandle,
        now_ms: u64,
    ) -> RefreshSummary {
        let mut summary = RefreshSummary::default();

        // 1. Prune expired windows first to free WS slots.
        let mut to_unsub = self.prune_expired(now_ms, 10_000);

        // 2. Discover active markets for each configured filter.
        let filters = self.filters.clone();
        let mut newly_added = Vec::new();
        for filter in &filters {
            let Ok(page) = client
                .list_markets(&CatalogQuery {
                    status: Some("MARKET_STATUS_TRADING".to_string()),
                    tag: Some(filter.asset.tag().to_string()),
                    page_size: Some(40),
                    ..Default::default()
                })
                .await
            else {
                continue;
            };

            for m in page.markets {
                let Some(slug) = m.slug else { continue };
                if !slug.starts_with(&filter.slug_prefix) {
                    continue;
                }
                let Some(mid) = m.onchain_market_id else {
                    continue;
                };
                let mid_lower = mid.to_ascii_lowercase();
                let Some(end_str) = m.planned_trading_end else {
                    continue;
                };
                let Some(close_ms) = parse_rfc3339_utc_ms(&end_str) else {
                    continue;
                };
                if now_ms >= close_ms.saturating_add(10_000) {
                    continue;
                }
                let catalog_strike = m
                    .open_price
                    .and_then(|p| p.value)
                    .and_then(|v| v.parse::<f64>().ok())
                    .filter(|v| *v > 0.0);

                if self.windows.contains_key(&mid_lower) {
                    let (_, upgraded) = self.upsert_window(MarketWindow {
                        market_id: mid_lower,
                        slug,
                        asset: filter.asset.clone(),
                        window_start_ms: close_ms.saturating_sub(filter.window_duration_ms),
                        close_ms,
                        strike: catalog_strike,
                        tick_size: 1_000,
                        fee_terms: FeeTerms {
                            fee_rate_bps: 250,
                            fee_exponent: 1,
                        },
                    });
                    if upgraded {
                        summary.strikes_synced += 1;
                    }
                    continue;
                }

                let (tick_size, fee_terms) = match client.market_card(&mid_lower).await {
                    Ok(c) => (
                        c.tick_size.unwrap_or(1_000),
                        FeeTerms {
                            fee_rate_bps: c.fee_rate_bps,
                            fee_exponent: c.fee_exponent,
                        },
                    ),
                    Err(_) => (
                        1_000,
                        FeeTerms {
                            fee_rate_bps: 250,
                            fee_exponent: 1,
                        },
                    ),
                };

                let (inserted, _) = self.upsert_window(MarketWindow {
                    market_id: mid_lower.clone(),
                    slug,
                    asset: filter.asset.clone(),
                    window_start_ms: close_ms.saturating_sub(filter.window_duration_ms),
                    close_ms,
                    strike: catalog_strike,
                    tick_size,
                    fee_terms,
                });
                if inserted {
                    if catalog_strike.is_some() {
                        summary.strikes_synced += 1;
                    }
                    newly_added.push(mid_lower);
                }
            }
        }

        // 3. Enforce hard 24-market WS ceiling before subscribing.
        let evicted = self.enforce_cap();
        if !evicted.is_empty() {
            newly_added.retain(|id| !evicted.contains(id));
            to_unsub.extend(evicted);
        }

        if !to_unsub.is_empty() {
            stream.unsubscribe(to_unsub.clone()).await;
            summary.unsubscribed = to_unsub;
        }
        if !newly_added.is_empty() {
            stream.subscribe(newly_added.clone()).await;
            summary.subscribed = newly_added;
        }

        summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_window(id: &str, close_ms: u64, strike: Option<f64>) -> MarketWindow {
        MarketWindow {
            market_id: id.to_string(),
            slug: format!("btc-15m-{id}"),
            asset: AssetId::Btc,
            window_start_ms: close_ms.saturating_sub(900_000),
            close_ms,
            strike,
            tick_size: 1_000,
            fee_terms: FeeTerms {
                fee_rate_bps: 250,
                fee_exponent: 1,
            },
        }
    }

    #[test]
    fn parses_rfc3339_utc_timestamps() {
        assert_eq!(parse_rfc3339_utc_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_utc_ms("2026-12-27T15:00:00.000Z"),
            Some(1_798_383_600_000)
        );
    }

    #[test]
    fn enforces_ws_cap_and_upgrades_late_strikes() {
        let mut reg = MarketRegistry::with_cap(
            vec![
                MarketFilter::crypto_15m(AssetId::Btc),
                MarketFilter::crypto_15m(AssetId::Eth),
            ],
            3,
        );

        assert_eq!(
            reg.upsert_window(mk_window("0x1", 1_000_000, None)),
            (true, false)
        );
        assert_eq!(
            reg.upsert_window(mk_window("0x1", 1_000_000, Some(90_000.0))),
            (false, true)
        );
        assert_eq!(reg.get("0x1").unwrap().strike, Some(90_000.0));

        reg.upsert_window(mk_window("0x2", 2_000_000, Some(90_100.0)));
        reg.upsert_window(mk_window("0x3", 3_000_000, Some(90_200.0)));
        reg.upsert_window(mk_window("0x4", 4_000_000, Some(90_300.0)));

        // Cap is 3 -> farthest future window (0x4) must be evicted.
        let evicted = reg.enforce_cap();
        assert_eq!(evicted, vec!["0x4".to_string()]);
        assert_eq!(reg.len(), 3);
        assert!(reg.get("0x1").is_some());
        assert!(reg.get("0x4").is_none());

        // Prune expired window 0x1 once past close + grace.
        let expired = reg.prune_expired(1_010_000, 10_000);
        assert_eq!(expired, vec!["0x1".to_string()]);
        assert_eq!(reg.len(), 2);
    }
}
