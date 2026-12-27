//! Lock-free async REST client for Tiny's four API hosts.
//!
//! Uses `AtomicI64` / `AtomicBool` for venue clock offset and `SaltCounter` (`AtomicU64`)
//! for monotonic salts — zero `Mutex`.

use alloy_primitives::{Address, B256};
use alloy_signer::Signer;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue, USER_AGENT};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashSet;
use std::env;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::bodies::{
    OrderBodyFields, cancel_all_body, cancel_market_body, cancel_order_body, cancel_orders_body,
    heartbeat_body, new_order_body, order_batch_body, set_heartbeat_window_body,
};
use crate::cred::{ApiCredentials, cred_header, is_hex_address, is_hex_market_id};
use crate::errors::{ApiError, Host, OutcomeUnknownError, TinyError, redact};
use crate::fees::minimum_size_problem;
use crate::market_stream::MARKET_WS_URL;
use crate::salt::SaltCounter;
use crate::signing::{
    CHAIN_ID, CancelTerms, OrderTerms, SigningIdentity, sign_cancel_async, sign_order_async,
    signer_from_private_key,
};
use crate::snapshot::{ParsedSnapshot, parse_snapshot};
use crate::types::{
    ApiKeysBody, BalancePage, Book, BooksPage, CancelAcceptedBody, CatalogMarket, CatalogQuery,
    Frame, HeartbeatOkBody, ListMarketsResponse, MarketCard, MarketsPage, OrderBatchResultBody,
    OrderRow, OrderSubmittedBody, OrdersPage, PublicBalance, SingleMarketResponse, SubWalletsPage,
    TopPage, VenueStatusBody, VenueTimeBody,
};
use crate::units::{Kind, Side, amount_problem, price_problem};
use crate::user_stream::USER_WS_URL;

pub const TRADE_URL: &str = "https://trade.tiny.xyz";
pub const ACCOUNT_URL: &str = "https://account.tiny.xyz";
pub const FEED_URL: &str = "https://feed.tiny.xyz";
pub const CATALOG_URL: &str = "https://api.tiny.xyz";

/// Configurable Tiny API endpoints and EIP-712 chain ID (defaults to production).
///
/// Override for staging/testnet hosts, regional proxies, or local `httpmock` tests.
#[derive(Debug, Clone)]
pub struct EndpointConfig {
    pub trade_url: String,
    pub account_url: String,
    pub feed_url: String,
    pub catalog_url: String,
    pub market_ws_url: String,
    pub user_ws_url: String,
    pub chain_id: u64,
}

impl Default for EndpointConfig {
    fn default() -> Self {
        Self::production()
    }
}

impl EndpointConfig {
    pub fn production() -> Self {
        Self {
            trade_url: TRADE_URL.to_string(),
            account_url: ACCOUNT_URL.to_string(),
            feed_url: FEED_URL.to_string(),
            catalog_url: CATALOG_URL.to_string(),
            market_ws_url: MARKET_WS_URL.to_string(),
            user_ws_url: USER_WS_URL.to_string(),
            chain_id: CHAIN_ID,
        }
    }

    pub fn with_trade_url(mut self, url: impl Into<String>) -> Self {
        self.trade_url = url.into();
        self
    }

    pub fn with_account_url(mut self, url: impl Into<String>) -> Self {
        self.account_url = url.into();
        self
    }

    pub fn with_feed_url(mut self, url: impl Into<String>) -> Self {
        self.feed_url = url.into();
        self
    }

    pub fn with_catalog_url(mut self, url: impl Into<String>) -> Self {
        self.catalog_url = url.into();
        self
    }

    pub fn with_market_ws_url(mut self, url: impl Into<String>) -> Self {
        self.market_ws_url = url.into();
        self
    }

    pub fn with_user_ws_url(mut self, url: impl Into<String>) -> Self {
        self.user_ws_url = url.into();
        self
    }

    pub fn with_chain_id(mut self, chain_id: u64) -> Self {
        self.chain_id = chain_id;
        self
    }
}

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_MAX_RETRIES: u32 = 4;
const DEFAULT_MAX_AUTO_WAIT_MS: u64 = 5_000;

