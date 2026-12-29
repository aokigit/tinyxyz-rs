# `tinyxyz` — Async Rust SDK

Lock-free async Rust SDK for the [Tiny](https://tiny.xyz) prediction-market exchange. Covers REST endpoints, exact integer unit/fee math, HMAC-SHA256 authentication, EIP-712 order signing, and actor-based WebSocket streams.

## Installation

```toml
[dependencies]
tinyxyz = { git = "https://github.com/ikwuoz/tinyxyz-rs" }
```

## Compile-Time Typestate Client

`TypedClient<State>` enforces permission transitions at compile time with zero runtime overhead:

- `TypedClient<Public>` — venue status, time sync, catalog discovery, order books, and public balances.
- `TypedClient<Authenticated>` — adds HMAC-authenticated account reads (`balance`, `snapshot`, `open_orders`, `sub_wallets`).
- `TypedClient<Trading>` — adds EIP-712 signed `place_order`, `cancel_order`, `cancel_market`, `cancel_all`, and `heartbeat`.

Calling `place_order` on a `Public` or `Authenticated` client fails to compile.

```rust
use std::sync::Arc;
use alloy_signer_local::PrivateKeySigner;
use tinyxyz::client::EndpointConfig;
use tinyxyz::typed::TypedClient;

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
// 1. Public reads (no credentials)
let public = TypedClient::public(EndpointConfig::production())?;
let status = public.status().await?;

// 2. Authenticated account reads
let authed = public.authenticate(
    std::env::var("TINY_ADDRESS")?,
    std::env::var("TINY_API_KEY")?,
    std::env::var("TINY_SECRET")?,
)?;
let balance = authed.balance(None).await?;

// 3. Live trading with any `alloy_signer::Signer` (local key, KMS, hardware wallet, MPC)
let signer: PrivateKeySigner = std::env::var("TINY_SIGNER_KEY")?.parse()?;
let trading = authed.with_signer(Arc::new(signer), std::env::var("TINY_WALLET")?)?;
# Ok(())
# }
```

## Key Capabilities

- **Configurable Endpoints (`EndpointConfig`):** Override REST/WS URLs and EIP-712 `chain_id` for staging, proxies, or local mock servers (`EndpointConfig::production()` by default).
- **Pluggable Signers:** Accepts any `Arc<dyn alloy_signer::Signer + Send + Sync>`, supporting AWS/GCP KMS, hardware wallets, and MPC signers without changing order logic.
- **Exact Integer Units (`tinyxyz::units`, `tinyxyz::fees`):** Prices in parts-per-million (`ppm`, e.g. `500_000` = 50¢), sizes in micro-shares (`1_000_000` = 1 share), and balances/fees in micro-dollars (`1_000_000` = $1.00).
- **Lock-Free Streams (`MarketStreamHandle`, `UserStreamHandle`):** Single-owner Tokio WebSocket actors with automatic reconnect, subscription restoration, and wait-free `ArcSwap` order book / account snapshots.
- **Automatic Clock & Salt Recovery:** Automatically resyncs on `401 stale_timestamp` and raises monotonic salts on `422 salt_too_old`.

## API Documentation

Generate and browse full rustdoc locally:

```bash
cargo doc -p tinyxyz --no-deps --open
```
