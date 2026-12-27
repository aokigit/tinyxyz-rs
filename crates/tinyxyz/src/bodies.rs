//! Exact-bytes JSON request bodies for the Tiny trading host.
//!
//! Tiny validates strict JSON key ordering, zero whitespace, lowercase hex,
//! and canonical decimal quoting so retries can resend identical bytes.

use std::collections::HashSet;

use crate::errors::TinyError;
use crate::units::{Kind, MAX_PRICE, MIN_PRICE, PRICE_GRID, Side};

pub const MAX_BODY_BYTES: usize = 1082;
pub const MAX_BATCH_BODY_BYTES: usize = 7257;

fn check_lower_hex(field: &str, value: &str, hex_len: usize) -> Result<(), TinyError> {
    if value.len() != 2 + hex_len
        || !value.starts_with("0x")
        || !value[2..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(TinyError::Body(format!(
            "{field} must be 0x and {hex_len} lowercase hex digits, got {value:?}"
        )));
    }
    Ok(())
}

fn check_nonzero_u64(field: &str, v: u64) -> Result<(), TinyError> {
    if v == 0 {
        return Err(TinyError::Body(format!("{field} must be nonzero")));
    }
    Ok(())
}

fn fit(body: String, limit: usize) -> Result<String, TinyError> {
    if body.len() > limit {
        return Err(TinyError::Body(format!(
            "body is {} bytes, over the {limit}-byte limit",
            body.len()
        )));
    }
    Ok(body)
}

fn side_or_null(side: Option<Side>) -> &'static str {
    match side {
        None => "null",
        Some(Side::Buy) => "\"buy\"",
        Some(Side::Sell) => "\"sell\"",
    }
}

pub struct OrderBodyFields<'a> {
    pub account: &'a str,
    pub market_id: &'a str,
    pub side: Side,
    pub reduce_only: bool,
    pub price: u32,
    pub amount: u64,
    pub kind: Kind,
    pub salt: u64,
    pub deadline: u64,
}

pub fn new_order_body(o: &OrderBodyFields<'_>, sig: &str) -> Result<String, TinyError> {
    check_lower_hex("account", o.account, 40)?;
    check_lower_hex("market_id", o.market_id, 64)?;
    check_lower_hex("sig", sig, 130)?;
    if !(MIN_PRICE..=MAX_PRICE).contains(&o.price) || !o.price.is_multiple_of(PRICE_GRID) {
        return Err(TinyError::Body(format!(
            "price must be a multiple of 1000 from 1000 to 999000, got {}",
            o.price
        )));
    }
    check_nonzero_u64("amount", o.amount)?;
    if !o.amount.is_multiple_of(1_000) {
        return Err(TinyError::Body(
            "amount must be a multiple of 1000 micro-shares".to_string(),
        ));
    }
    check_nonzero_u64("salt", o.salt)?;
    let body = format!(
        r#"{{"type":"new_order","body":{{"kind":"{}","order":{{"account":"{}","market_id":"{}","side":"{}","reduce_only":{},"price":{},"amount":"{}","salt":"{}","deadline":"{}"}},"sig":"{sig}"}}}}"#,
        o.kind.as_str(),
        o.account,
        o.market_id,
        o.side.as_str(),
        o.reduce_only,
        o.price,
        o.amount,
        o.salt,
        o.deadline
    );
    fit(body, MAX_BODY_BYTES)
}

pub fn order_batch_body(frames: &[String]) -> Result<String, TinyError> {
    if frames.is_empty() || frames.len() > 15 {
        return Err(TinyError::Body("a batch takes 1 to 15 orders".to_string()));
    }
    let mut salts = HashSet::with_capacity(frames.len());
    for frame in frames {
        if !frame.starts_with(r#"{"type":"new_order","body":"#) {
            return Err(TinyError::Body(
                "every batch member must be a new_order frame".to_string(),
            ));
        }
        let marker = r#""salt":""#;
        let start = frame
            .find(marker)
            .ok_or_else(|| TinyError::Body("batch member has no salt".to_string()))?
            + marker.len();
        let rest = &frame[start..];
        let end = rest
            .find('"')
            .ok_or_else(|| TinyError::Body("batch member has malformed salt".to_string()))?;
        let salt = &rest[..end];
        if !salts.insert(salt) {
            return Err(TinyError::Body(format!(
                "salt {salt} appears twice in the batch"
            )));
        }
    }
    fit(
        format!(
            r#"{{"type":"order_batch","body":{{"orders":[{}]}}}}"#,
            frames.join(",")
        ),
        MAX_BATCH_BODY_BYTES,
    )
}

