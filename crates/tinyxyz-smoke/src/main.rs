//! Live, strictly read-only smoke test against Tiny's production hosts.
//!
//! Never sends an order, cancel, or heartbeat. Tests public REST, live WebSocket
//! `MarketStream`, and (when `TINY_ADDRESS`, `TINY_API_KEY`, `TINY_SECRET` are set)
//! signed account reads and live `UserStream`.

#![forbid(unsafe_code)]
#![deny(dead_code, unused_imports, unused_variables, unused_mut)]

use std::sync::Arc;
use std::time::Duration;
use tinyxyz::client::TinyClient;
use tinyxyz::market_stream::MarketStreamHandle;
use tinyxyz::types::CatalogQuery;
use tinyxyz::units::micro_to_dollars;
use tinyxyz::user_stream::{UserStreamEvent, UserStreamHandle};

struct Runner {
    passes: usize,
    failures: usize,
}

impl Runner {
    fn new() -> Self {
        Self {
            passes: 0,
            failures: 0,
        }
    }

    fn check(&mut self, ok: bool, label: &str, detail: &str) {
        if ok {
            self.passes += 1;
            println!("PASS  {label}  ({detail})");
        } else {
            self.failures += 1;
            println!("FAIL  {label}  ({detail})");
        }
    }
}

