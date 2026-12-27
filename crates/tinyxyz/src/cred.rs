//! `X-Tiny-Cred` HMAC-SHA256 request signing and User WebSocket auth framing.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::fmt;

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct ApiCredentials {
    /// Signer Ethereum address (`0x` + 40 hex).
    pub address: String,
    /// Lowercase UUID API key.
    pub api_key: String,
    /// 32-byte base64url API secret.
    pub secret: String,
}

impl fmt::Debug for ApiCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiCredentials")
            .field("address", &self.address)
            .field("api_key", &"[REDACTED]")
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

impl ApiCredentials {
    pub fn validate(&self) -> Result<(), String> {
        if !is_hex_address(&self.address) {
            return Err("TINY_ADDRESS must be 0x and 40 hex digits".to_string());
        }
        if !is_lowercase_uuid(&self.api_key) {
            return Err("TINY_API_KEY must be a lowercase UUID".to_string());
        }
        let _ = decode_secret(&self.secret)?;
        Ok(())
    }

    pub fn address_lower(&self) -> String {
        self.address.to_ascii_lowercase()
    }
}

pub fn is_hex_address(s: &str) -> bool {
    s.len() == 42 && s.starts_with("0x") && s[2..].bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn is_hex_market_id(s: &str) -> bool {
    s.len() == 66 && s.starts_with("0x") && s[2..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_lowercase_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &ch) in b.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if ch != b'-' {
                return false;
            }
        } else if !(ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch)) {
            return false;
        }
    }
    true
}

pub fn decode_secret(secret: &str) -> Result<[u8; 32], String> {
    let decoded = URL_SAFE
        .decode(secret)
        .or_else(|_| STANDARD.decode(secret))
        .map_err(|_| "TINY_SECRET is not valid base64/base64url".to_string())?;
    decoded
        .try_into()
        .map_err(|v: Vec<u8>| format!("TINY_SECRET must decode to 32 bytes, got {}", v.len()))
}

/// Computes the padded base64url HMAC-SHA256 signature (44 chars) for one request.
/// Any query string on `path` is stripped before signing.
pub fn sign_request(
    secret: &str,
    timestamp_seconds: u64,
    method: &str,
    path: &str,
    body: &str,
) -> Result<String, String> {
    let key = decode_secret(secret)?;
    let clean_path = path.split('?').next().unwrap_or(path);
    let message = format!(
        "{timestamp_seconds}\n{}\n{clean_path}\n{body}",
        method.to_ascii_uppercase()
    );
    let mut mac = HmacSha256::new_from_slice(&key).map_err(|e| format!("hmac init failed: {e}"))?;
    mac.update(message.as_bytes());
    let digest = mac.finalize().into_bytes();
    Ok(URL_SAFE.encode(digest))
}

/// Builds the `X-Tiny-Cred` header value.
pub fn cred_header(
    creds: &ApiCredentials,
    timestamp_seconds: u64,
    method: &str,
    path: &str,
    body: &str,
) -> Result<String, String> {
    let sig = sign_request(&creds.secret, timestamp_seconds, method, path, body)?;
    Ok(format!(
        "key {} {} {timestamp_seconds} {sig}",
        creds.address_lower(),
        creds.api_key
    ))
}

/// Builds the exact first message for `wss://account.tiny.xyz/v1/ws/user`.
pub fn user_auth_message(creds: &ApiCredentials, timestamp_seconds: u64) -> Result<String, String> {
    let sig = sign_request(&creds.secret, timestamp_seconds, "GET", "/v1/ws/user", "")?;
    Ok(format!(
        r#"{{"auth":{{"address":"{}","apiKey":"{}","signature":"{sig}","timestamp":{timestamp_seconds}}},"type":"user"}}"#,
        creds.address_lower(),
        creds.api_key
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HMAC_SECRET: &str = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=";

    #[test]
    fn official_hmac_doc_vectors_match_byte_for_byte() {
        assert_eq!(
            sign_request(HMAC_SECRET, 1_700_000_000, "GET", "/v1/orders", "").unwrap(),
            "9aRvmdO4vVpJ1tigYsea45VnDxnjlk3ZvtM6XvkfpwY="
        );
        assert_eq!(
            sign_request(
                HMAC_SECRET,
                1_700_000_000,
                "GET",
                "/v1/orders?limit=5&after=9",
                ""
            )
            .unwrap(),
            "9aRvmdO4vVpJ1tigYsea45VnDxnjlk3ZvtM6XvkfpwY="
        );
        assert_eq!(
            sign_request(
                HMAC_SECRET,
                1_700_000_000,
                "POST",
                "/v1/orders",
                r#"{"type":"new_order","body":{"account":"0x11"}}"#
            )
            .unwrap(),
            "K3_HCZ78TtQWc37M_5kVxAGyOpHyJK5p2Y4pGNi7uqk="
        );

        let creds = ApiCredentials {
            address: "0x7377d554604e4d1cbe2f096fd7c2c6fa80033557".to_string(),
            api_key: "7d2e4f10-3b9a-4c6e-8f21-5a7b9c0d1e2f".to_string(),
            secret: HMAC_SECRET.to_string(),
        };
        creds.validate().unwrap();
        assert_eq!(
            cred_header(&creds, 1_700_000_000, "GET", "/v1/orders", "").unwrap(),
            "key 0x7377d554604e4d1cbe2f096fd7c2c6fa80033557 7d2e4f10-3b9a-4c6e-8f21-5a7b9c0d1e2f 1700000000 9aRvmdO4vVpJ1tigYsea45VnDxnjlk3ZvtM6XvkfpwY="
        );
    }
}
