# `tinyxyz-run` — Multi-Asset CLI & Terminal UI

Zero-code CLI runner and interactive Ratatui terminal UI powered by [`tinyxyz-engine`](../tinyxyz-engine).

## Install

```bash
cargo install --path crates/tinyxyz-run
```

## Subcommands

| Command | Description |
| :--- | :--- |
| `tinyxyz-run init` | Generate a commented starter `tiny.toml` configuration file. |
| `tinyxyz-run doctor` | Verify `.env`, Tiny API connectivity/RTT, account balance, and Pyth feed entitlements. |
| `tinyxyz-run tui` | Launch the interactive terminal dashboard (defaults to paper; pass `--live` for real orders). |
| `tinyxyz-run paper` | Run headless paper trading against live market feeds. |
| `tinyxyz-run live` | Run headless live trading with wallet-wide risk guards. |
| `tinyxyz-run replay` | Deterministically replay recorded JSONL ticks offline. |
| `tinyxyz-run sweep` | Grid-sweep max entry price and stop-loss thresholds over recorded ticks. |
| `tinyxyz-run stats` | Summarize win rate, avg entry, profit factor, expectancy, PnL, and max drawdown from a journal. |

> [!TIP]
> On macOS, wrap long live sessions with `caffeinate -i` to prevent sleep. Control headless log verbosity with `RUST_LOG=info` or `RUST_LOG=debug`.

## Interactive TUI Hotkeys

Launch with `tinyxyz-run tui` (paper) or `tinyxyz-run tui --live`:

| Key | Action |
| :--- | :--- |
| `p` | Pause / resume new strategy entries |
| `x` | Cancel all open orders |
| `↑` / `↓` / `Tab` | Switch selected market for the L2 order book ladder |
| `q` | Graceful shutdown |

## Configuration (`tiny.toml`)

`tinyxyz-run` automatically loads `./tiny.toml` when present (pass `--config <path>` for another file, or `--no-config` to ignore it). CLI flags always override TOML values.

Run `tinyxyz-run init` to generate the default starter config:

```toml
preset = "favorite-15m"   # "favorite-15m" or "underdog-2m"
assets = ["btc", "eth"]

stake_usd = "2.00"
min_price_cents = "58.0"
max_price_cents = "70.0"
stop_bid_cents = "42.0"
edge_gate = false

max_daily_loss_usd = 4.00
max_open = 2
initial_cash = 20.00

journal = "logs/session.jsonl"
record = "logs/ticks.jsonl"
```

## Offline Research Workflow

```bash
# 1. Record live ticks during a paper or TUI session (configured via `record` in tiny.toml)
tinyxyz-run paper --config tiny.toml

# 2. Replay recorded ticks deterministically
tinyxyz-run replay --input logs/ticks.jsonl --config tiny.toml

# 3. Sweep price-band and stop-loss combinations
tinyxyz-run sweep --input logs/ticks.jsonl --max-grid 66,70,74,80 --stop-grid 38,42,46

# 4. Inspect journal performance metrics
tinyxyz-run stats --journal logs/session.jsonl
```

## Environment Variables

`tinyxyz-run` automatically loads `.env` from the current directory (exported shell variables always take priority). See [`.env.example`](../../.env.example).

| Mode | Required Variables | Notes |
| :--- | :--- | :--- |
| **Paper / TUI (default)** | *None* | Works out of the box using Tiny public feeds + Binance fallback. |
| **Account Reads / `doctor`** | `TINY_ADDRESS`, `TINY_API_KEY`, `TINY_SECRET` | Enables authenticated balance checks. |
| **Live Trading** | `TINY_SIGNER_KEY`, `TINY_WALLET` (+ above) | Required for `live` and `tui --live`. |
| **Pyth SSE (Optional)** | `PYTH_HERMES_TOKEN` | Enables live Pyth Hermes feeds; falls back to Binance automatically if unset. |