#[tokio::main]
async fn main() {
    let client = match TinyClient::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("FAIL  client init  ({e})");
            std::process::exit(1);
        }
    };

    let mut r = Runner::new();
    println!("Public surfaces");

    match client.status().await {
        Ok(st) => {
            let valid = matches!(
                st.body.mode.as_str(),
                "open" | "post_only" | "paused" | "halted"
            );
            r.check(
                valid,
                "GET trade/v1/status",
                &format!("mode {}", st.body.mode),
            );
        }
        Err(e) => r.check(false, "GET trade/v1/status", &e.to_string()),
    }

    match client.sync_clock().await {
        Ok(sync) => r.check(
            sync.offset_ms.abs() < 5_000,
            "GET trade/v1/time within 5 s",
            &format!("offset {} ms, rtt {} ms", sync.offset_ms, sync.rtt_ms),
        ),
        Err(e) => r.check(false, "GET trade/v1/time", &e.to_string()),
    }

    let mut market_ids = Vec::new();
    match client
        .list_markets(&CatalogQuery {
            status: Some("MARKET_STATUS_TRADING".to_string()),
            page_size: Some(20),
            ..Default::default()
        })
        .await
    {
        Ok(page) => {
            for m in &page.markets {
                if let Some(id) = &m.onchain_market_id {
                    market_ids.push(id.clone());
                }
            }
            r.check(
                !page.markets.is_empty(),
                "catalog lists trading markets",
                &format!("{} markets on page 1", page.markets.len()),
            );
        }
        Err(e) => r.check(false, "catalog list_markets", &e.to_string()),
    }

    let mut busiest: Option<String> = None;
    let sample_ids: Vec<String> = market_ids.iter().take(8).cloned().collect();
    if !sample_ids.is_empty() {
        match client.tops(&sample_ids).await {
            Ok(tops) => {
                r.check(
                    tops.data.len() + tops.unproven.len() == sample_ids.len(),
                    "GET feed/v1/top",
                    &format!(
                        "{} proven, {} unproven",
                        tops.data.len(),
                        tops.unproven.len()
                    ),
                );
                busiest = tops
                    .data
                    .iter()
                    .find(|t| t.best_bid.is_some() && t.best_ask.is_some())
                    .map(|t| t.market_id.clone())
                    .or_else(|| sample_ids.first().cloned());
            }
            Err(e) => r.check(false, "GET feed/v1/top", &e.to_string()),
        }

        if let Some(mid) = &busiest {
            match client.book(mid).await {
                Ok(book) => {
                    let bids_ok = book.bids.windows(2).all(|w| w[0].price > w[1].price);
                    let asks_ok = book.asks.windows(2).all(|w| w[0].price < w[1].price);
                    r.check(
                        bids_ok && asks_ok,
                        "GET feed/v1/book sorted",
                        &format!("{} bids, {} asks", book.bids.len(), book.asks.len()),
                    );
                }
                Err(e) => r.check(false, "GET feed/v1/book", &e.to_string()),
            }
        }

        match client.market_cards(&sample_ids).await {
            Ok(cards) => r.check(
                !cards.data.is_empty(),
                "GET feed/v1/markets cards",
                &format!("{} cards", cards.data.len()),
            ),
            Err(e) => r.check(false, "GET feed/v1/markets", &e.to_string()),
        }

        // Live lock-free MarketStream check
        let stream = MarketStreamHandle::spawn(sample_ids.clone());
        tokio::time::sleep(Duration::from_secs(6)).await;
        let ready_count = sample_ids.iter().filter(|id| stream.is_ready(id)).count();
        r.check(
            ready_count == sample_ids.len(),
            "MarketStream lock-free WS books synced",
            &format!("{ready_count} of {}", sample_ids.len()),
        );
        if let Some(mid) = &busiest {
            let local_snap = stream.books_snapshot();
            if let (Some(local), Ok(top_page)) = (
                local_snap.get(&mid.to_ascii_lowercase()),
                client.tops(std::slice::from_ref(mid)).await,
            ) && let Some(top) = top_page.data.first()
            {
                let same = local.best_bid() == top.best_bid && local.best_ask() == top.best_ask;
                r.check(
                    same,
                    "MarketStream local book matches REST top",
                    &format!(
                        "local {:?}/{:?}, REST {:?}/{:?}",
                        local.best_bid(),
                        local.best_ask(),
                        top.best_bid,
                        top.best_ask
                    ),
                );
            }
        }
        stream.stop().await;
    }

    let unknown = format!("0x{}01", "00".repeat(19));
    match client.public_balance(&unknown).await {
        Ok(_) => r.check(false, "unknown public_balance 404", "unexpected 200"),
        Err(e) => r.check(
            e.api_reason() == Some("unknown_account"),
            "unknown public_balance 404",
            &e.to_string(),
        ),
    }

    if !client.can_read_account() {
        println!(
            "\nNo TINY_ADDRESS/TINY_API_KEY/TINY_SECRET set: skipping signed reads & UserStream."
        );
    } else {
        println!("\nSigned reads & UserStream");
        match client.balance(None).await {
            Ok(b) => {
                let avail = b.figures.available.parse::<u128>().unwrap_or(0);
                r.check(
                    true,
                    "GET account/v1/balance",
                    &format!("available ${}", micro_to_dollars(avail)),
                );
            }
            Err(e) => r.check(false, "GET account/v1/balance", &e.to_string()),
        }

        let subs = match client.sub_wallets(None).await {
            Ok(tree) => {
                r.check(
                    true,
                    "GET account/v1/sub-wallets",
                    &format!("{} sub-wallets", tree.sub_wallets.len()),
                );
                tree.sub_wallets
                    .into_iter()
                    .map(|s| s.sub_account)
                    .collect::<Vec<_>>()
            }
            Err(e) => {
                r.check(false, "GET account/v1/sub-wallets", &e.to_string());
                Vec::new()
            }
        };

        let user_stream = UserStreamHandle::spawn(Arc::clone(&client), subs);
        let mut rx = user_stream.subscribe_events();
        let mut got_live = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(UserStreamEvent::Live)) =
                tokio::time::timeout(Duration::from_millis(500), rx.recv()).await
            {
                got_live = true;
                break;
            }
        }
        r.check(got_live, "UserStream WS auth + PONG live", "session live");
        user_stream.stop().await;
    }

    println!("\n{} passed, {} failed", r.passes, r.failures);
    if r.failures > 0 {
        std::process::exit(1);
    }
}