#[derive(Debug, Clone)]
pub struct OrderInput {
    pub market_id: String,
    pub side: Side,
    pub price: Option<u32>,
    pub amount: u64,
    pub kind: Kind,
    pub reduce_only: bool,
    pub deadline: Option<u64>,
    pub tick_size: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct PreparedOrder {
    pub terms: OrderTerms,
    pub body: String,
    pub salt: u64,
}

#[derive(Debug, Clone)]
pub enum PlaceResult {
    Submitted {
        order_id: String,
        balance_seq: String,
        salt: u64,
    },
    AcceptedEarlier {
        salt: u64,
    },
}

#[derive(Debug, Clone)]
pub struct ClockSync {
    pub offset_ms: i64,
    pub rtt_ms: i64,
}

pub struct TinyClient {
    http: reqwest::Client,
    endpoints: EndpointConfig,
    credentials: Option<ApiCredentials>,
    signer: Option<Arc<dyn Signer + Send + Sync>>,
    wallet: Option<Address>,
    clock_offset_ms: AtomicI64,
    clock_synced: AtomicBool,
    salts: SaltCounter,
    secrets: Vec<String>,
}

impl TinyClient {
    /// Builds a client from standard `TINY_*` environment variables against production hosts.
    pub fn from_env() -> Result<Arc<Self>, TinyError> {
        let get = |k: &str| env::var(k).ok().filter(|v| !v.trim().is_empty());
        Self::new(
            get("TINY_ADDRESS"),
            get("TINY_API_KEY"),
            get("TINY_SECRET"),
            get("TINY_SIGNER_KEY"),
            get("TINY_WALLET"),
        )
    }

    pub fn new(
        address: Option<String>,
        api_key: Option<String>,
        secret: Option<String>,
        signer_key: Option<String>,
        wallet_str: Option<String>,
    ) -> Result<Arc<Self>, TinyError> {
        let signer: Option<Arc<dyn Signer + Send + Sync>> = match signer_key.as_deref() {
            Some(key) => Some(Arc::new(signer_from_private_key(key)?)),
            None => None,
        };
        let mut extra_secrets = Vec::new();
        if let Some(sk) = signer_key {
            extra_secrets.push(sk);
        }
        Self::with_options(
            EndpointConfig::production(),
            address,
            api_key,
            secret,
            signer,
            wallet_str,
            extra_secrets,
        )
    }

    /// Builds a client with custom [`EndpointConfig`] and any `alloy_signer::Signer`
    /// (supports local keys, AWS/GCP KMS, Ledger/Trezor, or MPC signers).
    pub fn with_options(
        endpoints: EndpointConfig,
        address: Option<String>,
        api_key: Option<String>,
        secret: Option<String>,
        signer: Option<Arc<dyn Signer + Send + Sync>>,
        wallet_str: Option<String>,
        mut secrets: Vec<String>,
    ) -> Result<Arc<Self>, TinyError> {
        if let Some(s) = &secret {
            secrets.push(s.clone());
        }
        if let Some(k) = &api_key {
            secrets.push(k.clone());
        }

        let credentials = match (address, api_key, secret) {
            (Some(address), Some(api_key), Some(secret)) => {
                let c = ApiCredentials {
                    address,
                    api_key,
                    secret,
                };
                c.validate()
                    .map_err(|e| TinyError::Config(redact(&e, &secrets)))?;
                Some(c)
            }
            _ => None,
        };

        let wallet = match wallet_str {
            Some(ref w) => {
                if !is_hex_address(w) {
                    return Err(TinyError::Config(
                        "TINY_WALLET must be 0x and 40 hex digits".to_string(),
                    ));
                }
                Some(
                    Address::from_str(w)
                        .map_err(|e| TinyError::Config(format!("invalid TINY_WALLET: {e}")))?,
                )
            }
            None => None,
        };

        if let (Some(s), Some(c)) = (&signer, &credentials)
            && format!("{:#x}", s.address()) != c.address_lower()
        {
            return Err(TinyError::Config(
                "TINY_SIGNER_KEY address does not match TINY_ADDRESS".to_string(),
            ));
        }

        let mut default_headers = HeaderMap::new();
        default_headers.insert(
            USER_AGENT,
            HeaderValue::from_static("tinyxyz-rs (unofficial)"),
        );
        default_headers.insert(ACCEPT, HeaderValue::from_static("application/json"));

        let http = reqwest::Client::builder()
            .default_headers(default_headers)
            .timeout(DEFAULT_TIMEOUT)
            .pool_idle_timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| TinyError::Network(format!("http client init failed: {e}")))?;

        Ok(Arc::new(Self {
            http,
            endpoints,
            credentials,
            signer,
            wallet,
            clock_offset_ms: AtomicI64::new(0),
            clock_synced: AtomicBool::new(false),
            salts: SaltCounter::new(),
            secrets,
        }))
    }

    pub fn endpoints(&self) -> &EndpointConfig {
        &self.endpoints
    }

    pub fn address(&self) -> Option<String> {
        self.credentials.as_ref().map(ApiCredentials::address_lower)
    }

    pub fn credentials(&self) -> Option<&ApiCredentials> {
        self.credentials.as_ref()
    }

    pub fn can_read_account(&self) -> bool {
        self.credentials.is_some()
    }

    pub fn can_sign(&self) -> bool {
        self.credentials.is_some() && self.signer.is_some() && self.wallet.is_some()
    }

    pub fn secrets(&self) -> &[String] {
        &self.secrets
    }

