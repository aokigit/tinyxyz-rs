# tinyxyz-rs

[![CI](https://github.com/ikwuoz/tinyxyz-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/ikwuoz/tinyxyz-rs/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![MSRV: Rust 1.95+](https://img.shields.io/badge/MSRV-Rust%201.95%2B-orange.svg)](Cargo.toml)

Lock-free Rust SDK, strategy execution engine, multi-asset CLI/TUI, and MCP server for the [Tiny](https://tiny.xyz) prediction-market exchange.

[CLI & TUI](#cli--tui-quick-start) · [Rust SDK & Engine](#rust-sdk--engine) · [MCP Server](#mcp-server) · [Benchmarks](#benchmarks) · [Development](#development)

> [!WARNING]
> **Unofficial** open-source project. Live prediction-market trading involves real financial risk—always validate strategies with `doctor`, `paper`, and `replay` before enabling live execution.

## Highlights

- **Lock-Free Execution:** Zero mutex contention across order books, WebSocket actors, and status snapshots.
- **Exact Integer Math:** Fixed-point integer arithmetic for prices, share quantities, USD balances, and fee reserves—zero floating-point rounding drift.
- **Verified Signing & Pluggable Keys:** Byte-for-byte verified HMAC-SHA256 auth and EIP-712 order signing, compatible with local keys, KMS, hardware wallets, or MPC via `alloy_signer::Signer`.
- **Resilient Live Runtime:** Disconnect-proof Pyth and Binance price feeds with automatic failover, server-side dead-man's switch heartbeats, and wallet-wide daily loss halts.

## Workspace Crates

| Crate | Role | Guide |
| :--- | :--- | :--- |
| [`tinyxyz`](crates/tinyxyz) | Async REST/WebSocket SDK, compile-time typestate client, EIP-712 signing, and fee math | [SDK Guide](crates/tinyxyz/README.md) |
| [`tinyxyz-engine`](crates/tinyxyz-engine) | Pluggable strategy runtime, risk guard, paper/live venues, JSONL journal, and replay/sweeper | [Engine Guide](crates/tinyxyz-engine/README.md) |
| [`tinyxyz-run`](crates/tinyxyz-run) | Multi-asset CLI and interactive Ratatui terminal UI (`tui`, `paper`, `live`, `replay`, `sweep`, `stats`) | [CLI & TUI Guide](crates/tinyxyz-run/README.md) |
| [`tinyxyz-mcp`](crates/tinyxyz-mcp) | Secret-free stdio MCP server exposing 12 read tools and 4 gated trading tools | [MCP Guide](crates/tinyxyz-mcp/README.md) |
| [`tinyxyz-smoke`](crates/tinyxyz-smoke) | Read-only live smoke test against Tiny production hosts | — |

## CLI & TUI Quick Start

**Requires:** Rust 1.95+. Paper mode and the interactive TUI work immediately with **zero API keys**.

```bash
git clone https://github.com/ikwuoz/tinyxyz-rs.git && cd tinyxyz-rs
cargo install --path crates/tinyxyz-run

# Generate a starter tiny.toml and launch the interactive paper-trading TUI
tinyxyz-run init
tinyxyz-run tui
```

When ready for account checks or live execution, copy [`.env.example`](.env.example) to `.env`, run `tinyxyz-run doctor`, and switch to `tinyxyz-run live` (or `tinyxyz-run tui --live`).

See the [CLI & TUI Guide](crates/tinyxyz-run/README.md) for all 8 subcommands, TUI hotkeys, `tiny.toml` presets, and environment variable tiers.

## Rust SDK & Engine

Add the crates to your `Cargo.toml`:

```toml
[dependencies]
tinyxyz = { git = "https://github.com/ikwuoz/tinyxyz-rs" }
tinyxyz-engine = { git = "https://github.com/ikwuoz/tinyxyz-rs" }
```

**Direct SDK (`tinyxyz`):** Use `TypedClient` for compile-time access control (`Public` -> `Authenticated` -> `Trading`):

```rust
use tinyxyz::client::EndpointConfig;
use tinyxyz::typed::TypedClient;

let client = TypedClient::public(EndpointConfig::production())?;
let status = client.status().await?;
```

**Strategy Engine (`tinyxyz-engine`):** Implement `Strategy` once and run it identically across Live, Paper, and Replay modes:

```rust
use tinyxyz_engine::prelude::*;

EngineBuilder::new(FavoriteStrategy::default())
    .assets([AssetId::Btc, AssetId::Eth])
    .timeframe_15m()
    .paper(20.0) // switch to `.live()` for real execution
    .max_daily_loss_usd(4.0)
    .run()
    .await?;
```

Run the full custom-strategy example:

```bash
cargo run -p tinyxyz-engine --example custom_strategy
```

See the [SDK Guide](crates/tinyxyz/README.md), [Engine Guide](crates/tinyxyz-engine/README.md), and [`custom_strategy.rs`](crates/tinyxyz-engine/examples/custom_strategy.rs) for full API walkthroughs.

## MCP Server

Install `tinyxyz-mcp` onto `PATH` and load credentials from `~/.config/tinyxyz/.env` (never embed plaintext secrets in `mcp.json`):

```bash
cargo install --path crates/tinyxyz-mcp
mkdir -p ~/.config/tinyxyz && cp .env.example ~/.config/tinyxyz/.env && chmod 600 ~/.config/tinyxyz/.env
```

```json
{
  "mcpServers": {
    "tiny": {
      "command": "tinyxyz-mcp"
    }
  }
}
```

> [!IMPORTANT]
> Trading tools (`place_order`, `cancel_order`, `cancel_market`, `cancel_all`) stay **disabled** unless `TINY_ALLOW_TRADING=1`, `TINY_SIGNER_KEY`, and `TINY_WALLET` are set. Every order is capped at `TINY_MAX_ORDER_USD` (default $2.00) and previews unless called with `confirm: true`.

See the [MCP Guide](crates/tinyxyz-mcp/README.md) for the full tool list, 1Password/Doppler injection, and VS Code password prompt configs.

## Benchmarks

Measured with Criterion on Apple Silicon (`release` profile):

| Operation | Median | 95% CI | Throughput |
| :--- | ---: | ---: | ---: |
| Order book 2-delta apply + BBO lookup | **29.9 ns** | 29.8 – 30.0 ns | ~33.4M ops/s |
| Strategy tick evaluation + risk gate | **423 ns** | 421.7 – 424.9 ns | ~2.36M ticks/s |
| EIP-712 hash + secp256k1 order sign | **79.7 µs** | 79.4 – 80.1 µs | ~12.5k orders/s |

Reproduce locally with `cargo bench -p tinyxyz-engine --bench hot_path`.

## Development

```bash
# Format, test, lint, and verify rustdoc
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --open

# Benchmarks and live production smoke test (hits live Tiny hosts)
cargo bench -p tinyxyz-engine
cargo run --bin tinyxyz-smoke
```

See [SECURITY.md](SECURITY.md) for credential handling and [CHANGELOG.md](CHANGELOG.md) for release notes.

## License

[MIT](LICENSE)
