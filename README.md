# tinyxyz-rs

[![CI](https://github.com/ikwuoz/tinyxyz-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/ikwuoz/tinyxyz-rs/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![MSRV: Rust 1.95+](https://img.shields.io/badge/MSRV-Rust%201.95%2B-orange.svg)](Cargo.toml)

**Unofficial** lock-free Rust SDK, strategy execution engine, multi-asset CLI, and MCP server for the [Tiny](https://tiny.xyz) prediction-market exchange.

> **Disclaimer:** This is an unofficial open-source SDK and trading framework. Live prediction-market trading involves real financial risk. Always validate strategies with `doctor`, `paper`, and `replay` before enabling live execution.

## Architecture Highlights

- **Zero `Mutex`, zero `unsafe`:** Lock-free `AtomicU64` salt counter, `AtomicI64` clock offset, single-owner Tokio WebSocket actors (`MarketStreamHandle`, `UserStreamHandle`), and wait-free `ArcSwap` snapshots for order books, account state, and live engine status.
- **Exact Integer Math:** Zero floating-point arithmetic in prices (`ppm`), sizes (micro-shares), money (micro-dollars), and fee reserves.
- **Verified Cryptography:** `X-Tiny-Cred` HMAC-SHA256 headers and native secp256k1 EIP-712 signatures (`TinyExchange` / `TinyAuthDomain`, chain `143`) tested byte-for-byte against Tiny's official doc vectors.
- **Resilient by Default:** Disconnect-proof Pyth SSE + Binance WebSocket feeds (15s connect / 30s read timeouts, automatic endpoint rotation), Tiny's 24-market WS cap enforcement, server-side `heartbeat` dead-man's switch, and 30s stale-settlement auto-recovery.
- **Strict Hygiene:** `#![forbid(unsafe_code)]`, `#![deny(dead_code, unused_imports, unused_variables, unused_mut)]`, workspace `unwrap_used` / `print_stdout` lints, and structured `tracing` observability.

## Workspace Crates

| Crate | Purpose |
| :--- | :--- |
| `crates/tinyxyz` | Lock-free async Rust SDK (REST, EIP-712 signing, fee math, `MarketStream`, `UserStream`) |
| `crates/tinyxyz-engine` | Pluggable strategy runtime (`Strategy`, `MarketSignalFeed`, `ExecutionVenue`), `EngineHandle` control plane, risk guard, JSONL journal, tick recorder, deterministic replay/sweeper, and presets (`Favorite15m`, `Underdog2m`) |
| `crates/tinyxyz-run` | Batteries-included multi-asset CLI (`init`, `doctor`, `paper`, `live`, `replay`, `sweep`, `stats`) |
| `crates/tinyxyz-mcp` | Secret-free stdio MCP server (12 read tools + 4 gated write tools) |
| `crates/tinyxyz-smoke` | Live read-only smoke test against Tiny production hosts |

---

## 1. CLI Quick Start (`tinyxyz-run`)

**Requires:** Rust `1.95+`.

```bash
# 1. Copy the environment template and fill in your credentials
cp .env.example .env

# 2. Install `tinyxyz-run` onto PATH
cargo install --path crates/tinyxyz-run

# 3. Verify credentials, Tiny RTT/balance, and Pyth entitlements (auto-loads `.env`)
tinyxyz-run doctor --assets btc,eth

# 4. Generate a starter declarative config (CLI flags always override TOML)
tinyxyz-run init

# 5. Paper-trade BTC + ETH 15m simultaneously (control verbosity via `RUST_LOG=info|debug`)
tinyxyz-run paper --config tiny.toml

# 6. Sweep price-band & stop-loss parameters offline on recorded ticks
tinyxyz-run sweep --input logs/ticks.jsonl --max-grid 66,70,74,80 --stop-grid 38,42,46

# 7. Print win rate, avg entry, profit factor, expectancy, PnL & max drawdown from any journal
tinyxyz-run stats --journal logs/session.jsonl

# 8. Run live (multi-asset portfolio sharing one wallet-wide daily loss stop)
tinyxyz-run live --config tiny.toml
```

> **Note:** `tinyxyz-run` and `EngineBuilder` automatically load `.env` from the current directory (exported shell variables always take priority). On macOS, wrap long live sessions with `caffeinate -i`.

---

## 2. Rust Library Quick Start (`tinyxyz-engine`)

Implement the pure, synchronous `Strategy` trait and launch it with `EngineBuilder`. The **exact same strategy code** runs identically in Live, Paper, and Offline Replay modes:

```rust
use tinyxyz_engine::prelude::*;

struct SpotCrossStrategy;

impl Strategy for SpotCrossStrategy {
    fn name(&self) -> &str {
        "spot-cross"
    }

    fn on_tick(&mut self, view: &MarketView<'_>) -> Vec<OrderIntent> {
        if view.has_traded || view.position.is_some() {
            return Vec::new();
        }
        let Some(strike) = view.window.strike else { return Vec::new(); };
        if !(90.0..=420.0).contains(&view.tau_secs()) {
            return Vec::new();
        }
        let outcome = if view.signal.spot >= strike { Outcome::Yes } else { Outcome::No };
        let Some(ask) = view.book.best_ask_for(outcome) else { return Vec::new(); };
        if !(580_000..=700_000).contains(&ask) {
            return Vec::new();
        }
        vec![OrderIntent::Enter {
            market_id: view.window.market_id.clone(),
            outcome,
            limit_price_ppm: ask.saturating_add(20_000).min(700_000),
            stake_micro: 2_000_000,
            kind: Kind::Ioc,
            reason: "spot cross".into(),
        }]
    }
}

#[tokio::main]
async fn main() -> Result<(), String> {
    EngineBuilder::new(SpotCrossStrategy)
        .assets([AssetId::Btc, AssetId::Eth])
        .timeframe_15m()
        .paper(20.0) // switch to `.live()` for real execution
        .max_daily_loss_usd(4.0)
        .journal("logs/custom.jsonl")
        .run()
        .await?;
    Ok(())
}
```

Run the included runnable example:

```bash
cargo run -p tinyxyz-engine --example custom_strategy
```

---

## 3. MCP Server Setup (`tinyxyz-mcp`)

Install `tinyxyz-mcp` onto `PATH` (never point `mcp.json` at `target/release/` or embed plaintext secrets in JSON):

```bash
cargo install --path crates/tinyxyz-mcp
```

### Option A — Universal (`~/.config/tinyxyz/.env`, works in Claude Desktop, Cursor, Antigravity, Windsurf)

```bash
mkdir -p ~/.config/tinyxyz
cp .env.example ~/.config/tinyxyz/.env
chmod 600 ~/.config/tinyxyz/.env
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

*(You can also pass an explicit file via `"args": ["--env-file", "~/.config/tinyxyz/trading.env"]`.)*

### Option B — Secret Manager Injection (1Password CLI / Doppler — zero secrets on disk)

```json
{
  "mcpServers": {
    "tiny": {
      "command": "op",
      "args": ["run", "--", "tinyxyz-mcp"]
    }
  }
}
```

### Option C — VS Code Native Password Prompts (`mcp.json`)

```json
{
  "inputs": [
    { "type": "promptString", "id": "tiny-address", "description": "Tiny Signer Address (0x...)" },
    { "type": "promptString", "id": "tiny-api-key", "description": "Tiny API Key", "password": true },
    { "type": "promptString", "id": "tiny-secret", "description": "Tiny API Secret", "password": true }
  ],
  "servers": {
    "tiny": {
      "command": "tinyxyz-mcp",
      "env": {
        "TINY_ADDRESS": "${input:tiny-address}",
        "TINY_API_KEY": "${input:tiny-api-key}",
        "TINY_SECRET": "${input:tiny-secret}"
      }
    }
  }
}
```

> **Safety Gate:** Trading tools (`place_order`, `cancel_order`, `cancel_market`, `cancel_all`) stay **disabled** unless `TINY_ALLOW_TRADING=1`, `TINY_SIGNER_KEY`, and `TINY_WALLET` are set. Every order is capped at `TINY_MAX_ORDER_USD` (default `$2`) and returns a preview unless called with `confirm: true`.

---

## Benchmarks (`criterion`)

Measured on Apple Silicon (`cargo bench -p tinyxyz-engine`):

| Hot Path | Median Latency | Throughput |
| :--- | :---: | :---: |
| `OrderBook::apply` (2 price deltas + BBO lookup) | **29.9 ns** | ~33M ops/s |
| `Favorite15m::on_tick` + `PortfolioRiskGuard` | **423 ns** | ~2.3M ticks/s |
| `sign_order` (native secp256k1 EIP-712) | **79.7 µs** | ~12.5k orders/s |

## Development & Verification

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo check --workspace --examples
cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo bench -p tinyxyz-engine
cargo run --bin tinyxyz-smoke
```

See [SECURITY.md](SECURITY.md) for credential handling and [CHANGELOG.md](CHANGELOG.md) for release notes.

## License

[MIT](LICENSE)
