# `tinyxyz-mcp` — Tiny MCP Server

Secret-free stdio [Model Context Protocol](https://modelcontextprotocol.io) server for the [Tiny](https://tiny.xyz) exchange, built on [`tinyxyz`](../tinyxyz).

## Install

```bash
cargo install --path crates/tinyxyz-mcp
```

## Available Tools

### Market & Public Data (Read-Only, No Credentials Required)
- `venue_status` — exchange mode, clock offset, credential state, and trading gate status.
- `list_markets` / `search_markets` — browse or keyword-search catalog markets.
- `market_details` — catalog metadata, live card, and best prices by ID, slug, or `0x` market ID.
- `order_book` / `tops` — YES order book depth and best bid/ask/mid/last for up to 64 markets.
- `public_balance` — total balance for any Tiny account address.

### Account & Agents (Requires `TINY_ADDRESS`, `TINY_API_KEY`, `TINY_SECRET`)
- `balance` / `open_orders` / `snapshot` — balances, open orders, locks, and uncleared fills.
- `wallet_tree` / `agents_overview` — main account and sub-wallet (Tiny agent) balances, orders, and locked collateral.

### Trading (Disabled by Default)
- `place_order` / `cancel_order` / `cancel_market` / `cancel_all`

> [!IMPORTANT]
> Trading tools stay **disabled** unless `TINY_ALLOW_TRADING=1`, `TINY_SIGNER_KEY`, and `TINY_WALLET` are set. Every order is capped at `TINY_MAX_ORDER_USD` (default $2.00) and returns a dry-run preview unless explicitly called with `confirm: true`.

## Client Configuration

### Default: `~/.config/tinyxyz/.env`

Works across MCP clients (Claude Desktop, Cursor, Antigravity, Windsurf, etc.) without putting secrets in `mcp.json`:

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

To target a different file, pass `"args": ["--env-file", "~/.config/tinyxyz/trading.env"]`.

<details>
<summary><strong>Alternative: Secret Manager Injection (1Password CLI / Doppler)</strong></summary>

Injects credentials directly into process memory with zero secrets on disk:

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

</details>

<details>
<summary><strong>Alternative: VS Code Native Password Prompts</strong></summary>

Prompts for credentials at startup using `mcp.json` inputs instead of a `.env` file:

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

</details>
