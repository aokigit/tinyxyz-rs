# Security Policy

## Credential & Key Handling

- Never commit `.env` files, private keys (`TINY_SIGNER_KEY`), API secrets (`TINY_SECRET`), or bearer tokens (`PYTH_HERMES_TOKEN`).
- All crates enforce `#![forbid(unsafe_code)]` and zero `Mutex`/`RwLock` shared state.
- `ApiCredentials` redacts `api_key` and `secret` in `Debug` output, and `TinyClient` redacts registered secrets from network/config error messages.
- `tinyxyz-mcp` keeps all trading tools disabled unless `TINY_ALLOW_TRADING=1` is explicitly set, caps every order at `TINY_MAX_ORDER_USD` (default `$2`), and requires `confirm: true`.

## Reporting a Vulnerability

If you discover a security vulnerability (such as signing/EIP-712 bugs, secret leakage, or risk-guard bypasses), please report it privately via GitHub Security Advisories rather than opening a public issue.
