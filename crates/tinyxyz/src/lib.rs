//! Unofficial lock-free Rust SDK for the Tiny prediction-market exchange (`tiny.xyz`).
//!
//! Zero `Mutex`, zero `unsafe`, exact integer unit/fee arithmetic, native EIP-712 signing,
//! and actor-based WebSocket streams.

#![forbid(unsafe_code)]
#![deny(dead_code, unused_imports, unused_variables, unused_mut)]

pub mod account_state;
pub mod bodies;
pub mod client;
pub mod cred;
pub mod errors;
pub mod fees;
pub mod market_stream;
pub mod orderbook;
pub mod salt;
pub mod signing;
pub mod snapshot;
pub mod typed;
pub mod types;
pub mod units;
pub mod user_stream;
