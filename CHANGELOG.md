# Changelog

All notable changes to `tinyxyz-rs` will be documented in this file.

## [Unreleased]

### Added
- **Generic `FavoriteStrategy` & `FavoriteConfig` (`tinyxyz-engine`):** Renamed `Favorite15m`/`Favorite15mConfig` into timeframe-agnostic `FavoriteStrategy`/`FavoriteConfig` with `preset_15m()`, `preset_2m()`, `preset_1h()`, per-preset `min_sigma_per_sqrt_sec`, `MarketFilter::crypto_1h`, `EngineBuilder::timeframe_1h()`, and `sweep_favorite` (keeping `#[deprecated]` aliases for `Favorite15m`, `Favorite15mConfig`, and `sweep_favorite_15m` for zero breaking changes).
- **`--preset favorite-2m` & Declarative TOML Timeframe/Tau Overrides (`tinyxyz-run`):** Added `favorite-2m` preset, `"favorite"` generic preset alias, and `timeframe` (`2m`/`15m`/`1h`), `min_tau_secs`, `max_tau_secs`, and `min_abs_d2` config/CLI options with strict validation.
- **Auto-Loaded `tiny.toml` & TUI Risk Header (`tinyxyz-run`):** Automatically discovers `./tiny.toml` when present (with `--no-config` opt-out and `#[serde(deny_unknown_fields)]` strict schema) and surfaces active config source, stake, and daily drawdown stop in the TUI header and CLI banners.

## [0.3.0] - 2026-12-28

### Added
- **Interactive Lock-Free Terminal UI (`tinyxyz-run tui`):** Built a Ratatui + Crossterm (`event-stream`) terminal dashboard with live L2 YES order book ladder, active windows table, open positions, tail-windowed PnL sparkline, live events pane, and `[p]` pause/resume, `[x]` cancel-all, `[↑/↓/Tab]` market selection, and `[q]` quit hotkeys — strictly isolated to `tinyxyz-run` with zero `Mutex`/`RwLock` and `#![forbid(unsafe_code)]`.
- **Rich Wait-Free `EngineStatus` Telemetry (`tinyxyz-engine`):** Extended `ArcSwap<EngineStatus>` snapshots with `active_windows` (top-5 L2 YES bids/asks, spot, strike, time remaining), `positions`, `recent_events`, and `pnl_history`.
- **Atomic Pause Toggle:** Added `EngineCommand::TogglePause` and `EngineHandle::toggle_pause()` with immediate `ArcSwap` status republish so rapid `[p]` presses never race stale snapshots.

### Fixed
- **Custom Market WS URL Routing:** `Engine::run()` now passes `client.endpoints().market_ws_url` to `MarketStreamHandle::spawn_with_url`.
- **TUI Lifecycle & Resilience:** Added fail-fast TTY verification before spawning feeds/venues, async `EventStream` input handling (no blocking syscalls on Tokio worker threads), `watch`-based engine lifecycle coordination for guaranteed shutdown and terminal restoration on error/panic/halt, risk-halt reason reporting on exit, and tail-windowed sparkline rendering to match terminal width.

## [0.2.0] - 2026-12-28

### Added
- **Compile-Time Typestate Client (`tinyxyz::typed`):** Zero-cost `TypedClient<Public>` -> `TypedClient<Authenticated>` -> `TypedClient<Trading>` facade with a `compile_fail` doctest proving `place_order` cannot compile without a signer.
- **Configurable Endpoints (`EndpointConfig`):** Decoupled REST/WS URLs and EIP-712 `chain_id` on `TinyClient`, `MarketStreamHandle::spawn_with_url`, and `UserStreamHandle` for staging/testnet, proxies, and local mock testing.
- **Pluggable `alloy` Signer Support:** Replaced concrete `PrivateKeySigner` with `Arc<dyn alloy_signer::Signer + Send + Sync>`, enabling AWS/GCP KMS, hardware wallets, and MPC signers.
- **Configurable External Feeds (`FeedConfig`):** Decoupled Pyth Hermes URLs, feed IDs, and Binance WS mirrors in `tinyxyz-engine` (`EngineBuilder::with_feed_config`), supporting arbitrary custom assets (e.g., SOL) without modifying library code.
- **Offline Wire-Protocol Test Suite:** Added `httpmock` integration tests verifying `401 stale_timestamp` clock resync + retry, `422 salt_too_old` lock-free salt raise + EIP-712 re-sign, and venue status.
- **Criterion Hot-Path Benchmarks:** Added `crates/tinyxyz-engine/benches/hot_path.rs` (`OrderBook::apply` ~29.9 ns, `Favorite15m::on_tick` + `PortfolioRiskGuard` ~423 ns, secp256k1 EIP-712 `sign_order` ~79.7 us).

### Changed
- **`TinyClient::prepare_order` is now `async`** to support asynchronous remote and hardware signers.
- Polished `README.md` benchmark tables, GFM alerts, and collapsible MCP configuration options.

### Fixed
- **WebSocket Reconnect Resilience:** Preserved market subscriptions across reconnect backoff and added connect/idle-ping watchdogs (`MarketStreamHandle` / `UserStreamHandle`).
- **`Underdog2m` Calibration:** Set `0.000030` 2m sigma floor, required reversion drift confirmation, and added a 10s Pyth drift fallback.

## [0.1.0] - 2026-12-27

### Added
- **`tinyxyz`:** Lock-free async Rust SDK for Tiny's 4 API hosts (`trade`, `account`, `feed`, `catalog`), exact integer units/fees, monotonic `AtomicU64` salts, EIP-712 signing, HMAC auth, `MarketStreamHandle`, and `UserStreamHandle` with `ArcSwap` state snapshots.
- **`tinyxyz-engine`:** Pluggable `Strategy`, `MarketSignalFeed`, and `ExecutionVenue` traits; `Engine` + fluent `EngineBuilder`; lock-free `EngineHandle` (`Pause`, `Resume`, `CancelAll`, `Shutdown`); disconnect-proof Pyth SSE + Binance WS feeds; 24-market WS cap registry; `PaperVenue` & `TinyLiveVenue` with server-side `heartbeat` dead-man's switch; structured `tracing`; JSONL journal with profit factor & expectancy analytics; tick recorder; deterministic replay & parameter grid sweeper; `Favorite15m` and `Underdog2m` presets.
- **`tinyxyz-run`:** Zero-code multi-asset CLI (`init`, `doctor`, `paper`, `live`, `replay`, `sweep`, `stats`) with zero-`unsafe` auto-`.env` loading and declarative `--config tiny.toml` support.
- **`tinyxyz-mcp`:** Lock-free stdio MCP server (12 read tools + 4 gated write tools) with `--env-file` and `~/.config/tinyxyz/.env` zero-secret configuration.
- **`tinyxyz-smoke`:** Live read-only smoke suite against Tiny production hosts.
