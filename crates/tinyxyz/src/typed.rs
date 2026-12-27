//! Zero-cost compile-time typestate facade over [`TinyClient`].
//!
//! Enforces authentication and signing transitions at compile time:
//! - [`TypedClient<Public>`] — public venue, catalog, and order book reads only.
//! - [`TypedClient<Authenticated>`] — adds signed account reads (`balance`, `snapshot`, `orders`).
//! - [`TypedClient<Trading>`] — adds EIP-712 signed order placement, cancellation, and heartbeats.
//!
//! Calling `place_order` on a `Public` or `Authenticated` client fails to compile:
//!
//! ```rust,compile_fail
//! use tinyxyz::client::{EndpointConfig, OrderInput};
//! use tinyxyz::typed::TypedClient;
//! use tinyxyz::units::{Kind, Side};
//!
//! # async fn bad() {
//! let client = TypedClient::public(EndpointConfig::production()).unwrap();
//! // Compile error: `place_order` does not exist on `TypedClient<Public>`!
//! let _ = client.place_order(&OrderInput {
//!     market_id: String::new(),
//!     side: Side::Buy,
//!     price: Some(500_000),
//!     amount: 2_000_000,
//!     kind: Kind::Ioc,
//!     reduce_only: false,
//!     deadline: None,
//!     tick_size: Some(1_000),
//! }).await;
//! # }
//! ```

use alloy_signer::Signer;
use std::marker::PhantomData;
use std::sync::Arc;

use crate::client::{ClockSync, EndpointConfig, OrderInput, PlaceResult, TinyClient};
use crate::errors::TinyError;
use crate::snapshot::ParsedSnapshot;
use crate::types::{
    ApiKeysBody, BalancePage, Book, BooksPage, CancelAcceptedBody, CatalogMarket, CatalogQuery,
    Frame, HeartbeatOkBody, ListMarketsResponse, MarketCard, OrderBatchResultBody, OrderRow,
    PublicBalance, SubWalletsPage, TopPage, VenueStatusBody, VenueTimeBody,
};
use crate::units::Side;

/// Typestate marker: unauthenticated public market-data client.
#[derive(Debug, Clone, Copy)]
pub struct Public;

/// Typestate marker: HMAC-authenticated read-only account client.
#[derive(Debug, Clone, Copy)]
pub struct Authenticated;

/// Typestate marker: full trading client with an `alloy_signer::Signer` and wallet.
#[derive(Debug, Clone, Copy)]
pub struct Trading;

/// Zero-cost typestate client wrapper (`size_of::<TypedClient<S>>() == size_of::<Arc<TinyClient>>()`).
#[derive(Clone)]
pub struct TypedClient<State> {
    inner: Arc<TinyClient>,
    _state: PhantomData<State>,
}

impl TypedClient<Public> {
    /// Creates an unauthenticated client for public Tiny endpoints.
    pub fn public(endpoints: EndpointConfig) -> Result<Self, TinyError> {
        let inner = TinyClient::with_options(endpoints, None, None, None, None, None, Vec::new())?;
        Ok(Self {
            inner,
            _state: PhantomData,
        })
    }

    /// Transitions to [`TypedClient<Authenticated>`] using HMAC API credentials.
    pub fn authenticate(
        self,
        address: String,
        api_key: String,
        secret: String,
    ) -> Result<TypedClient<Authenticated>, TinyError> {
        let inner = TinyClient::with_options(
            self.inner.endpoints().clone(),
            Some(address),
            Some(api_key),
            Some(secret),
            None,
            None,
            Vec::new(),
        )?;
        Ok(TypedClient {
            inner,
            _state: PhantomData,
        })
    }
}

impl TypedClient<Authenticated> {
    /// Transitions to [`TypedClient<Trading>`] using any `alloy_signer::Signer`
    /// (local key, AWS/GCP KMS, hardware wallet, or MPC).
    pub fn with_signer(
        self,
        signer: Arc<dyn Signer + Send + Sync>,
        wallet: String,
    ) -> Result<TypedClient<Trading>, TinyError> {
        let creds = self
            .inner
            .credentials()
            .ok_or_else(|| TinyError::Config("missing credentials".to_string()))?;
        let inner = TinyClient::with_options(
            self.inner.endpoints().clone(),
            Some(creds.address.clone()),
            Some(creds.api_key.clone()),
            Some(creds.secret.clone()),
            Some(signer),
            Some(wallet),
            Vec::new(),
        )?;
        Ok(TypedClient {
            inner,
            _state: PhantomData,
        })
    }
}

/// Public methods available in every typestate (`Public`, `Authenticated`, `Trading`).
impl<S> TypedClient<S> {
    pub fn inner(&self) -> &Arc<TinyClient> {
        &self.inner
    }

    pub async fn status(&self) -> Result<Frame<VenueStatusBody>, TinyError> {
        self.inner.status().await
    }

    pub async fn time(&self) -> Result<Frame<VenueTimeBody>, TinyError> {
        self.inner.time().await
    }

