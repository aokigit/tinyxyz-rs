//! Lock-free actor-based WebSocket stream for Tiny's public market channel
//! (`wss://feed.tiny.xyz/v1/ws/market`).
//!
//! Architecture (zero `Mutex`):
//! - Single-owner Tokio task owns the WebSocket connection and mutable book map.
//! - Callers send commands over a bounded `tokio::sync::mpsc` channel.
//! - Latest order book snapshots are published via `arc_swap::ArcSwap` for wait-free reads.
//! - Real-time events are broadcast via `tokio::sync::broadcast`.

use arc_swap::ArcSwap;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::orderbook::{OrderBook, PriceChange};
use crate::types::Book;

pub const MARKET_WS_URL: &str = "wss://feed.tiny.xyz/v1/ws/market";
pub const MAX_MARKETS_PER_CONNECTION: usize = 24;

#[derive(Debug, Clone)]
pub enum MarketEvent {
    Book { market_id: String },
    Gap { expected: u64, got: u64 },
    Desync { market_id: String },
    Error(String),
}

enum MarketCmd {
    Subscribe(Vec<String>),
    Unsubscribe(Vec<String>),
    Stop,
}

pub struct MarketStreamHandle {
    cmd_tx: mpsc::Sender<MarketCmd>,
    events_tx: broadcast::Sender<MarketEvent>,
    books: Arc<ArcSwap<HashMap<String, OrderBook>>>,
    ready: Arc<ArcSwap<HashSet<String>>>,
}

impl MarketStreamHandle {
    /// Spawns the lock-free market stream actor on Tiny's default production feed URL.
    pub fn spawn(initial_markets: Vec<String>) -> Self {
        Self::spawn_with_url(MARKET_WS_URL.to_string(), initial_markets)
    }

