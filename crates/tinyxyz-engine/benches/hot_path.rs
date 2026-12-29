#![allow(clippy::unwrap_used)]

use alloy_primitives::{Address, B256};
use criterion::{Criterion, black_box, criterion_group, criterion_main};
use std::str::FromStr;
use tinyxyz::fees::FeeTerms;
use tinyxyz::orderbook::{OrderBook, PriceChange};
use tinyxyz::signing::{OrderTerms, SigningIdentity, sign_order, signer_from_private_key};
use tinyxyz_engine::prelude::*;

fn bench_orderbook_delta(c: &mut Criterion) {
    let mut ob =
        OrderBook::new("0x1dc12646cf5dd73c1647baa714b5f21a393a14e43d41536c7089c66e8ed39065");
    let seed: Vec<PriceChange> = (0..20)
        .flat_map(|i| {
            [
                PriceChange {
                    side: Side::Buy,
                    price: 400_000 + i * 1_000,
                    size: "10000000".to_string(),
                    orders: 2,
                },
                PriceChange {
                    side: Side::Sell,
                    price: 520_000 + i * 1_000,
                    size: "10000000".to_string(),
                    orders: 2,
                },
            ]
        })
        .collect();
    ob.apply(&seed, None, None);

    let delta = [
        PriceChange {
            side: Side::Buy,
            price: 419_000,
            size: "12500000".to_string(),
            orders: 3,
        },
        PriceChange {
            side: Side::Sell,
            price: 520_000,
            size: "8500000".to_string(),
            orders: 1,
        },
    ];

    c.bench_function("orderbook_apply_2_deltas_and_bbo", |b| {
        b.iter(|| {
            ob.apply(black_box(&delta), None, None);
            black_box((ob.best_bid(), ob.best_ask()))
        });
    });
}

fn bench_eip712_signing(c: &mut Criterion) {
    let key = format!("0x{}", "01".repeat(32));
    let signer = signer_from_private_key(&key).expect("test signer");
    let id = SigningIdentity {
        account: signer.address(),
        wallet: Address::from_str("0x1a642f0e3c3af545e7acbd38b07251b3990914f1").expect("wallet"),
    };
    let terms = OrderTerms {
        market_id: B256::from_str(
            "0x1dc12646cf5dd73c1647baa714b5f21a393a14e43d41536c7089c66e8ed39065",
        )
        .expect("market_id"),
        side: Side::Buy,
        reduce_only: false,
        price: 640_000,
        amount: 3_000_000,
        kind: Kind::Ioc,
        salt: 1_798_300_000_000_000_001,
        deadline: 1_798_300_300,
    };

    c.bench_function("eip712_sign_order_secp256k1", |b| {
        b.iter(|| black_box(sign_order(&signer, id, black_box(&terms)).expect("sign")));
    });
}

fn bench_strategy_plus_risk(c: &mut Criterion) {
    let mut strat = FavoriteStrategy::new(FavoriteConfig::default());
    let risk = PortfolioRiskGuard::new(RiskConfig::default());
    let window = MarketWindow {
        market_id: "0x1dc12646cf5dd73c1647baa714b5f21a393a14e43d41536c7089c66e8ed39065".into(),
        slug: "btc-15m-bench".into(),
        asset: AssetId::Btc,
        window_start_ms: 0,
        close_ms: 900_000,
        strike: Some(90_000.0),
        tick_size: 1_000,
        fee_terms: FeeTerms {
            fee_rate_bps: 250,
            fee_exponent: 1,
        },
    };
    let signal = SignalTick {
        spot: 90_150.0,
        spot_ts_ms: 660_000,
        pyth_price: Some(90_150.0),
        binance_mid: Some(90_152.0),
        binance_drift_bps: Some(1.2),
    };
    let view = MarketView {
        now_ms: 660_000,
        window: &window,
        book: BookTop {
            best_yes_bid: Some(630_000),
            best_yes_ask: Some(650_000),
        },
        signal: &signal,
        sigma_per_sqrt_sec: 0.00012,
        position: None,
        has_traded: false,
    };

    c.bench_function("favorite15m_on_tick_plus_risk_guard", |b| {
        b.iter(|| {
            let intents = strat.on_tick(black_box(&view));
            for intent in &intents {
                black_box(risk.check_intent(intent, 660_000, 0));
            }
            black_box(intents)
        });
    });
}

criterion_group!(
    benches,
    bench_orderbook_delta,
    bench_eip712_signing,
    bench_strategy_plus_risk
);
criterion_main!(benches);