    fn local_now_ms() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    pub fn now_ms(&self) -> u64 {
        let raw = Self::local_now_ms() + self.clock_offset_ms.load(Ordering::Acquire);
        raw.max(0) as u64
    }

    pub fn now_seconds(&self) -> u64 {
        self.now_ms() / 1_000
    }

    pub async fn sync_clock(&self) -> Result<ClockSync, TinyError> {
        let before = Self::local_now_ms();
        let frame = self.time().await?;
        let after = Self::local_now_ms();
        let venue: i64 = frame
            .body
            .unix_ms
            .parse()
            .map_err(|_| TinyError::Protocol("venue unix_ms is not an integer".to_string()))?;
        let offset_ms = venue - (before + after) / 2;
        self.clock_offset_ms.store(offset_ms, Ordering::Release);
        self.clock_synced.store(true, Ordering::Release);
        Ok(ClockSync {
            offset_ms,
            rtt_ms: after - before,
        })
    }

    fn base_url(&self, host: Host) -> &str {
        match host {
            Host::Trade => &self.endpoints.trade_url,
            Host::Account => &self.endpoints.account_url,
            Host::Feed => &self.endpoints.feed_url,
            Host::Catalog => &self.endpoints.catalog_url,
        }
    }

    fn require_creds(&self) -> Result<&ApiCredentials, TinyError> {
        self.credentials.as_ref().ok_or_else(|| {
            TinyError::Config("this call needs TINY_ADDRESS, TINY_API_KEY and TINY_SECRET".into())
        })
    }

    fn require_signing(&self) -> Result<(&(dyn Signer + Send + Sync), SigningIdentity), TinyError> {
        let creds = self.require_creds()?;
        let signer = self
            .signer
            .as_deref()
            .ok_or_else(|| TinyError::Config("trading requires TINY_SIGNER_KEY".into()))?;
        let wallet = self
            .wallet
            .ok_or_else(|| TinyError::Config("trading requires TINY_WALLET".into()))?;
        let account = Address::from_str(&creds.address_lower())
            .map_err(|e| TinyError::Config(format!("invalid TINY_ADDRESS: {e}")))?;
        Ok((signer, SigningIdentity { account, wallet }))
    }

    fn backoff_ms(attempt: u32) -> u64 {
        let base = 500_u64.saturating_mul(1_u64 << attempt.min(4));
        base.min(8_000)
    }