    pub async fn sync_clock(&self) -> Result<ClockSync, TinyError> {
        self.inner.sync_clock().await
    }

    pub async fn list_markets(&self, q: &CatalogQuery) -> Result<ListMarketsResponse, TinyError> {
        self.inner.list_markets(q).await
    }

    pub async fn get_market_by_slug(&self, slug: &str) -> Result<CatalogMarket, TinyError> {
        self.inner.get_market_by_slug(slug).await
    }

    pub async fn book(&self, market_id: &str) -> Result<Book, TinyError> {
        self.inner.book(market_id).await
    }

    pub async fn books(&self, market_ids: &[String]) -> Result<BooksPage, TinyError> {
        self.inner.books(market_ids).await
    }

    pub async fn tops(&self, market_ids: &[String]) -> Result<TopPage, TinyError> {
        self.inner.tops(market_ids).await
    }

    pub async fn market_card(&self, market_id: &str) -> Result<MarketCard, TinyError> {
        self.inner.market_card(market_id).await
    }

    pub async fn public_balance(&self, account: &str) -> Result<PublicBalance, TinyError> {
        self.inner.public_balance(account).await
    }
}

/// Signed account-read methods available on [`Authenticated`] and [`Trading`] clients.
pub trait CanReadAccount {}
impl CanReadAccount for Authenticated {}
impl CanReadAccount for Trading {}

impl<S: CanReadAccount> TypedClient<S> {
    pub async fn balance(&self, account: Option<&str>) -> Result<BalancePage, TinyError> {
        self.inner.balance(account).await
    }

    pub async fn all_open_orders(
        &self,
        account: Option<&str>,
        market_id: Option<&str>,
    ) -> Result<Vec<OrderRow>, TinyError> {
        self.inner.all_open_orders(account, market_id).await
    }

    pub async fn snapshot(&self, account: Option<&str>) -> Result<ParsedSnapshot, TinyError> {
        self.inner.snapshot(account).await
    }

    pub async fn sub_wallets(&self, account: Option<&str>) -> Result<SubWalletsPage, TinyError> {
        self.inner.sub_wallets(account).await
    }

    pub async fn api_keys(&self) -> Result<Frame<ApiKeysBody>, TinyError> {
        self.inner.api_keys().await
    }
}

/// Trading methods available ONLY on [`TypedClient<Trading>`].
impl TypedClient<Trading> {
    pub async fn place_order(&self, input: &OrderInput) -> Result<PlaceResult, TinyError> {
        self.inner.place_order(input).await
    }

    pub async fn place_batch(
        &self,
        inputs: &[OrderInput],
    ) -> Result<Frame<OrderBatchResultBody>, TinyError> {
        self.inner.place_batch(inputs).await
    }

    pub async fn cancel_order(
        &self,
        market_id: &str,
        order_id: u64,
    ) -> Result<Frame<CancelAcceptedBody>, TinyError> {
        self.inner.cancel_order(market_id, order_id).await
    }

    pub async fn cancel_orders(
        &self,
        market_id: &str,
        order_ids: &[u64],
    ) -> Result<Frame<CancelAcceptedBody>, TinyError> {
        self.inner.cancel_orders(market_id, order_ids).await
    }

    pub async fn cancel_market(
        &self,
        market_id: &str,
        side: Option<Side>,
    ) -> Result<Frame<CancelAcceptedBody>, TinyError> {
        self.inner.cancel_market(market_id, side).await
    }

    pub async fn cancel_all(
        &self,
        side: Option<Side>,
    ) -> Result<Frame<CancelAcceptedBody>, TinyError> {
        self.inner.cancel_all(side).await
    }

    pub async fn set_heartbeat_window(
        &self,
        window_ms: u32,
    ) -> Result<Frame<HeartbeatOkBody>, TinyError> {
        self.inner.set_heartbeat_window(window_ms).await
    }

    pub async fn heartbeat(&self) -> Result<Frame<HeartbeatOkBody>, TinyError> {
        self.inner.heartbeat().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signing::signer_from_private_key;

    #[test]
    fn typestate_wrapper_is_zero_cost_and_transitions_cleanly() {
        assert_eq!(
            std::mem::size_of::<TypedClient<Public>>(),
            std::mem::size_of::<Arc<TinyClient>>()
        );
        let key = format!("0x{}", "01".repeat(32));
        let signer = signer_from_private_key(&key).unwrap();
        let addr = format!("{:#x}", signer.address());
        let trading = TypedClient::public(EndpointConfig::production())
            .unwrap()
            .authenticate(
                addr,
                "7d2e4f10-3b9a-4c6e-8f21-5a7b9c0d1e2f".into(),
                "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=".into(),
            )
            .unwrap()
            .with_signer(
                Arc::new(signer),
                "0x1a642f0e3c3af545e7acbd38b07251b3990914f1".into(),
            )
            .unwrap();
        assert!(trading.inner().can_sign());
    }
}
