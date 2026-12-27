//! Unofficial lock-free Rust MCP server for Tiny (`tiny.xyz`) over stdio JSON-RPC 2.0.
//!
//! - 12 read tools are always registered.
//! - 4 write tools (`place_order`, `cancel_order`, `cancel_market`, `cancel_all`) are
//!   registered ONLY when `TINY_ALLOW_TRADING=1` and signing credentials are configured.
//! - Every order is capped at `TINY_MAX_ORDER_USD` (default `$2`) and requires `confirm: true`
//!   before submitting. Zero `Mutex`, zero `unsafe`.

#![forbid(unsafe_code)]
#![deny(dead_code, unused_imports, unused_variables, unused_mut)]

use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tinyxyz::client::{OrderInput, PlaceResult, TinyClient};
use tinyxyz::errors::redact;
use tinyxyz::fees::{FeeTerms, estimate_order_cost, minimum_size_problem};
use tinyxyz::types::{BalanceFigures, Book, CatalogMarket, CatalogQuery, MarketCard, OrderRow};
use tinyxyz::units::{
    Kind, Outcome, Side, cents_to_ppm, complement_price, dollars_to_micro, micro_to_dollars,
    micro_to_shares, ppm_to_cents, price_problem, shares_to_micro, yes_order_from_outcome,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const SERVER_NAME: &str = "tinyxyz-mcp-rs";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const PROTOCOL_VERSION: &str = "2024-11-05";

struct ServerConfig {
    client: Arc<TinyClient>,
    trading_on: bool,
    max_order_micro: u64,
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

fn parse_env_file_into(path: &Path, vars: &mut HashMap<String, String>) -> bool {
    let Ok(contents) = fs::read_to_string(path) else {
        return false;
    };
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim();
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() || vars.contains_key(key) {
            continue;
        }
        // Strip inline `# comment` when unquoted.
        let v_trimmed = v.trim();
        let val = if v_trimmed.len() >= 2
            && ((v_trimmed.starts_with('"') && v_trimmed.ends_with('"'))
                || (v_trimmed.starts_with('\'') && v_trimmed.ends_with('\'')))
        {
            v_trimmed[1..v_trimmed.len() - 1].to_string()
        } else {
            v_trimmed.split('#').next().unwrap_or("").trim().to_string()
        };
        if !val.is_empty() {
            vars.insert(key.to_string(), val);
        }
    }
    true
}

fn load_env_map(explicit_env_file: Option<&Path>) -> Result<HashMap<String, String>, String> {
    let mut vars: HashMap<String, String> = env::vars().collect();
    if let Some(path) = explicit_env_file {
        if !parse_env_file_into(path, &mut vars) {
            return Err(format!("could not read --env-file {}", path.display()));
        }
        return Ok(vars);
    }
    if let Ok(home) = env::var("HOME") {
        let default_cfg = PathBuf::from(home)
            .join(".config")
            .join("tinyxyz")
            .join(".env");
        let _ = parse_env_file_into(&default_cfg, &mut vars);
    }
    let _ = parse_env_file_into(Path::new(".env"), &mut vars);
    Ok(vars)
}

impl ServerConfig {
    fn from_vars(vars: &HashMap<String, String>) -> Result<Self, String> {
        let get = |k: &str| {
            vars.get(k)
                .map(String::as_str)
                .filter(|v| !v.trim().is_empty())
                .map(ToString::to_string)
        };
        let client = TinyClient::new(
            get("TINY_ADDRESS"),
            get("TINY_API_KEY"),
            get("TINY_SECRET"),
            get("TINY_SIGNER_KEY"),
            get("TINY_WALLET"),
        )
        .map_err(|e| e.to_string())?;
        let raw_cap = get("TINY_MAX_ORDER_USD").unwrap_or_else(|| "2".to_string());
        let max_order_micro = dollars_to_micro(&raw_cap)
            .map_err(|_| format!("TINY_MAX_ORDER_USD must be a dollar amount, got {raw_cap:?}"))?;
        if max_order_micro == 0 {
            return Err("TINY_MAX_ORDER_USD must be above zero".to_string());
        }
        let allow_trading = get("TINY_ALLOW_TRADING").as_deref() == Some("1");
        let trading_on = allow_trading && client.can_sign();
        Ok(Self {
            client,
            trading_on,
            max_order_micro,
        })
    }
}

#[derive(Deserialize)]
struct RpcRequest {
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

fn balance_view(b: &BalanceFigures) -> Value {
    let avail = b.available.parse::<u128>().unwrap_or(0);
    let locked = b.locked.parse::<u128>().unwrap_or(0);
    let withdrawing = b.withdrawing.parse::<u128>().unwrap_or(0);
    let withdrawable = b.withdrawable.parse::<u128>().unwrap_or(0);
    let unverified = b.unverified.parse::<u128>().unwrap_or(0);
    json!({
        "total_usd": micro_to_dollars(avail + locked + withdrawing),
        "available_usd": micro_to_dollars(avail),
        "locked_usd": micro_to_dollars(locked),
        "withdrawing_usd": micro_to_dollars(withdrawing),
        "withdrawable_usd": micro_to_dollars(withdrawable),
        "unverified_usd": micro_to_dollars(unverified),
        "balance_seq": b.balance_seq,
    })
}

fn order_view(o: &OrderRow) -> Value {
    let amt = o.amount.parse::<u64>().unwrap_or(0);
    let rem = o.remaining.parse::<u64>().unwrap_or(0);
    let as_outcome = match o.side {
        Side::Buy => format!("buy YES at {}c", ppm_to_cents(o.price)),
        Side::Sell => format!(
            "buy NO at {}c (sell YES at {}c)",
            ppm_to_cents(complement_price(o.price)),
            ppm_to_cents(o.price)
        ),
    };
    json!({
        "order_id": o.order_id,
        "market_id": o.market_id,
        "side": o.side.as_str(),
        "as_outcome": as_outcome,
        "kind": o.kind.as_str(),
        "price_cents": ppm_to_cents(o.price),
        "shares": micro_to_shares(amt),
        "remaining_shares": micro_to_shares(rem),
        "filled_shares": micro_to_shares(amt.saturating_sub(rem)),
        "reduce_only": o.reduce_only,
        "deadline": o.deadline,
    })
}

fn card_view(c: &MarketCard) -> Value {
    json!({
        "market_id": c.market_id,
        "slug": c.market_slug,
        "state": c.state,
        "trading_mode": c.trading_mode,
        "tick_size_cents": c.tick_size.map(ppm_to_cents),
        "fee_rate_bps": c.fee_rate_bps,
        "fee_exponent": c.fee_exponent,
        "opened_at_ms": c.opened_at_ms,
        "closes_at_ms": c.closes_at_ms,
    })
}

fn catalog_view(m: &CatalogMarket) -> Value {
    json!({
        "id": m.id,
        "slug": m.slug,
        "title": m.title,
        "status": m.status,
        "market_id": m.onchain_market_id,
        "yes_label": m.yes_label,
        "no_label": m.no_label,
        "trading_start": m.planned_trading_start,
        "trading_end": m.planned_trading_end,
        "tags": m.tags,
        "payout_cents": m.payout.map(ppm_to_cents),
    })
}

fn book_view(book: &Book, depth: usize) -> Value {
    let bid = book.bids.first().map(|l| l.price);
    let ask = book.asks.first().map(|l| l.price);
    let spread = match (bid, ask) {
        (Some(b), Some(a)) if a >= b => Some(ppm_to_cents(a - b)),
        _ => None,
    };
    let map_lvls = |levels: &[tinyxyz::types::BookLevel]| -> Vec<Value> {
        levels
            .iter()
            .take(depth)
            .map(|l| {
                json!({
                    "price_cents": ppm_to_cents(l.price),
                    "shares": micro_to_shares(l.size.parse::<u64>().unwrap_or(0)),
                    "orders": l.orders,
                })
            })
            .collect()
    };
    json!({
        "market_id": book.market_id,
        "best_bid_cents": bid.map(ppm_to_cents),
        "best_ask_cents": ask.map(ppm_to_cents),
        "spread_cents": spread,
        "last_trade_cents": book.last_trade_price.map(ppm_to_cents),
        "bids": map_lvls(&book.bids),
        "asks": map_lvls(&book.asks),
        "note": "Prices are for YES. Best NO bid is 100 minus best YES ask.",
    })
}

fn tool_list(trading_on: bool) -> Value {
    let mut tools = vec![
        json!({"name":"venue_status","description":"Exchange mode, clock offset, credential state, and whether trading tools are enabled.","inputSchema":{"type":"object","properties":{}}}),
        json!({"name":"list_markets","description":"List catalog markets by status and tag.","inputSchema":{"type":"object","properties":{"status":{"type":"string"},"tag":{"type":"string"},"page_size":{"type":"integer"},"cursor":{"type":"string"}}}}),
        json!({"name":"search_markets","description":"Search catalog markets by keywords across up to 5 pages.","inputSchema":{"type":"object","properties":{"query":{"type":"string"},"status":{"type":"string"},"limit":{"type":"integer"}},"required":["query"]}}),
        json!({"name":"market_details","description":"Catalog entry, live card, and best prices by catalog id, slug, or 0x market_id.","inputSchema":{"type":"object","properties":{"market":{"type":"string"}},"required":["market"]}}),
        json!({"name":"order_book","description":"YES order book in cents and shares.","inputSchema":{"type":"object","properties":{"market_id":{"type":"string"},"depth":{"type":"integer"}},"required":["market_id"]}}),
        json!({"name":"tops","description":"Best bid, ask, mid, and last trade for up to 64 markets.","inputSchema":{"type":"object","properties":{"market_ids":{"type":"array","items":{"type":"string"}}},"required":["market_ids"]}}),
        json!({"name":"public_balance","description":"Any Tiny account total balance (no credentials needed).","inputSchema":{"type":"object","properties":{"account":{"type":"string"}},"required":["account"]}}),
        json!({"name":"balance","description":"Balance of your account or a sub-wallet.","inputSchema":{"type":"object","properties":{"account":{"type":"string"}}}}),
        json!({"name":"open_orders","description":"Open orders of your account or a sub-wallet.","inputSchema":{"type":"object","properties":{"account":{"type":"string"},"market_id":{"type":"string"}}}}),
        json!({"name":"snapshot","description":"Full account snapshot: orders, locks, uncleared fills, balance, and sub-wallets.","inputSchema":{"type":"object","properties":{"account":{"type":"string"}}}}),
        json!({"name":"wallet_tree","description":"Your account and all sub-wallets with combined total.","inputSchema":{"type":"object","properties":{}}}),
        json!({"name":"agents_overview","description":"For each sub-wallet (Tiny agent): balance, open orders, and locked collateral.","inputSchema":{"type":"object","properties":{}}}),
    ];
    if trading_on {
        tools.extend([
            json!({"name":"place_order","description":"Buy or sell YES/NO shares. Preview only unless confirm: true.","inputSchema":{"type":"object","properties":{"market_id":{"type":"string"},"outcome":{"type":"string","enum":["yes","no"]},"action":{"type":"string","enum":["buy","sell"]},"shares":{"type":"string"},"price_cents":{"type":"string"},"kind":{"type":"string","enum":["gtc","gtd","post_only","ioc","fok","market"]},"reduce_only":{"type":"boolean"},"confirm":{"type":"boolean"}},"required":["market_id","outcome","action","shares"]}}),
            json!({"name":"cancel_order","description":"Cancel one open order. Preview only unless confirm: true.","inputSchema":{"type":"object","properties":{"market_id":{"type":"string"},"order_id":{"type":"string"},"confirm":{"type":"boolean"}},"required":["market_id","order_id"]}}),
            json!({"name":"cancel_market","description":"Cancel open orders in one market. Preview only unless confirm: true.","inputSchema":{"type":"object","properties":{"market_id":{"type":"string"},"side":{"type":"string","enum":["buy","sell"]},"confirm":{"type":"boolean"}},"required":["market_id"]}}),
            json!({"name":"cancel_all","description":"Cancel all open orders on your account. Preview only unless confirm: true.","inputSchema":{"type":"object","properties":{"side":{"type":"string","enum":["buy","sell"]},"confirm":{"type":"boolean"}}}}),
        ]);
    }
    json!({ "tools": tools })
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn arg_stringish(args: &Value, key: &str) -> Option<String> {
    match args.get(key)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_side(s: &str) -> Result<Side, String> {
    match s {
        "buy" => Ok(Side::Buy),
        "sell" => Ok(Side::Sell),
        _ => Err(format!("invalid side: {s}")),
    }
}

fn parse_kind(s: &str) -> Result<Kind, String> {
    match s {
        "gtc" => Ok(Kind::Gtc),
        "gtd" => Ok(Kind::Gtd),
        "post_only" => Ok(Kind::PostOnly),
        "ioc" => Ok(Kind::Ioc),
        "fok" => Ok(Kind::Fok),
        "market" => Ok(Kind::Market),
        _ => Err(format!("invalid kind: {s}")),
    }
}

async fn call_tool(cfg: &ServerConfig, name: &str, args: &Value) -> Result<Value, String> {
    let client = &cfg.client;
    let own_or_sub = |acct: Option<&str>| -> Option<String> {
        let a = acct?.to_ascii_lowercase();
        if client.address().as_deref() == Some(a.as_str()) {
            None
        } else {
            Some(a)
        }
    };

    match name {
        "venue_status" => {
            let st = client.status().await.map_err(|e| e.to_string())?;
            let sync = client.sync_clock().await.map_err(|e| e.to_string())?;
            Ok(json!({
                "exchange_mode": st.body.mode,
                "clock_offset_ms": sync.offset_ms,
                "rtt_ms": sync.rtt_ms,
                "account_reads": client.can_read_account(),
                "can_sign_orders": client.can_sign(),
                "trading_tools": if cfg.trading_on { "on" } else { "off" },
                "max_order_usd": micro_to_dollars(u128::from(cfg.max_order_micro)),
            }))
        }
        "list_markets" => {
            let page = client
                .list_markets(&CatalogQuery {
                    status: Some(
                        arg_str(args, "status")
                            .unwrap_or("MARKET_STATUS_TRADING")
                            .to_string(),
                    ),
                    tag: arg_str(args, "tag").map(ToString::to_string),
                    page_size: Some(
                        args.get("page_size").and_then(Value::as_u64).unwrap_or(20) as u32
                    ),
                    cursor: arg_str(args, "cursor").map(ToString::to_string),
                    ..Default::default()
                })
                .await
                .map_err(|e| e.to_string())?;
            let markets: Vec<Value> = page.markets.iter().map(catalog_view).collect();
            Ok(json!({ "markets": markets, "next_cursor": page.next_cursor }))
        }
        "search_markets" => {
            let query = arg_str(args, "query").ok_or("query is required")?;
            let words: Vec<String> = query
                .split_whitespace()
                .map(str::to_ascii_lowercase)
                .collect();
            let status = arg_str(args, "status")
                .unwrap_or("MARKET_STATUS_TRADING")
                .to_string();
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
            let mut found = Vec::new();
            let mut cursor = None;
            let mut scanned = 0_usize;
            for _ in 0..5 {
                if found.len() >= limit {
                    break;
                }
                let page = client
                    .list_markets(&CatalogQuery {
                        status: Some(status.clone()),
                        page_size: Some(100),
                        cursor,
                        ..Default::default()
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                scanned += page.markets.len();
                for m in page.markets {
                    let hay = format!(
                        "{} {} {}",
                        m.title.as_deref().unwrap_or(""),
                        m.slug.as_deref().unwrap_or(""),
                        m.tags.as_deref().unwrap_or(&[]).join(" ")
                    )
                    .to_ascii_lowercase();
                    if words.iter().all(|w| hay.contains(w)) {
                        found.push(catalog_view(&m));
                        if found.len() >= limit {
                            break;
                        }
                    }
                }
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            Ok(json!({ "matches": found, "scanned": scanned }))
        }
        "market_details" => {
            let m = arg_str(args, "market").ok_or("market is required")?.trim();
            let (catalog, market_id) = if m.bytes().all(|b| b.is_ascii_digit()) {
                let id: u64 = m.parse().map_err(|_| "invalid market id")?;
                let c = client.get_market(id).await.map_err(|e| e.to_string())?;
                let mid = c.onchain_market_id.clone();
                (Some(c), mid)
            } else if m.len() == 66 && m.starts_with("0x") {
                let lower = m.to_ascii_lowercase();
                let c = client
                    .find_market_by_market_id(&lower)
                    .await
                    .map_err(|e| e.to_string())?;
                (c, Some(lower))
            } else {
                let c = client
                    .get_market_by_slug(m)
                    .await
                    .map_err(|e| e.to_string())?;
                let mid = c.onchain_market_id.clone();
                (Some(c), mid)
            };
            let Some(mid) = market_id else {
                return Ok(json!({
                    "catalog": catalog.as_ref().map(catalog_view),
                    "live": null,
                    "note": "Market has no onchain market_id yet.",
                }));
            };
            let card = client.market_card(&mid).await.map_err(|e| e.to_string())?;
            let tops = client.tops(&[mid]).await.map_err(|e| e.to_string())?;
            let top = tops.data.first().map(|t| {
                json!({
                    "best_bid_cents": t.best_bid.map(ppm_to_cents),
                    "best_ask_cents": t.best_ask.map(ppm_to_cents),
                    "last_trade_cents": t.last_trade_price.map(ppm_to_cents),
                })
            });
            Ok(json!({
                "catalog": catalog.as_ref().map(catalog_view),
                "live": card_view(&card),
                "top": top,
            }))
        }
        "order_book" => {
            let mid = arg_str(args, "market_id").ok_or("market_id is required")?;
            let depth = args.get("depth").and_then(Value::as_u64).unwrap_or(10) as usize;
            let book = client.book(mid).await.map_err(|e| e.to_string())?;
            Ok(book_view(&book, depth))
        }
        "tops" => {
            let ids: Vec<String> = args
                .get("market_ids")
                .and_then(Value::as_array)
                .ok_or("market_ids array is required")?
                .iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect();
            let page = client.tops(&ids).await.map_err(|e| e.to_string())?;
            let tops: Vec<Value> = page
                .data
                .iter()
                .map(|t| {
                    json!({
                        "market_id": t.market_id,
                        "best_bid_cents": t.best_bid.map(ppm_to_cents),
                        "best_ask_cents": t.best_ask.map(ppm_to_cents),
                        "mid_cents": t.mid.map(ppm_to_cents),
                        "last_trade_cents": t.last_trade_price.map(ppm_to_cents),
                    })
                })
                .collect();
            Ok(json!({ "tops": tops, "unproven": page.unproven }))
        }
        "public_balance" => {
            let acct = arg_str(args, "account").ok_or("account is required")?;
            let pb = client
                .public_balance(acct)
                .await
                .map_err(|e| e.to_string())?;
            let total = pb.balance.parse::<u128>().unwrap_or(0);
            Ok(json!({ "account": pb.account, "total_usd": micro_to_dollars(total) }))
        }
        "balance" => {
            let sub = own_or_sub(arg_str(args, "account"));
            let b = client
                .balance(sub.as_deref())
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "account": sub.or_else(|| client.address()),
                "balance": balance_view(&b.figures),
            }))
        }
        "open_orders" => {
            let sub = own_or_sub(arg_str(args, "account"));
            let rows = client
                .all_open_orders(sub.as_deref(), arg_str(args, "market_id"))
                .await
                .map_err(|e| e.to_string())?;
            let orders: Vec<Value> = rows.iter().map(order_view).collect();
            Ok(json!({ "count": orders.len(), "orders": orders }))
        }
        "snapshot" => {
            let sub = own_or_sub(arg_str(args, "account"));
            let s = client
                .snapshot(sub.as_deref())
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "account": s.account,
                "parent": s.parent,
                "balance": s.balance.as_ref().map(balance_view),
                "orders": s.orders.iter().map(order_view).collect::<Vec<_>>(),
                "locked_by_market": s.locks.iter().map(|l| json!({"market_id": l.market_id, "locked_usd": micro_to_dollars(l.required.parse::<u128>().unwrap_or(0))})).collect::<Vec<_>>(),
                "sub_wallets": s.sub_wallets.iter().map(|w| json!({"sub_account": w.sub_account, "wallet": w.wallet, "balance": balance_view(&w.figures)})).collect::<Vec<_>>(),
                "anchor": { "incarnation": s.incarnation, "event_seq": s.event_seq },
            }))
        }
        "wallet_tree" => {
            let own = client.balance(None).await.map_err(|e| e.to_string())?;
            let tree = client.sub_wallets(None).await.map_err(|e| e.to_string())?;
            let sum_fig = |f: &BalanceFigures| -> u128 {
                f.available.parse::<u128>().unwrap_or(0)
                    + f.locked.parse::<u128>().unwrap_or(0)
                    + f.withdrawing.parse::<u128>().unwrap_or(0)
            };
            let mut combined = sum_fig(&own.figures);
            let subs: Vec<Value> = tree
                .sub_wallets
                .iter()
                .map(|w| {
                    combined += sum_fig(&w.figures);
                    json!({
                        "sub_account": w.sub_account,
                        "wallet": w.wallet,
                        "balance": balance_view(&w.figures),
                    })
                })
                .collect();
            Ok(json!({
                "account": { "address": client.address(), "balance": balance_view(&own.figures) },
                "sub_wallets": subs,
                "combined_total_usd": micro_to_dollars(combined),
            }))
        }
        "agents_overview" => {
            let tree = client.sub_wallets(None).await.map_err(|e| e.to_string())?;
            let mut agents = Vec::with_capacity(tree.sub_wallets.len());
            for w in &tree.sub_wallets {
                let s = client
                    .snapshot(Some(&w.sub_account))
                    .await
                    .map_err(|e| e.to_string())?;
                agents.push(json!({
                    "sub_account": w.sub_account,
                    "wallet": w.wallet,
                    "balance": s.balance.as_ref().map(balance_view).unwrap_or_else(|| balance_view(&w.figures)),
                    "open_orders": s.orders.iter().map(order_view).collect::<Vec<_>>(),
                    "locked_by_market": s.locks.iter().map(|l| json!({"market_id": l.market_id, "locked_usd": micro_to_dollars(l.required.parse::<u128>().unwrap_or(0))})).collect::<Vec<_>>(),
                }));
            }
            Ok(json!({ "agents": agents }))
        }
        "place_order" if cfg.trading_on => {
            let market_id = arg_str(args, "market_id")
                .ok_or("market_id is required")?
                .to_ascii_lowercase();
            let outcome = match arg_str(args, "outcome").ok_or("outcome is required")? {
                "yes" => Outcome::Yes,
                "no" => Outcome::No,
                other => return Err(format!("invalid outcome: {other}")),
            };
            let action = parse_side(arg_str(args, "action").ok_or("action is required")?)?;
            let shares_s = arg_stringish(args, "shares").ok_or("shares is required")?;
            let amount = shares_to_micro(&shares_s)?;
            let kind = parse_kind(arg_str(args, "kind").unwrap_or("gtc"))?;
            let reduce_only = args
                .get("reduce_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let confirm = args
                .get("confirm")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let outcome_price = if kind == Kind::Market {
                match action {
                    Side::Buy => 999_000,
                    Side::Sell => 1_000,
                }
            } else {
                let p_str = arg_stringish(args, "price_cents")
                    .ok_or("price_cents is required unless kind is market")?;
                cents_to_ppm(&p_str)?
            };
            let (yes_side, yes_price) = yes_order_from_outcome(outcome, action, outcome_price);
            let card = client
                .market_card(&market_id)
                .await
                .map_err(|e| e.to_string())?;

            let mut problems = Vec::new();
            if card.state != "open" {
                problems.push(format!("market is {}, not open", card.state));
            }
            if kind != Kind::Market
                && let Some(p) = price_problem(yes_price, card.tick_size)
            {
                problems.push(p);
            }
            if let Some(sz) = minimum_size_problem(kind, yes_side, amount, yes_price) {
                problems.push(sz);
            }
            let cost = estimate_order_cost(
                FeeTerms {
                    fee_rate_bps: card.fee_rate_bps,
                    fee_exponent: card.fee_exponent,
                },
                yes_side,
                yes_price,
                amount,
            )?;
            if cost.max_total > cfg.max_order_micro {
                problems.push(format!(
                    "stake plus fee reserve ${} exceeds TINY_MAX_ORDER_USD (${})",
                    micro_to_dollars(u128::from(cost.max_total)),
                    micro_to_dollars(u128::from(cfg.max_order_micro))
                ));
            }

            let preview = json!({
                "market_id": market_id,
                "sent_as": {
                    "side": yes_side.as_str(),
                    "yes_price_cents": ppm_to_cents(yes_price),
                    "shares": micro_to_shares(amount),
                    "kind": kind.as_str(),
                    "reduce_only": reduce_only,
                },
                "cost": {
                    "stake_usd": micro_to_dollars(u128::from(cost.stake)),
                    "fee_reserve_usd": micro_to_dollars(u128::from(cost.fee_reserve)),
                    "taker_fee_at_limit_usd": micro_to_dollars(u128::from(cost.taker_fee_at_limit)),
                    "max_total_usd": micro_to_dollars(u128::from(cost.max_total)),
                    "note": "Makers pay no fee.",
                },
                "problems": problems,
            });
            if !problems.is_empty() {
                return Err(preview.to_string());
            }
            if !confirm {
                return Ok(json!({
                    "placed": false,
                    "preview": true,
                    "details": preview,
                    "next": "Show preview to user, then call again with confirm: true.",
                }));
            }
            let res = client
                .place_order(&OrderInput {
                    market_id,
                    side: yes_side,
                    price: if kind == Kind::Market {
                        None
                    } else {
                        Some(yes_price)
                    },
                    amount,
                    kind,
                    reduce_only,
                    deadline: None,
                    tick_size: card.tick_size,
                })
                .await
                .map_err(|e| e.to_string())?;
            match res {
                PlaceResult::Submitted {
                    order_id,
                    balance_seq,
                    salt,
                } => Ok(json!({
                    "placed": true,
                    "order_id": order_id,
                    "balance_seq": balance_seq,
                    "salt": salt.to_string(),
                    "details": preview,
                })),
                PlaceResult::AcceptedEarlier { salt } => Ok(json!({
                    "placed": true,
                    "salt": salt.to_string(),
                    "note": "Accepted on earlier send; check open_orders.",
                    "details": preview,
                })),
            }
        }
        "cancel_order" if cfg.trading_on => {
            let market_id = arg_str(args, "market_id")
                .ok_or("market_id is required")?
                .to_ascii_lowercase();
            let order_id_str = arg_stringish(args, "order_id").ok_or("order_id is required")?;
            let order_id: u64 = order_id_str
                .parse()
                .map_err(|_| "order_id must be a positive integer")?;
            if !args
                .get("confirm")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                let open = client
                    .all_open_orders(None, Some(&market_id))
                    .await
                    .map_err(|e| e.to_string())?;
                let matched: Vec<Value> = open
                    .iter()
                    .filter(|o| o.order_id == order_id_str)
                    .map(order_view)
                    .collect();
                return Ok(json!({ "canceled": false, "preview": true, "would_cancel": matched }));
            }
            let f = client
                .cancel_order(&market_id, order_id)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "canceled": true, "swept": f.body.swept }))
        }
        "cancel_market" if cfg.trading_on => {
            let market_id = arg_str(args, "market_id")
                .ok_or("market_id is required")?
                .to_ascii_lowercase();
            let side = arg_str(args, "side").map(parse_side).transpose()?;
            if !args
                .get("confirm")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                let open = client
                    .all_open_orders(None, Some(&market_id))
                    .await
                    .map_err(|e| e.to_string())?;
                let matched: Vec<Value> = open
                    .iter()
                    .filter(|o| side.is_none_or(|s| o.side == s))
                    .map(order_view)
                    .collect();
                return Ok(json!({ "canceled": false, "preview": true, "would_cancel": matched }));
            }
            let f = client
                .cancel_market(&market_id, side)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "canceled": true, "swept": f.body.swept }))
        }
        "cancel_all" if cfg.trading_on => {
            let side = arg_str(args, "side").map(parse_side).transpose()?;
            if !args
                .get("confirm")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                let open = client
                    .all_open_orders(None, None)
                    .await
                    .map_err(|e| e.to_string())?;
                let matched: Vec<Value> = open
                    .iter()
                    .filter(|o| side.is_none_or(|s| o.side == s))
                    .map(order_view)
                    .collect();
                return Ok(json!({ "canceled": false, "preview": true, "would_cancel": matched }));
            }
            let f = client.cancel_all(side).await.map_err(|e| e.to_string())?;
            Ok(json!({ "canceled": true, "swept": f.body.swept }))
        }
        _ => Err(format!("unknown or disabled tool: {name}")),
    }
}

