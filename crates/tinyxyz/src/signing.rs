//! EIP-712 order & cancel signing for Tiny Exchange (`TinyExchange` & `TinyAuthDomain`).
//!
//! Verified byte-for-byte against Tiny's official documentation test vectors.

use alloy_primitives::{Address, B256, U256, address, keccak256};
use alloy_signer::{Signer, SignerSync};
use alloy_signer_local::PrivateKeySigner;
use alloy_sol_types::{Eip712Domain, SolStruct, sol};
use std::str::FromStr;

use crate::errors::TinyError;
use crate::units::{Kind, Side};

pub const CHAIN_ID: u64 = 143;
pub const EXCHANGE_CONTRACT: Address = address!("77777777777777332DE776De0D510de0706F6aA3");

sol! {
    struct Order {
        address wallet;
        address account;
        bytes32 marketId;
        uint8 side;
        bool reduceOnly;
        uint256 price;
        uint256 amount;
        bytes32 metadata;
        bytes32 salt;
        uint256 deadline;
    }

    struct Cancel {
        address wallet;
        address account;
        uint8 verb;
        bytes32 marketId;
        uint8 side;
        bytes32 orderId;
        bytes32 orderIds;
        uint32 windowMs;
        bytes32 salt;
        uint256 deadline;
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SigningIdentity {
    pub account: Address,
    pub wallet: Address,
}

#[derive(Debug, Clone)]
pub struct OrderTerms {
    pub market_id: B256,
    pub side: Side,
    pub reduce_only: bool,
    pub price: u32,
    pub amount: u64,
    pub kind: Kind,
    pub salt: u64,
    pub deadline: u64,
}

#[derive(Debug, Clone)]
pub enum CancelTerms {
    CancelOrder {
        market_id: B256,
        order_id: u64,
        salt: u64,
        deadline: u64,
    },
    CancelOrders {
        market_id: B256,
        order_ids: Vec<u64>,
        salt: u64,
        deadline: u64,
    },
    CancelMarket {
        market_id: B256,
        side: Option<Side>,
        salt: u64,
        deadline: u64,
    },
    CancelAll {
        side: Option<Side>,
        salt: u64,
        deadline: u64,
    },
    HeartbeatWindow {
        window_ms: u32,
        salt: u64,
        deadline: u64,
    },
}

pub fn order_domain() -> Eip712Domain {
    order_domain_for(CHAIN_ID)
}

pub fn order_domain_for(chain_id: u64) -> Eip712Domain {
    alloy_sol_types::eip712_domain! {
        name: "TinyExchange",
        version: "1",
        chain_id: chain_id,
        verifying_contract: EXCHANGE_CONTRACT,
    }
}

pub fn cancel_domain() -> Eip712Domain {
    cancel_domain_for(CHAIN_ID)
}

pub fn cancel_domain_for(chain_id: u64) -> Eip712Domain {
    let venue_salt = keccak256("tiny".as_bytes());
    alloy_sol_types::eip712_domain! {
        name: "TinyAuthDomain",
        version: "1",
        chain_id: chain_id,
        salt: venue_salt,
    }
}

pub fn signer_from_private_key(key: &str) -> Result<PrivateKeySigner, TinyError> {
    let trimmed = key.trim();
    let hex_key = trimmed.strip_prefix("0x").unwrap_or(trimmed);
    if hex_key.len() != 64 || !hex_key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(TinyError::Config(
            "TINY_SIGNER_KEY must be 32 bytes of hex".to_string(),
        ));
    }
    PrivateKeySigner::from_str(&format!("0x{hex_key}"))
        .map_err(|e| TinyError::Config(format!("invalid TINY_SIGNER_KEY: {e}")))
}

fn word_u64(v: u64) -> B256 {
    B256::from(U256::from(v))
}

fn kind_metadata(kind: Kind) -> B256 {
    keccak256(kind.as_str().as_bytes())
}

fn order_ids_hash(order_ids: &[u64]) -> B256 {
    if order_ids.is_empty() {
        return B256::ZERO;
    }
    let mut sorted = order_ids.to_vec();
    sorted.sort_unstable();
    let mut buf = Vec::with_capacity(sorted.len() * 32);
    for id in sorted {
        buf.extend_from_slice(word_u64(id).as_slice());
    }
    keccak256(&buf)
}

const fn cancel_side_code(side: Option<Side>) -> u8 {
    match side {
        None => 0,
        Some(Side::Buy) => 1,
        Some(Side::Sell) => 2,
    }
}

fn format_sig(bytes: [u8; 65]) -> Result<String, TinyError> {
    let v = bytes[64];
    if v != 27 && v != 28 {
        return Err(TinyError::Signing(format!(
            "signature v must be 27 or 28 (0x1b/0x1c), got {v}"
        )));
    }
    Ok(format!("0x{}", hex::encode(bytes)))
}

fn build_order_hash(id: SigningIdentity, o: &OrderTerms, chain_id: u64) -> B256 {
    let msg = Order {
        wallet: id.wallet,
        account: id.account,
        marketId: o.market_id,
        side: match o.side {
            Side::Buy => 0,
            Side::Sell => 1,
        },
        reduceOnly: o.reduce_only,
        price: U256::from(o.price),
        amount: U256::from(o.amount),
        metadata: kind_metadata(o.kind),
        salt: word_u64(o.salt),
        deadline: U256::from(o.deadline),
    };
    msg.eip712_signing_hash(&order_domain_for(chain_id))
}

/// Signs a Tiny `Order` synchronously (native secp256k1, sub-millisecond).
pub fn sign_order(
    signer: &PrivateKeySigner,
    id: SigningIdentity,
    o: &OrderTerms,
) -> Result<String, TinyError> {
    let hash = build_order_hash(id, o, CHAIN_ID);
    let sig = signer
        .sign_hash_sync(&hash)
        .map_err(|e| TinyError::Signing(format!("order sign failed: {e}")))?;
    format_sig(sig.as_bytes())
}

/// Signs a Tiny `Order` asynchronously using any `alloy_signer::Signer`
/// (supports local keys, AWS/GCP KMS, Ledger/Trezor, or MPC signers).
pub async fn sign_order_async(
    signer: &(dyn Signer + Send + Sync),
    id: SigningIdentity,
    o: &OrderTerms,
    chain_id: u64,
) -> Result<String, TinyError> {
    let hash = build_order_hash(id, o, chain_id);
    let sig = signer
        .sign_hash(&hash)
        .await
        .map_err(|e| TinyError::Signing(format!("order sign failed: {e}")))?;
    format_sig(sig.as_bytes())
}

fn build_cancel_hash(id: SigningIdentity, c: &CancelTerms, chain_id: u64) -> B256 {
    let mut msg = Cancel {
        wallet: id.wallet,
        account: id.account,
        verb: 0,
        marketId: B256::ZERO,
        side: 0,
        orderId: B256::ZERO,
        orderIds: B256::ZERO,
        windowMs: 0,
        salt: B256::ZERO,
        deadline: U256::ZERO,
    };
    match c {
        CancelTerms::CancelOrder {
            market_id,
            order_id,
            salt,
            deadline,
        } => {
            msg.verb = 1;
            msg.marketId = *market_id;
            msg.orderId = word_u64(*order_id);
            msg.salt = word_u64(*salt);
            msg.deadline = U256::from(*deadline);
        }
        CancelTerms::CancelOrders {
            market_id,
            order_ids,
            salt,
            deadline,
        } => {
            msg.verb = 2;
            msg.marketId = *market_id;
            msg.orderIds = order_ids_hash(order_ids);
            msg.salt = word_u64(*salt);
            msg.deadline = U256::from(*deadline);
        }
        CancelTerms::CancelMarket {
            market_id,
            side,
            salt,
            deadline,
        } => {
            msg.verb = 3;
            msg.marketId = *market_id;
            msg.side = cancel_side_code(*side);
            msg.salt = word_u64(*salt);
            msg.deadline = U256::from(*deadline);
        }
        CancelTerms::CancelAll {
            side,
            salt,
            deadline,
        } => {
            msg.verb = 4;
            msg.side = cancel_side_code(*side);
            msg.salt = word_u64(*salt);
            msg.deadline = U256::from(*deadline);
        }
        CancelTerms::HeartbeatWindow {
            window_ms,
            salt,
            deadline,
        } => {
            msg.verb = 5;
            msg.windowMs = *window_ms;
            msg.salt = word_u64(*salt);
            msg.deadline = U256::from(*deadline);
        }
    }
    msg.eip712_signing_hash(&cancel_domain_for(chain_id))
}

/// Signs a Tiny `Cancel` (or heartbeat window consent) synchronously.
pub fn sign_cancel(
    signer: &PrivateKeySigner,
    id: SigningIdentity,
    c: &CancelTerms,
) -> Result<String, TinyError> {
    let hash = build_cancel_hash(id, c, CHAIN_ID);
    let sig = signer
        .sign_hash_sync(&hash)
        .map_err(|e| TinyError::Signing(format!("cancel sign failed: {e}")))?;
    format_sig(sig.as_bytes())
}

/// Signs a Tiny `Cancel` (or heartbeat window consent) asynchronously using any `alloy_signer::Signer`.
pub async fn sign_cancel_async(
    signer: &(dyn Signer + Send + Sync),
    id: SigningIdentity,
    c: &CancelTerms,
    chain_id: u64,
) -> Result<String, TinyError> {
    let hash = build_cancel_hash(id, c, chain_id);
    let sig = signer
        .sign_hash(&hash)
        .await
        .map_err(|e| TinyError::Signing(format!("cancel sign failed: {e}")))?;
    format_sig(sig.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_eip712_order_and_cancel_vectors_match_byte_for_byte() {
        let key = format!("0x{}", "01".repeat(32));
        let signer = signer_from_private_key(&key).unwrap();
        assert_eq!(
            format!("{:#x}", signer.address()),
            "0x1a642f0e3c3af545e7acbd38b07251b3990914f1"
        );
        let wallet = Address::from_str(&format!("0x{}", "22".repeat(20))).unwrap();
        let market =
            B256::from_str("0x1dc12646cf5dd73c1647baa714b5f21a393a14e43d41536c7089c66e8ed39065")
                .unwrap();
        let id = SigningIdentity {
            account: signer.address(),
            wallet,
        };

        let order_sig = sign_order(
            &signer,
            id,
            &OrderTerms {
                market_id: market,
                side: Side::Buy,
                reduce_only: false,
                price: 410_000,
                amount: 5_000_000,
                kind: Kind::Gtc,
                salt: 1_797_970_611_185_000_000,
                deadline: 0,
            },
        )
        .unwrap();
        assert_eq!(
            order_sig,
            "0x97fe83afcac2d3ae4bd62ab488baccdad35aa0da0147a236acdd6b68e93836e64af966d66571cdbd8e189e74b11aeadde9c5b536327d862c2752b44aa41d9e9a1b"
        );

        let cancel_sig = sign_cancel(
            &signer,
            id,
            &CancelTerms::CancelOrder {
                market_id: market,
                order_id: 281_474_976_710_663,
                salt: 1_797_970_611_185_000_001,
                deadline: 1_797_970_731,
            },
        )
        .unwrap();
        assert_eq!(
            cancel_sig,
            "0x4dc663d360241ef25209784b946fe02fd86a29d09c46e78f8cebadb82702b3c037a7d7aee3abcfe945c7710500d5bb341e677b5f0ab5d3b7c437f5358414d6f11b"
        );
    }
}