    fn retry_after_header(res: &reqwest::Response) -> Option<u64> {
        res.headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| (v * 1000.0).ceil() as u64)
    }

    async fn send_raw(
        &self,
        host: Host,
        method: reqwest::Method,
        path: &str,
        body: Option<&str>,
        signed: bool,
    ) -> Result<reqwest::Response, TinyError> {
        let url = format!("{}{path}", self.base_url(host));
        let mut req = self.http.request(method.clone(), &url);
        if let Some(b) = body {
            req = req
                .header(CONTENT_TYPE, "application/json")
                .body(b.to_string());
        }
        if signed {
            let creds = self.require_creds()?;
            let hdr = cred_header(
                creds,
                self.now_seconds(),
                method.as_str(),
                path,
                body.unwrap_or(""),
            )
            .map_err(TinyError::Signing)?;
            req = req.header("X-Tiny-Cred", hdr);
        }
        req.send().await.map_err(|e| {
            let clean_path = path.split('?').next().unwrap_or(path);
            TinyError::Network(redact(
                &format!("{} {}{clean_path}: {e}", method.as_str(), host.as_str()),
                &self.secrets,
            ))
        })
    }

    async fn get_text(&self, host: Host, path: &str, signed: bool) -> Result<String, TinyError> {
        let mut last_err: Option<TinyError> = None;
        for attempt in 0..=DEFAULT_MAX_RETRIES {
            let res = match self
                .send_raw(host, reqwest::Method::GET, path, None, signed)
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(e);
                    if attempt == DEFAULT_MAX_RETRIES {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(Self::backoff_ms(attempt))).await;
                    continue;
                }
            };
            let status = res.status().as_u16();
            let retry_hdr = Self::retry_after_header(&res);
            let text = res
                .text()
                .await
                .map_err(|e| TinyError::Network(format!("read body failed: {e}")))?;
            if (200..300).contains(&status) {
                return Ok(text);
            }
            let err = TinyError::from_http(host, "GET", path, status, retry_hdr, &text);
            let retryable = status == 429
                || status == 503
                || (host == Host::Catalog && (status == 500 || status == 504));
            if !retryable || attempt == DEFAULT_MAX_RETRIES {
                return Err(err);
            }
            let wait_ms = err
                .retry_after_ms()
                .unwrap_or_else(|| Self::backoff_ms(attempt));
            if wait_ms > DEFAULT_MAX_AUTO_WAIT_MS {
                return Err(err);
            }
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
        }
        Err(last_err.unwrap_or_else(|| TinyError::Network("GET failed".to_string())))
    }

    async fn get_json<T: DeserializeOwned>(
        &self,
        host: Host,
        path: &str,
        signed: bool,
    ) -> Result<T, TinyError> {
        let text = self.get_text(host, path, signed).await?;
        serde_json::from_str(&text).map_err(|e| {
            let clean_path = path.split('?').next().unwrap_or(path);
            TinyError::Protocol(format!(
                "GET {}{clean_path}: invalid JSON ({e})",
                host.as_str()
            ))
        })
    }

    async fn post_trade(
        &self,
        path: &str,
        body: &str,
        is_batch: bool,
    ) -> Result<(u16, String, bool), TinyError> {
        let mut uncertain = false;
        let mut resynced_clock = false;
        let mut last_status: Option<u16> = None;
        let mut last_detail = "no answer".to_string();
        let mut last_err: Option<TinyError> = None;

        for attempt in 0..=DEFAULT_MAX_RETRIES {
            let res = match self
                .send_raw(Host::Trade, reqwest::Method::POST, path, Some(body), true)
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    uncertain = true;
                    last_status = None;
                    last_detail = e.to_string();
                    if attempt == DEFAULT_MAX_RETRIES {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(Self::backoff_ms(attempt))).await;
                    continue;
                }
            };
            let status = res.status().as_u16();
            last_status = Some(status);
            let retry_hdr = Self::retry_after_header(&res);
            let text = res
                .text()
                .await
                .map_err(|e| TinyError::Network(format!("read body failed: {e}")))?;
            if status == 200 || status == 202 {
                return Ok((status, text, uncertain));
            }
            if status == 422
                && serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|v| {
                        v.get("type")
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                    })
                    .as_deref()
                    == Some("order_batch_result")
            {
                return Ok((status, text, uncertain));
            }
            let err = TinyError::from_http(Host::Trade, "POST", path, status, retry_hdr, &text);
            if status == 401 && err.api_reason() == Some("stale_timestamp") && !resynced_clock {
                resynced_clock = true;
                self.sync_clock().await?;
                continue;
            }
            if status == 429 {
                let wait_ms = err
                    .retry_after_ms()
                    .unwrap_or_else(|| Self::backoff_ms(attempt));
                if attempt == DEFAULT_MAX_RETRIES || wait_ms > DEFAULT_MAX_AUTO_WAIT_MS {
                    return Err(err.with_uncertain(uncertain));
                }
                last_detail = "rate_limited".to_string();
                last_err = Some(err);
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
            if status >= 500 {
                if status != 503 || is_batch {
                    uncertain = true;
                }
                last_detail = status.to_string();
                if attempt == DEFAULT_MAX_RETRIES {
                    last_err = Some(err);
                    break;
                }
                let wait_ms = err
                    .retry_after_ms()
                    .unwrap_or(0)
                    .max(Self::backoff_ms(attempt));
                last_err = Some(err);
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
            return Err(err.with_uncertain(uncertain));
        }

        if uncertain {
            return Err(TinyError::OutcomeUnknown(Box::new(OutcomeUnknownError {
                path: path.to_string(),
                sent_body: body.to_string(),
                status: last_status,
                detail: last_detail,
            })));
        }
        Err(last_err.unwrap_or(TinyError::Network(last_detail)))
    }

    // ---------------------------------------------------------------- public venue & catalog

    pub async fn status(&self) -> Result<Frame<VenueStatusBody>, TinyError> {
        self.get_json(Host::Trade, "/v1/status", false).await
    }

    pub async fn time(&self) -> Result<Frame<VenueTimeBody>, TinyError> {
        self.get_json(Host::Trade, "/v1/time", false).await
    }

    pub async fn list_markets(&self, q: &CatalogQuery) -> Result<ListMarketsResponse, TinyError> {
        let mut params = Vec::new();
        if let Some(s) = &q.status {
            params.push(format!("status={}", urlencoding::encode(s)));
        }
        if let Some(t) = &q.tag {
            params.push(format!("tags={}", urlencoding::encode(t)));
        }
        if let Some(id) = &q.onchain_market_id {
            params.push(format!("onchainMarketId={}", urlencoding::encode(id)));
        }
        if q.include_archived {
            params.push("includeArchived=true".to_string());
        }
        if let Some(ps) = q.page_size {
            params.push(format!("pageSize={ps}"));
        }
        if let Some(c) = &q.cursor {
            params.push(format!("cursor={}", urlencoding::encode(c)));
        }
        let qs = if params.is_empty() {
            String::new()
        } else {
            format!("?{}", params.join("&"))
        };
        self.get_json(Host::Catalog, &format!("/v1/silkroad/markets{qs}"), false)
            .await
    }

    pub async fn get_market(&self, id: u64) -> Result<CatalogMarket, TinyError> {
        let res: SingleMarketResponse = self
            .get_json(Host::Catalog, &format!("/v1/silkroad/markets/{id}"), false)
            .await?;
        Ok(res.market)
    }

    pub async fn get_market_by_slug(&self, slug: &str) -> Result<CatalogMarket, TinyError> {
        let res: SingleMarketResponse = self
            .get_json(
                Host::Catalog,
                &format!("/v1/silkroad/markets/by-slug/{}", urlencoding::encode(slug)),
                false,
            )
            .await?;
        Ok(res.market)
    }

    pub async fn find_market_by_market_id(
        &self,
        market_id: &str,
    ) -> Result<Option<CatalogMarket>, TinyError> {
        let lower = Self::check_market_id(market_id)?;
        let res = self
            .list_markets(&CatalogQuery {
                onchain_market_id: Some(lower),
                include_archived: true,
                ..Default::default()
            })
            .await?;
        Ok(res.markets.into_iter().next())
    }

    // ---------------------------------------------------------------- public market data

    fn check_market_id(id: &str) -> Result<String, TinyError> {
        let lower = id.to_ascii_lowercase();
        if !is_hex_market_id(&lower) {
            return Err(TinyError::OrderValidation(format!(
                "market_id is malformed: {id}"
            )));
        }
        Ok(lower)
    }

    fn join_ids(ids: &[String], max: usize) -> Result<String, TinyError> {
        if ids.is_empty() || ids.len() > max {
            return Err(TinyError::OrderValidation(format!(
                "name 1 to {max} markets"
            )));
        }
        let mut seen = HashSet::with_capacity(ids.len());
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let lower = Self::check_market_id(id)?;
            if !seen.insert(lower.clone()) {
                return Err(TinyError::OrderValidation(
                    "name each market once".to_string(),
                ));
            }
            out.push(lower);
        }
        Ok(out.join(","))
    }

    pub async fn book(&self, market_id: &str) -> Result<Book, TinyError> {
        let id = Self::check_market_id(market_id)?;
        self.get_json(Host::Feed, &format!("/v1/book?market_id={id}"), false)
            .await
    }

    pub async fn books(&self, market_ids: &[String]) -> Result<BooksPage, TinyError> {
        let joined = Self::join_ids(market_ids, 16)?;
        self.get_json(Host::Feed, &format!("/v1/books?market_id={joined}"), false)
            .await
    }

    pub async fn tops(&self, market_ids: &[String]) -> Result<TopPage, TinyError> {
        let joined = Self::join_ids(market_ids, 64)?;
        self.get_json(Host::Feed, &format!("/v1/top?market_id={joined}"), false)
            .await
    }

    pub async fn market_cards(&self, market_ids: &[String]) -> Result<MarketsPage, TinyError> {
        let joined = Self::join_ids(market_ids, 64)?;
        self.get_json(
            Host::Feed,
            &format!("/v1/markets?market_id={joined}"),
            false,
        )
        .await
    }

    pub async fn market_card(&self, market_id: &str) -> Result<MarketCard, TinyError> {
        let ids = vec![market_id.to_string()];
        for _ in 0..3 {
            let page = self.market_cards(&ids).await?;
            if let Some(card) = page.data.into_iter().next() {
                return Ok(card);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Err(TinyError::Api(Box::new(ApiError {
            host: "feed",
            status: 200,
            method: "GET".to_string(),
            path: "/v1/markets".to_string(),
            reason: "unproven".to_string(),
            body: None,
            retry_after_ms: None,
            uncertain: false,
        })))
    }

    // ---------------------------------------------------------------- signed account reads

    fn account_path(account: Option<&str>, rest: &str) -> Result<String, TinyError> {
        match account {
            None => Ok(format!("/v1{rest}")),
            Some(a) => {
                let lower = a.to_ascii_lowercase();
                if !is_hex_address(&lower) {
                    return Err(TinyError::OrderValidation(format!(
                        "account address is malformed: {a}"
                    )));
                }
                Ok(format!("/v1/accounts/{lower}{rest}"))
            }
        }
    }

    pub async fn balance(&self, account: Option<&str>) -> Result<BalancePage, TinyError> {
        let path = Self::account_path(account, "/balance")?;
        self.get_json(Host::Account, &path, true).await
    }

    pub async fn orders_page(
        &self,
        account: Option<&str>,
        market_id: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<OrdersPage, TinyError> {
        let base = Self::account_path(account, "/orders")?;
        let mut params = vec!["limit=1000".to_string()];
        if let Some(m) = market_id {
            params.push(format!("market_id={}", Self::check_market_id(m)?));
        }
        if let Some(c) = cursor {
            params.push(format!("next_cursor={}", urlencoding::encode(c)));
        }
        self.get_json(Host::Account, &format!("{base}?{}", params.join("&")), true)
            .await
    }

    pub async fn all_open_orders(
        &self,
        account: Option<&str>,
        market_id: Option<&str>,
    ) -> Result<Vec<OrderRow>, TinyError> {
        for _ in 0..3 {
            let mut rows = Vec::new();
            let mut cursor: Option<String> = None;
            let mut restarted = false;
            for _ in 0..1000 {
                match self
                    .orders_page(account, market_id, cursor.as_deref())
                    .await
                {
                    Ok(page) => {
                        rows.extend(page.orders);
                        match page.next_cursor {
                            Some(next) => cursor = Some(next),
                            None => return Ok(rows),
                        }
                    }
                    Err(e) if cursor.is_some() && e.api_status() == Some(503) => {
                        restarted = true;
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
            if !restarted {
                return Ok(rows);
            }
        }
        Err(TinyError::Protocol(
            "open orders kept changing while paging".to_string(),
        ))
    }

    pub async fn snapshot(&self, account: Option<&str>) -> Result<ParsedSnapshot, TinyError> {
        let path = Self::account_path(account, "/snapshot")?;
        let mut last_err = None;
        for _ in 0..3 {
            let text = self.get_text(Host::Account, &path, true).await?;
            match parse_snapshot(&text) {
                Ok(snap) => return Ok(snap),
                Err(e) => {
                    last_err = Some(e);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
        Err(last_err.unwrap_or_else(|| TinyError::Protocol("snapshot failed".to_string())))
    }

    pub async fn sub_wallets(&self, account: Option<&str>) -> Result<SubWalletsPage, TinyError> {
        let path = Self::account_path(account, "/sub-wallets")?;
        self.get_json(Host::Account, &path, true).await
    }

    pub async fn public_balance(&self, account: &str) -> Result<PublicBalance, TinyError> {
        let lower = account.to_ascii_lowercase();
        if !is_hex_address(&lower) {
            return Err(TinyError::OrderValidation(format!(
                "account address is malformed: {account}"
            )));
        }
        self.get_json(
            Host::Account,
            &format!("/v1/public/accounts/{lower}/balance"),
            false,
        )
        .await
    }

    pub async fn api_keys(&self) -> Result<Frame<ApiKeysBody>, TinyError> {
        self.get_json(Host::Trade, "/v1/auth/api-keys", true).await
    }

    // ---------------------------------------------------------------- trading

    pub fn default_deadline(&self, kind: Kind) -> u64 {
        let now = self.now_seconds();
        match kind {
            Kind::Gtc | Kind::PostOnly => 0,
            Kind::Gtd => now + 600,
            Kind::Ioc | Kind::Fok | Kind::Market => now + 300,
        }
    }

    pub async fn prepare_order(&self, input: &OrderInput) -> Result<PreparedOrder, TinyError> {
        let (signer, id) = self.require_signing()?;
        let price = if input.kind == Kind::Market {
            match input.side {
                Side::Buy => 999_000,
                Side::Sell => 1_000,
            }
        } else {
            input.price.ok_or_else(|| {
                TinyError::OrderValidation("price is required except for market orders".into())
            })?
        };
        let deadline = input
            .deadline
            .unwrap_or_else(|| self.default_deadline(input.kind));

        let mut problems = Vec::new();
        if let Some(p) = price_problem(price, input.tick_size) {
            problems.push(p);
        }
        if let Some(a) = amount_problem(input.amount) {
            problems.push(a);
        }
        if input.kind == Kind::Gtc && deadline != 0 {
            problems.push("bad_kind_deadline: gtc takes deadline 0".to_string());
        }
        if matches!(input.kind, Kind::Gtd | Kind::Ioc | Kind::Fok | Kind::Market) && deadline == 0 {
            problems.push(format!("zero_deadline: {} needs a deadline", input.kind));
        }
        if input.kind != Kind::Market
            && let Some(sz) = minimum_size_problem(input.kind, input.side, input.amount, price)
        {
            problems.push(sz);
        }
        if !problems.is_empty() {
            return Err(TinyError::OrderValidation(problems.join("; ")));
        }

        let market_hex = Self::check_market_id(&input.market_id)?;
        let market_id = B256::from_str(&market_hex)
            .map_err(|e| TinyError::OrderValidation(format!("bad market_id: {e}")))?;
        let salt = self.salts.next(self.now_ms()).map_err(TinyError::Signing)?;
        let terms = OrderTerms {
            market_id,
            side: input.side,
            reduce_only: input.reduce_only,
            price,
            amount: input.amount,
            kind: input.kind,
            salt,
            deadline,
        };
        let sig = sign_order_async(signer, id, &terms, self.endpoints.chain_id).await?;
        let account_hex = format!("{:#x}", id.account);
        let body = new_order_body(
            &OrderBodyFields {
                account: &account_hex,
                market_id: &market_hex,
                side: terms.side,
                reduce_only: terms.reduce_only,
                price: terms.price,
                amount: terms.amount,
                kind: terms.kind,
                salt: terms.salt,
                deadline: terms.deadline,
            },
            &sig,
        )?;
        Ok(PreparedOrder { terms, body, salt })
    }

    pub async fn place_order(&self, input: &OrderInput) -> Result<PlaceResult, TinyError> {
        let mut prepared = self.prepare_order(input).await?;
        for round in 0..2 {
            match self.post_trade("/v1/orders", &prepared.body, false).await {
                Ok((_, text, _)) => {
                    let frame: Frame<OrderSubmittedBody> =
                        serde_json::from_str(&text).map_err(|e| {
                            TinyError::Protocol(format!("expected order_submitted: {e}"))
                        })?;
                    if frame.kind != "order_submitted" {
                        return Err(TinyError::Protocol(format!(
                            "expected order_submitted, got {}",
                            frame.kind
                        )));
                    }
                    return Ok(PlaceResult::Submitted {
                        order_id: frame.body.order_id,
                        balance_seq: frame.body.balance_seq,
                        salt: prepared.salt,
                    });
                }
                Err(err) => {
                    if err.api_reason() == Some("salt_reused") && err.is_uncertain() {
                        return Ok(PlaceResult::AcceptedEarlier {
                            salt: prepared.salt,
                        });
                    }
                    if err.api_reason() == Some("salt_too_old")
                        && let Some(mark) = err.salt_mark()
                        && !err.is_uncertain()
                        && round == 0
                    {
                        self.salts.raise(mark);
                        let (signer, id) = self.require_signing()?;
                        let next_salt =
                            self.salts.next(self.now_ms()).map_err(TinyError::Signing)?;
                        prepared.terms.salt = next_salt;
                        prepared.salt = next_salt;
                        let sig =
                            sign_order_async(signer, id, &prepared.terms, self.endpoints.chain_id)
                                .await?;
                        let account_hex = format!("{:#x}", id.account);
                        let market_hex = format!("{:#x}", prepared.terms.market_id);
                        prepared.body = new_order_body(
                            &OrderBodyFields {
                                account: &account_hex,
                                market_id: &market_hex,
                                side: prepared.terms.side,
                                reduce_only: prepared.terms.reduce_only,
                                price: prepared.terms.price,
                                amount: prepared.terms.amount,
                                kind: prepared.terms.kind,
                                salt: prepared.terms.salt,
                                deadline: prepared.terms.deadline,
                            },
                            &sig,
                        )?;
                        continue;
                    }
                    return Err(err);
                }
            }
        }
        Err(TinyError::Protocol("unreachable".to_string()))
    }

    pub async fn place_batch(
        &self,
        inputs: &[OrderInput],
    ) -> Result<Frame<OrderBatchResultBody>, TinyError> {
        let mut frames = Vec::with_capacity(inputs.len());
        for inp in inputs {
            frames.push(self.prepare_order(inp).await?.body);
        }
        let body = order_batch_body(&frames)?;
        let (_, text, _) = self.post_trade("/v1/orders/batch", &body, true).await?;
        let frame: Frame<OrderBatchResultBody> = serde_json::from_str(&text)
            .map_err(|e| TinyError::Protocol(format!("expected order_batch_result: {e}")))?;
        Ok(frame)
    }

    async fn send_cancel(
        &self,
        path: &str,
        terms: &CancelTerms,
        body: String,
    ) -> Result<Frame<CancelAcceptedBody>, TinyError> {
        let _ = terms;
        let (_, text, _) = self.post_trade(path, &body, false).await?;
        let frame: Frame<CancelAcceptedBody> = serde_json::from_str(&text)
            .map_err(|e| TinyError::Protocol(format!("expected cancel_accepted: {e}")))?;
        if frame.kind != "cancel_accepted" {
            return Err(TinyError::Protocol(format!(
                "expected cancel_accepted, got {}",
                frame.kind
            )));
        }
        Ok(frame)
    }

    pub async fn cancel_order(
        &self,
        market_id: &str,
        order_id: u64,
    ) -> Result<Frame<CancelAcceptedBody>, TinyError> {
        let (signer, id) = self.require_signing()?;
        let market_hex = Self::check_market_id(market_id)?;
        let market_b256 = B256::from_str(&market_hex)
            .map_err(|e| TinyError::OrderValidation(format!("bad market_id: {e}")))?;
        let salt = self.salts.next(self.now_ms()).map_err(TinyError::Signing)?;
        let deadline = self.now_seconds() + 120;
        let terms = CancelTerms::CancelOrder {
            market_id: market_b256,
            order_id,
            salt,
            deadline,
        };
        let sig = sign_cancel_async(signer, id, &terms, self.endpoints.chain_id).await?;
        let body = cancel_order_body(
            &format!("{:#x}", id.account),
            &market_hex,
            order_id,
            salt,
            deadline,
            &sig,
        )?;
        self.send_cancel("/v1/orders/cancel", &terms, body).await
    }

    pub async fn cancel_orders(
        &self,
        market_id: &str,
        order_ids: &[u64],
    ) -> Result<Frame<CancelAcceptedBody>, TinyError> {
        let (signer, id) = self.require_signing()?;
        let market_hex = Self::check_market_id(market_id)?;
        let market_b256 = B256::from_str(&market_hex)
            .map_err(|e| TinyError::OrderValidation(format!("bad market_id: {e}")))?;
        let salt = self.salts.next(self.now_ms()).map_err(TinyError::Signing)?;
        let deadline = self.now_seconds() + 120;
        let terms = CancelTerms::CancelOrders {
            market_id: market_b256,
            order_ids: order_ids.to_vec(),
            salt,
            deadline,
        };
        let sig = sign_cancel_async(signer, id, &terms, self.endpoints.chain_id).await?;
        let body = cancel_orders_body(
            &format!("{:#x}", id.account),
            &market_hex,
            order_ids,
            salt,
            deadline,
            &sig,
        )?;
        self.send_cancel("/v1/orders/cancel-batch", &terms, body)
            .await
    }

    pub async fn cancel_market(
        &self,
        market_id: &str,
        side: Option<Side>,
    ) -> Result<Frame<CancelAcceptedBody>, TinyError> {
        let (signer, id) = self.require_signing()?;
        let market_hex = Self::check_market_id(market_id)?;
        let market_b256 = B256::from_str(&market_hex)
            .map_err(|e| TinyError::OrderValidation(format!("bad market_id: {e}")))?;
        let salt = self.salts.next(self.now_ms()).map_err(TinyError::Signing)?;
        let deadline = self.now_seconds() + 120;
        let terms = CancelTerms::CancelMarket {
            market_id: market_b256,
            side,
            salt,
            deadline,
        };
        let sig = sign_cancel_async(signer, id, &terms, self.endpoints.chain_id).await?;
        let body = cancel_market_body(
            &format!("{:#x}", id.account),
            &market_hex,
            side,
            salt,
            deadline,
            &sig,
        )?;
        self.send_cancel("/v1/orders/cancel-market", &terms, body)
            .await
    }

    pub async fn cancel_all(
        &self,
        side: Option<Side>,
    ) -> Result<Frame<CancelAcceptedBody>, TinyError> {
        let (signer, id) = self.require_signing()?;
        let salt = self.salts.next(self.now_ms()).map_err(TinyError::Signing)?;
        let deadline = self.now_seconds() + 120;
        let terms = CancelTerms::CancelAll {
            side,
            salt,
            deadline,
        };
        let sig = sign_cancel_async(signer, id, &terms, self.endpoints.chain_id).await?;
        let body = cancel_all_body(&format!("{:#x}", id.account), side, salt, deadline, &sig)?;
        self.send_cancel("/v1/orders/cancel-all", &terms, body)
            .await
    }

    pub async fn set_heartbeat_window(
        &self,
        window_ms: u32,
    ) -> Result<Frame<HeartbeatOkBody>, TinyError> {
        let (signer, id) = self.require_signing()?;
        let salt = self.salts.next(self.now_ms()).map_err(TinyError::Signing)?;
        let consent_owned = if window_ms != 0 {
            let deadline = self.now_seconds() + 120;
            let sig = sign_cancel_async(
                signer,
                id,
                &CancelTerms::HeartbeatWindow {
                    window_ms,
                    salt,
                    deadline,
                },
                self.endpoints.chain_id,
            )
            .await?;
            Some((deadline, sig))
        } else {
            None
        };
        let body = set_heartbeat_window_body(
            &format!("{:#x}", id.account),
            salt,
            window_ms,
            consent_owned.as_ref().map(|(d, s)| (*d, s.as_str())),
        )?;
        let (_, text, _) = self
            .post_trade("/v1/heartbeat/window", &body, false)
            .await?;
        let frame: Frame<HeartbeatOkBody> = serde_json::from_str(&text)
            .map_err(|e| TinyError::Protocol(format!("expected heartbeat_ok: {e}")))?;
        Ok(frame)
    }

    pub async fn heartbeat(&self) -> Result<Frame<HeartbeatOkBody>, TinyError> {
        let creds = self.require_creds()?;
        let salt = self.salts.next(self.now_ms()).map_err(TinyError::Signing)?;
        let body = heartbeat_body(&creds.address_lower(), salt)?;
        let (_, text, _) = self.post_trade("/v1/heartbeat", &body, false).await?;
        let frame: Frame<HeartbeatOkBody> = serde_json::from_str(&text)
            .map_err(|e| TinyError::Protocol(format!("expected heartbeat_ok: {e}")))?;
        Ok(frame)
    }
}