    /// Spawns the lock-free market stream actor against a custom WebSocket URL.
    pub fn spawn_with_url(ws_url: String, initial_markets: Vec<String>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let (events_tx, _) = broadcast::channel(512);
        let books = Arc::new(ArcSwap::from_pointee(HashMap::new()));
        let ready = Arc::new(ArcSwap::from_pointee(HashSet::new()));

        let actor_books = Arc::clone(&books);
        let actor_ready = Arc::clone(&ready);
        let actor_events = events_tx.clone();

        tokio::spawn(async move {
            run_market_actor(
                ws_url,
                initial_markets,
                cmd_rx,
                actor_events,
                actor_books,
                actor_ready,
            )
            .await;
        });

        Self {
            cmd_tx,
            events_tx,
            books,
            ready,
        }
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<MarketEvent> {
        self.events_tx.subscribe()
    }

    pub async fn subscribe(&self, market_ids: Vec<String>) {
        let _ = self.cmd_tx.send(MarketCmd::Subscribe(market_ids)).await;
    }

    pub async fn unsubscribe(&self, market_ids: Vec<String>) {
        let _ = self.cmd_tx.send(MarketCmd::Unsubscribe(market_ids)).await;
    }

    pub async fn stop(&self) {
        let _ = self.cmd_tx.send(MarketCmd::Stop).await;
    }

    /// Wait-free snapshot read of all local order books.
    pub fn books_snapshot(&self) -> Arc<HashMap<String, OrderBook>> {
        self.books.load_full()
    }

    /// Wait-free check whether a market has received a synced `book` snapshot.
    pub fn is_ready(&self, market_id: &str) -> bool {
        self.ready.load().contains(&market_id.to_ascii_lowercase())
    }
}

fn subscribe_msg(ids: &[String], initial_type: bool) -> String {
    let head = if initial_type {
        r#""type":"market""#
    } else {
        r#""operation":"subscribe""#
    };
    let quoted: Vec<String> = ids.iter().map(|id| format!(r#""{id}""#)).collect();
    format!(r#"{{{head},"market_ids":[{}]}}"#, quoted.join(","))
}

fn unsubscribe_msg(ids: &[String]) -> String {
    let quoted: Vec<String> = ids.iter().map(|id| format!(r#""{id}""#)).collect();
    format!(
        r#"{{"operation":"unsubscribe","market_ids":[{}]}}"#,
        quoted.join(",")
    )
}

async fn run_market_actor(
    ws_url: String,
    initial_markets: Vec<String>,
    mut cmd_rx: mpsc::Receiver<MarketCmd>,
    events_tx: broadcast::Sender<MarketEvent>,
    books_pub: Arc<ArcSwap<HashMap<String, OrderBook>>>,
    ready_pub: Arc<ArcSwap<HashSet<String>>>,
) {
    let mut markets: HashSet<String> = initial_markets
        .into_iter()
        .take(MAX_MARKETS_PER_CONNECTION)
        .map(|m| m.to_ascii_lowercase())
        .collect();
    let mut books: HashMap<String, OrderBook> = HashMap::new();
    let mut ready: HashSet<String> = HashSet::new();

    let mut attempt: u32 = 0;

    'reconnect: loop {
        ready.clear();
        ready_pub.store(Arc::new(ready.clone()));

        let ws_stream =
            match tokio::time::timeout(Duration::from_secs(15), connect_async(ws_url.as_str()))
                .await
            {
                Ok(Ok((ws, _))) => {
                    attempt = 0;
                    ws
                }
                Ok(Err(e)) => {
                    let _ = events_tx.send(MarketEvent::Error(format!("ws connect failed: {e}")));
                    let wait =
                        Duration::from_millis((500_u64 * (1_u64 << attempt.min(5))).min(15_000));
                    attempt = attempt.saturating_add(1);
                    let sleep = tokio::time::sleep(wait);
                    tokio::pin!(sleep);
                    loop {
                        tokio::select! {
                            () = &mut sleep => continue 'reconnect,
                            cmd = cmd_rx.recv() => {
                                match cmd {
                                    None | Some(MarketCmd::Stop) => return,
                                    Some(MarketCmd::Subscribe(ids)) => {
                                        for id in ids {
                                            let lower = id.to_ascii_lowercase();
                                            if markets.len() < MAX_MARKETS_PER_CONNECTION {
                                                markets.insert(lower);
                                            }
                                        }
                                    }
                                    Some(MarketCmd::Unsubscribe(ids)) => {
                                        for id in ids {
                                            let lower = id.to_ascii_lowercase();
                                            markets.remove(&lower);
                                            books.remove(&lower);
                                        }
                                        books_pub.store(Arc::new(books.clone()));
                                    }
                                }
                            }
                        }
                    }
                }
                Err(_) => {
                    let _ = events_tx.send(MarketEvent::Error("ws connect timeout".to_string()));
                    let wait =
                        Duration::from_millis((500_u64 * (1_u64 << attempt.min(5))).min(15_000));
                    attempt = attempt.saturating_add(1);
                    tokio::time::sleep(wait).await;
                    continue 'reconnect;
                }
            };

        let (mut sink, mut stream) = ws_stream.split();
        if !markets.is_empty() {
            let list: Vec<String> = markets.iter().cloned().collect();
            let _ = sink
                .send(Message::Text(subscribe_msg(&list, true).into()))
                .await;
        }

        let mut last_seq: u64 = 0;
        let mut last_rx = tokio::time::Instant::now();
        let mut ping_iv = tokio::time::interval(Duration::from_secs(20));
        ping_iv.reset();

        loop {
            tokio::select! {
                _ = ping_iv.tick() => {
                    if last_rx.elapsed() >= Duration::from_secs(45) {
                        let _ = events_tx.send(MarketEvent::Error("ws idle timeout; reconnecting".to_string()));
                        break;
                    }
                    if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
                cmd = cmd_rx.recv() => {
                    match cmd {
                        None | Some(MarketCmd::Stop) => {
                            let _ = sink.close().await;
                            return;
                        }
                        Some(MarketCmd::Subscribe(ids)) => {
                            let mut fresh = Vec::new();
                            for id in ids {
                                let lower = id.to_ascii_lowercase();
                                if markets.len() < MAX_MARKETS_PER_CONNECTION && markets.insert(lower.clone()) {
                                    ready.remove(&lower);
                                    fresh.push(lower);
                                }
                            }
                            if !fresh.is_empty() {
                                ready_pub.store(Arc::new(ready.clone()));
                                let _ = sink.send(Message::Text(subscribe_msg(&fresh, false).into())).await;
                            }
                        }
                        Some(MarketCmd::Unsubscribe(ids)) => {
                            let mut removed = Vec::new();
                            for id in ids {
                                let lower = id.to_ascii_lowercase();
                                if markets.remove(&lower) {
                                    ready.remove(&lower);
                                    books.remove(&lower);
                                    removed.push(lower);
                                }
                            }
                            if !removed.is_empty() {
                                books_pub.store(Arc::new(books.clone()));
                                ready_pub.store(Arc::new(ready.clone()));
                                let _ = sink.send(Message::Text(unsubscribe_msg(&removed).into())).await;
                            }
                        }
                    }
                }
                msg = stream.next() => {
                    last_rx = tokio::time::Instant::now();
                    let text = match msg {
                        Some(Ok(Message::Text(t))) => t.to_string(),
                        Some(Ok(Message::Ping(p))) => {
                            let _ = sink.send(Message::Pong(p)).await;
                            continue;
                        }
                        Some(Ok(Message::Pong(_))) => continue,
                        Some(Ok(Message::Close(_))) | None => break,
                        Some(Err(e)) => {
                            let _ = events_tx.send(MarketEvent::Error(format!("ws read error: {e}")));
                            break;
                        }
                        _ => continue,
                    };
                    if text == "PONG" {
                        continue;
                    }
                    let Ok(val) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    if let Some(seq_str) = val.get("seq").and_then(Value::as_str)
                        && let Ok(seq) = seq_str.parse::<u64>()
                    {
                        if last_seq != 0 && seq != last_seq + 1 {
                            let _ = events_tx.send(MarketEvent::Gap { expected: last_seq + 1, got: seq });
                            ready.clear();
                            ready_pub.store(Arc::new(ready.clone()));
                            let list: Vec<String> = markets.iter().cloned().collect();
                            if !list.is_empty() {
                                let _ = sink.send(Message::Text(subscribe_msg(&list, false).into())).await;
                            }
                        }
                        last_seq = seq;
                    }
                    let event_type = val.get("event_type").and_then(Value::as_str).unwrap_or("");
                    let market_id = val.get("market_id").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
                    match event_type {
                        "book" => {
                            if !markets.contains(&market_id) {
                                continue;
                            }
                            if let Ok(book_msg) = serde_json::from_value::<Book>(val) {
                                let entry = books.entry(market_id.clone()).or_insert_with(|| OrderBook::new(&market_id));
                                entry.replace(&book_msg);
                                ready.insert(market_id.clone());
                                books_pub.store(Arc::new(books.clone()));
                                ready_pub.store(Arc::new(ready.clone()));
                                let _ = events_tx.send(MarketEvent::Book { market_id });
                            }
                        }
                        "price_change" => {
                            if !ready.contains(&market_id) {
                                continue;
                            }
                            if let Some(changes_val) = val.get("price_changes")
                                && let Ok(changes) = serde_json::from_value::<Vec<PriceChange>>(changes_val.clone())
                                && let Some(ob) = books.get_mut(&market_id)
                            {
                                let epoch = val.get("epoch").and_then(Value::as_str).map(ToString::to_string);
                                let update_seq = val.get("update_seq").and_then(Value::as_str).map(ToString::to_string);
                                ob.apply(&changes, epoch, update_seq);
                                let expected_bid = val.get("best_bid").and_then(Value::as_u64).map(|v| v as u32);
                                let expected_ask = val.get("best_ask").and_then(Value::as_u64).map(|v| v as u32);
                                if ob.best_bid() != expected_bid || ob.best_ask() != expected_ask {
                                    ready.remove(&market_id);
                                    ready_pub.store(Arc::new(ready.clone()));
                                    let _ = events_tx.send(MarketEvent::Desync { market_id: market_id.clone() });
                                    let _ = sink.send(Message::Text(subscribe_msg(&[market_id], false).into())).await;
                                } else {
                                    books_pub.store(Arc::new(books.clone()));
                                    let _ = events_tx.send(MarketEvent::Book { market_id });
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}