pub fn cancel_order_body(
    account: &str,
    market_id: &str,
    order_id: u64,
    salt: u64,
    deadline: u64,
    sig: &str,
) -> Result<String, TinyError> {
    check_lower_hex("account", account, 40)?;
    check_lower_hex("market_id", market_id, 64)?;
    check_lower_hex("sig", sig, 130)?;
    check_nonzero_u64("order_id", order_id)?;
    check_nonzero_u64("salt", salt)?;
    check_nonzero_u64("deadline", deadline)?;
    fit(
        format!(
            r#"{{"type":"cancel_order","body":{{"account":"{account}","market_id":"{market_id}","order_id":"{order_id}","salt":"{salt}","deadline":"{deadline}","sig":"{sig}"}}}}"#
        ),
        MAX_BODY_BYTES,
    )
}

pub fn cancel_orders_body(
    account: &str,
    market_id: &str,
    order_ids: &[u64],
    salt: u64,
    deadline: u64,
    sig: &str,
) -> Result<String, TinyError> {
    check_lower_hex("account", account, 40)?;
    check_lower_hex("market_id", market_id, 64)?;
    check_lower_hex("sig", sig, 130)?;
    if order_ids.is_empty() || order_ids.len() > 16 {
        return Err(TinyError::Body(
            "a cancel batch takes 1 to 16 order ids".to_string(),
        ));
    }
    let mut seen = HashSet::with_capacity(order_ids.len());
    let mut rendered = Vec::with_capacity(order_ids.len());
    for &id in order_ids {
        check_nonzero_u64("order_ids[]", id)?;
        if !seen.insert(id) {
            return Err(TinyError::Body("order ids must be distinct".to_string()));
        }
        rendered.push(format!(r#""{id}""#));
    }
    check_nonzero_u64("salt", salt)?;
    check_nonzero_u64("deadline", deadline)?;
    fit(
        format!(
            r#"{{"type":"cancel_orders","body":{{"account":"{account}","market_id":"{market_id}","order_ids":[{}],"salt":"{salt}","deadline":"{deadline}","sig":"{sig}"}}}}"#,
            rendered.join(",")
        ),
        MAX_BODY_BYTES,
    )
}

pub fn cancel_market_body(
    account: &str,
    market_id: &str,
    side: Option<Side>,
    salt: u64,
    deadline: u64,
    sig: &str,
) -> Result<String, TinyError> {
    check_lower_hex("account", account, 40)?;
    check_lower_hex("market_id", market_id, 64)?;
    check_lower_hex("sig", sig, 130)?;
    check_nonzero_u64("salt", salt)?;
    check_nonzero_u64("deadline", deadline)?;
    fit(
        format!(
            r#"{{"type":"cancel_market","body":{{"account":"{account}","market_id":"{market_id}","side":{},"salt":"{salt}","deadline":"{deadline}","sig":"{sig}"}}}}"#,
            side_or_null(side)
        ),
        MAX_BODY_BYTES,
    )
}

pub fn cancel_all_body(
    account: &str,
    side: Option<Side>,
    salt: u64,
    deadline: u64,
    sig: &str,
) -> Result<String, TinyError> {
    check_lower_hex("account", account, 40)?;
    check_lower_hex("sig", sig, 130)?;
    check_nonzero_u64("salt", salt)?;
    check_nonzero_u64("deadline", deadline)?;
    fit(
        format!(
            r#"{{"type":"cancel_all","body":{{"account":"{account}","side":{},"salt":"{salt}","deadline":"{deadline}","sig":"{sig}"}}}}"#,
            side_or_null(side)
        ),
        MAX_BODY_BYTES,
    )
}

pub fn heartbeat_body(account: &str, salt: u64) -> Result<String, TinyError> {
    check_lower_hex("account", account, 40)?;
    check_nonzero_u64("salt", salt)?;
    fit(
        format!(r#"{{"type":"heartbeat","body":{{"salt":"{salt}","account":"{account}"}}}}"#),
        MAX_BODY_BYTES,
    )
}

pub fn set_heartbeat_window_body(
    account: &str,
    salt: u64,
    window_ms: u32,
    consent: Option<(u64, &str)>,
) -> Result<String, TinyError> {
    check_lower_hex("account", account, 40)?;
    check_nonzero_u64("salt", salt)?;
    if !(window_ms == 0 || (3_000..=600_000).contains(&window_ms)) {
        return Err(TinyError::Body(
            "window_ms must be 0 or 3000 to 600000".to_string(),
        ));
    }
    let consent_json = match (window_ms, consent) {
        (0, None) => "null".to_string(),
        (0, Some(_)) => {
            return Err(TinyError::Body(
                "a disarm (window_ms 0) carries consent null".to_string(),
            ));
        }
        (_, None) => {
            return Err(TinyError::Body("arming a window needs consent".to_string()));
        }
        (_, Some((deadline, sig))) => {
            check_nonzero_u64("consent.deadline", deadline)?;
            check_lower_hex("sig", sig, 130)?;
            format!(r#"{{"deadline":"{deadline}","sig":"{sig}"}}"#)
        }
    };
    fit(
        format!(
            r#"{{"type":"set_heartbeat_window","body":{{"salt":"{salt}","account":"{account}","window_ms":{window_ms},"consent":{consent_json}}}}}"#
        ),
        MAX_BODY_BYTES,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_doc_bodies_match_byte_for_byte() {
        let order = new_order_body(
            &OrderBodyFields {
                account: "0x1a642f0e3c3af545e7acbd38b07251b3990914f1",
                market_id: "0x1dc12646cf5dd73c1647baa714b5f21a393a14e43d41536c7089c66e8ed39065",
                side: Side::Buy,
                reduce_only: false,
                price: 410_000,
                amount: 5_000_000,
                kind: Kind::Gtc,
                salt: 1_797_970_611_185_000_000,
                deadline: 0,
            },
            "0x97fe83afcac2d3ae4bd62ab488baccdad35aa0da0147a236acdd6b68e93836e64af966d66571cdbd8e189e74b11aeadde9c5b536327d862c2752b44aa41d9e9a1b",
        )
        .unwrap();
        assert_eq!(
            order,
            r#"{"type":"new_order","body":{"kind":"gtc","order":{"account":"0x1a642f0e3c3af545e7acbd38b07251b3990914f1","market_id":"0x1dc12646cf5dd73c1647baa714b5f21a393a14e43d41536c7089c66e8ed39065","side":"buy","reduce_only":false,"price":410000,"amount":"5000000","salt":"1797970611185000000","deadline":"0"},"sig":"0x97fe83afcac2d3ae4bd62ab488baccdad35aa0da0147a236acdd6b68e93836e64af966d66571cdbd8e189e74b11aeadde9c5b536327d862c2752b44aa41d9e9a1b"}}"#
        );

        let cancel = cancel_order_body(
            "0x1a642f0e3c3af545e7acbd38b07251b3990914f1",
            "0x1dc12646cf5dd73c1647baa714b5f21a393a14e43d41536c7089c66e8ed39065",
            281_474_976_710_663,
            1_797_970_611_185_000_001,
            1_797_970_731,
            "0x4dc663d360241ef25209784b946fe02fd86a29d09c46e78f8cebadb82702b3c037a7d7aee3abcfe945c7710500d5bb341e677b5f0ab5d3b7c437f5358414d6f11b",
        )
        .unwrap();
        assert_eq!(
            cancel,
            r#"{"type":"cancel_order","body":{"account":"0x1a642f0e3c3af545e7acbd38b07251b3990914f1","market_id":"0x1dc12646cf5dd73c1647baa714b5f21a393a14e43d41536c7089c66e8ed39065","order_id":"281474976710663","salt":"1797970611185000001","deadline":"1797970731","sig":"0x4dc663d360241ef25209784b946fe02fd86a29d09c46e78f8cebadb82702b3c037a7d7aee3abcfe945c7710500d5bb341e677b5f0ab5d3b7c437f5358414d6f11b"}}"#
        );

        assert_eq!(
            heartbeat_body("0x7377d554604e4d1cbe2f096fd7c2c6fa80033557", 8).unwrap(),
            r#"{"type":"heartbeat","body":{"salt":"8","account":"0x7377d554604e4d1cbe2f096fd7c2c6fa80033557"}}"#
        );
        assert_eq!(
            set_heartbeat_window_body("0x7377d554604e4d1cbe2f096fd7c2c6fa80033557", 9, 0, None)
                .unwrap(),
            r#"{"type":"set_heartbeat_window","body":{"salt":"9","account":"0x7377d554604e4d1cbe2f096fd7c2c6fa80033557","window_ms":0,"consent":null}}"#
        );
    }
}
