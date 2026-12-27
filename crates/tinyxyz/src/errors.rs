//! Typed errors and secret redaction for the Tiny SDK.
//!
//! Large variants are boxed so `Result<T, TinyError>` stays compact on the hot path.

use serde_json::Value;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    Trade,
    Account,
    Feed,
    Catalog,
}

impl Host {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trade => "trade",
            Self::Account => "account",
            Self::Feed => "feed",
            Self::Catalog => "catalog",
        }
    }
}

#[derive(Debug)]
pub struct ApiError {
    pub host: &'static str,
    pub status: u16,
    pub method: String,
    pub path: String,
    pub reason: String,
    pub body: Option<Value>,
    pub retry_after_ms: Option<u64>,
    pub uncertain: bool,
}

#[derive(Debug)]
pub struct OutcomeUnknownError {
    pub path: String,
    pub sent_body: String,
    pub status: Option<u16>,
    pub detail: String,
}

#[derive(Debug, Error)]
pub enum TinyError {
    #[error("configuration error: {0}")]
    Config(String),

    #[error("order validation error: {0}")]
    OrderValidation(String),

    #[error("body serialization error: {0}")]
    Body(String),

    #[error("signing error: {0}")]
    Signing(String),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("network error: {0}")]
    Network(String),

    #[error("{} {}{}: {} {}", .0.method, .0.host, .0.path, .0.status, .0.reason)]
    Api(Box<ApiError>),

    #[error("POST trade{}: outcome unknown ({}). Command may have executed; resend identical body or check open orders.", .0.path, .0.detail)]
    OutcomeUnknown(Box<OutcomeUnknownError>),
}

impl TinyError {
    pub fn api_reason(&self) -> Option<&str> {
        match self {
            Self::Api(e) => Some(e.reason.as_str()),
            _ => None,
        }
    }

    pub fn api_status(&self) -> Option<u16> {
        match self {
            Self::Api(e) => Some(e.status),
            _ => None,
        }
    }

    pub fn retry_after_ms(&self) -> Option<u64> {
        match self {
            Self::Api(e) => e.retry_after_ms,
            _ => None,
        }
    }

    pub fn is_uncertain(&self) -> bool {
        match self {
            Self::Api(e) => e.uncertain,
            Self::OutcomeUnknown(_) => true,
            _ => false,
        }
    }

    /// Extracts `body.mark` from a `422 salt_too_old` rejection.
    pub fn salt_mark(&self) -> Option<u64> {
        match self {
            Self::Api(e) => e
                .body
                .as_ref()
                .and_then(|v| v.get("body"))
                .and_then(|b| b.get("mark"))
                .and_then(|m| m.as_str())
                .and_then(|s| s.parse::<u64>().ok()),
            _ => None,
        }
    }

    pub fn with_uncertain(mut self, flag: bool) -> Self {
        if let Self::Api(ref mut e) = self {
            e.uncertain = flag;
        }
        self
    }

    pub fn from_http(
        host: Host,
        method: &str,
        path: &str,
        status: u16,
        retry_after_hdr_ms: Option<u64>,
        text: &str,
    ) -> Self {
        let parsed: Option<Value> = if text.is_empty() {
            None
        } else {
            serde_json::from_str(text).ok()
        };

        let mut reason = parsed
            .as_ref()
            .and_then(|v| {
                v.get("error")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        v.get("body")
                            .and_then(|b| b.get("reason"))
                            .and_then(Value::as_str)
                    })
                    .or_else(|| v.get("type").and_then(Value::as_str))
            })
            .unwrap_or_default()
            .to_string();

        let mut retry_after_ms = retry_after_hdr_ms;
        if host == Host::Trade
            && parsed
                .as_ref()
                .and_then(|v| v.get("type"))
                .and_then(Value::as_str)
                == Some("rate_limited")
        {
            if let Some(ms) = parsed
                .as_ref()
                .and_then(|v| v.get("body"))
                .and_then(|b| b.get("retry_after_ms"))
                .and_then(Value::as_u64)
            {
                retry_after_ms = Some(retry_after_ms.map_or(ms, |cur| cur.max(ms)));
            }
            reason = "rate_limited".to_string();
        }

        if status == 429 {
            reason = "rate_limited".to_string();
            if host == Host::Catalog && retry_after_ms.is_none() {
                retry_after_ms = Some(60_000);
            }
        }

        if reason.is_empty() {
            reason = match status {
                400 => "bad_request",
                401 => "unauthenticated",
                403 => "forbidden",
                404 => "not_found",
                405 => "method_not_allowed",
                413 => "too_large",
                429 => "rate_limited",
                503 => "unavailable",
                _ => "http_error",
            }
            .to_string();
        }

        Self::Api(Box::new(ApiError {
            host: host.as_str(),
            status,
            method: method.to_string(),
            path: path.split('?').next().unwrap_or(path).to_string(),
            reason,
            body: parsed,
            retry_after_ms,
            uncertain: false,
        }))
    }
}

/// Replaces every occurrence of sensitive secret strings with `"[redacted]"`.
pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        if secret.len() < 6 {
            continue;
        }
        out = out.replace(secret, "[redacted]");
        if let Some(bare) = secret.strip_prefix("0x")
            && bare.len() >= 6
        {
            out = out.replace(bare, "[redacted]");
        }
    }
    out
}