async fn handle_request(cfg: &ServerConfig, req: RpcRequest) -> Option<Value> {
    let id = req.id?;
    let response = match req.method.as_str() {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION },
            }
        }),
        "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "tools/list" => json!({ "jsonrpc": "2.0", "id": id, "result": tool_list(cfg.trading_on) }),
        "tools/call" => {
            let name = req.params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = req.params.get("arguments").unwrap_or(&Value::Null);
            match call_tool(cfg, name, args).await {
                Ok(val) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": serde_json::to_string_pretty(&val).unwrap_or_default() }]
                    }
                }),
                Err(err) => {
                    let scrubbed = redact(&err, cfg.client.secrets());
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": scrubbed }]
                        }
                    })
                }
            }
        }
        other => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("method not found: {other}") }
        }),
    };
    Some(response)
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut env_file: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                eprintln!(
                    "{SERVER_NAME} {SERVER_VERSION} — Unofficial lock-free MCP server for Tiny\n\
                     \nUSAGE:\n\
                     \x20 tinyxyz-mcp [--env-file <path>]\n\
                     \nCREDENTIALS PRECEDENCE (never put plaintext secrets in mcp.json):\n\
                     \x20 1. Process environment (e.g. 1Password/Doppler or client `${{env:...}}`)\n\
                     \x20 2. --env-file <path>\n\
                     \x20 3. ~/.config/tinyxyz/.env (recommended: chmod 600)\n\
                     \x20 4. ./.env"
                );
                return;
            }
            "-V" | "--version" => {
                eprintln!("{SERVER_NAME} {SERVER_VERSION}");
                return;
            }
            "--env-file" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    eprintln!("--env-file requires a path");
                    std::process::exit(1);
                };
                env_file = Some(expand_tilde(p));
            }
            other => {
                eprintln!("unknown argument: {other} (run with --help)");
                std::process::exit(1);
            }
        }
        i += 1;
    }

    let vars = match load_env_map(env_file.as_deref()) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{SERVER_NAME} failed to load env: {e}");
            std::process::exit(1);
        }
    };
    let cfg = match ServerConfig::from_vars(&vars) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{SERVER_NAME} failed to start: {e}");
            std::process::exit(1);
        }
    };
    eprintln!(
        "{SERVER_NAME} ready (unofficial). Account reads: {}. Trading tools: {}.",
        if cfg.client.can_read_account() {
            "on"
        } else {
            "off"
        },
        if cfg.trading_on { "on" } else { "off" }
    );

    let stdin = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    let mut lines = stdin.lines();

    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<RpcRequest>(trimmed) else {
            continue;
        };
        if let Some(resp) = handle_request(&cfg, req).await {
            let serialized = format!("{resp}\n");
            if stdout.write_all(serialized.as_bytes()).await.is_err()
                || stdout.flush().await.is_err()
            {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mcp_initialize_and_tool_list_gate_writes() {
        let client = TinyClient::new(None, None, None, None, None).unwrap();
        let cfg = ServerConfig {
            client,
            trading_on: false,
            max_order_micro: 2_000_000,
        };
        let init = handle_request(
            &cfg,
            RpcRequest {
                id: Some(json!(1)),
                method: "initialize".to_string(),
                params: json!({}),
            },
        )
        .await
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], SERVER_NAME);

        let list = handle_request(
            &cfg,
            RpcRequest {
                id: Some(json!(2)),
                method: "tools/list".to_string(),
                params: json!({}),
            },
        )
        .await
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 12);
        assert!(tools.iter().all(|t| t["name"] != "place_order"));
    }

    #[test]
    fn env_file_does_not_override_process_env_and_strips_inline_comments() {
        let mut vars = HashMap::from([("TINY_MAX_ORDER_USD".to_string(), "5".to_string())]);
        let tmp = env::temp_dir().join("tinyxyz-mcp-env-test.env");
        fs::write(
            &tmp,
            "TINY_MAX_ORDER_USD=2 # should not override\nTINY_ALLOW_TRADING=0 # inline comment\n",
        )
        .unwrap();
        assert!(parse_env_file_into(&tmp, &mut vars));
        let _ = fs::remove_file(&tmp);
        assert_eq!(
            vars.get("TINY_MAX_ORDER_USD").map(String::as_str),
            Some("5")
        );
        assert_eq!(
            vars.get("TINY_ALLOW_TRADING").map(String::as_str),
            Some("0")
        );
    }
}
