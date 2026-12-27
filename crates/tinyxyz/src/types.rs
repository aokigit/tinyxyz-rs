//! REST and WebSocket wire types for the Tiny exchange API.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::units::{Kind, Side};

// ------------------------------------------------------------------ catalog

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturedPrice {
    pub value: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogMarket {
    pub id: u64,
    pub slug: Option<String>,
    pub title: Option<String>,
    pub rules: Option<String>,
    pub status: Option<String>,
    pub onchain_market_id: Option<String>,
    pub planned_trading_start: Option<String>,
    pub planned_trading_end: Option<String>,
    pub yes_label: Option<String>,
    pub no_label: Option<String>,
    pub tags: Option<Vec<String>>,
    pub payout: Option<u32>,
    pub open_price: Option<CapturedPrice>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListMarketsResponse {
    #[serde(default)]
    pub markets: Vec<CatalogMarket>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SingleMarketResponse {
    pub market: CatalogMarket,
}

#[derive(Debug, Clone, Default)]
pub struct CatalogQuery {
    pub status: Option<String>,
    pub tag: Option<String>,
    pub onchain_market_id: Option<String>,
    pub include_archived: bool,
    pub page_size: Option<u32>,
    pub cursor: Option<String>,
}

// ------------------------------------------------------------------ market data

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BookLevel {
    pub price: u32,
    pub size: String,
    pub orders: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Book {
    pub market_id: String,
    pub bids: Vec<BookLevel>,
    pub asks: Vec<BookLevel>,
    pub last_trade_price: Option<u32>,
    pub timestamp: Option<String>,
    pub epoch: Option<String>,
    pub update_seq: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BooksPage {
    pub data: Vec<Book>,
    pub unproven: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TopEntry {
    pub market_id: String,
    pub best_bid: Option<u32>,
    pub best_ask: Option<u32>,
    pub mid: Option<u32>,
    pub spread: Option<u32>,
    pub last_trade_price: Option<u32>,
    pub epoch: Option<String>,
    pub update_seq: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TopPage {
    pub data: Vec<TopEntry>,
    pub unproven: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MarketCard {
    pub market_id: String,
    pub state: String,
    pub market_slug: Option<String>,
    pub trading_mode: Option<String>,
    pub opened_at_ms: Option<String>,
    pub closes_at_ms: Option<String>,
    pub tick_size: Option<u32>,
    pub fee_rate_bps: u32,
    pub fee_exponent: u8,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MarketsPage {
    pub data: Vec<MarketCard>,
    pub unproven: Vec<String>,
}

// ------------------------------------------------------------------ trading frames

#[derive(Debug, Clone, Deserialize)]
pub struct Frame<B> {
    #[serde(rename = "type")]
    pub kind: String,
    pub body: B,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VenueStatusBody {
    pub mode: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VenueTimeBody {
    pub unix_ms: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OrderSubmittedBody {
    pub order_id: String,
    pub balance_seq: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BatchMemberResult {
    pub salt: String,
    pub order_id: Option<String>,
    pub reason: Option<String>,
    pub mark: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OrderBatchResultBody {
    pub results: Vec<BatchMemberResult>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CancelAcceptedBody {
    pub swept: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HeartbeatOkBody {
    pub window_ms: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiKeysBody {
    pub api_keys: Vec<String>,
}

// ------------------------------------------------------------------ account

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Anchor {
    pub incarnation: String,
    pub event_seq: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OrderRow {
    pub order_id: String,
    pub salt: String,
    pub market_id: String,
    pub side: Side,
    pub kind: Kind,
    pub reduce_only: bool,
    pub price: u32,
    pub amount: String,
    pub remaining: String,
    pub deadline: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OrdersPage {
    pub next_cursor: Option<String>,
    pub orders: Vec<OrderRow>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BalanceFigures {
    pub balance_seq: String,
    pub available: String,
    pub locked: String,
    pub unverified: String,
    pub withdrawable: String,
    pub withdrawing: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BalancePage {
    pub anchor: Anchor,
    #[serde(flatten)]
    pub figures: BalanceFigures,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PublicBalance {
    pub account: String,
    pub balance: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SubWalletRow {
    pub sub_account: String,
    pub wallet: String,
    #[serde(flatten)]
    pub figures: BalanceFigures,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SubWalletsPage {
    pub sub_wallets: Vec<SubWalletRow>,
}

// ------------------------------------------------------------------ user channel events

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UserEvent {
    pub event_type: String,
    pub incarnation: String,
    pub event_seq: String,
    pub account: Option<String>,
    #[serde(flatten)]
    pub extra: Value,
}
