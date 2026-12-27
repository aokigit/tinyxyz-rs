//! Fast local aggregated order book backed by `BTreeMap` (O(1) best bid / ask).

use serde::Deserialize;
use std::collections::BTreeMap;

use crate::types::Book;
use crate::units::Side;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    pub price: u32,
    pub size: u64,
    pub orders: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PriceChange {
    pub side: Side,
    pub price: u32,
    pub size: String,
    pub orders: u64,
}

#[derive(Debug, Clone)]
pub struct OrderBook {
    pub market_id: String,
    pub bids: BTreeMap<u32, Level>,
    pub asks: BTreeMap<u32, Level>,
    pub last_trade_price: Option<u32>,
    pub epoch: Option<String>,
    pub update_seq: Option<String>,
}

impl OrderBook {
    pub fn new(market_id: impl Into<String>) -> Self {
        Self {
            market_id: market_id.into(),
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            last_trade_price: None,
            epoch: None,
            update_seq: None,
        }
    }

    pub fn replace(&mut self, book: &Book) {
        self.bids.clear();
        self.asks.clear();
        for l in &book.bids {
            if let Ok(size) = l.size.parse::<u64>() {
                self.bids.insert(
                    l.price,
                    Level {
                        price: l.price,
                        size,
                        orders: l.orders,
                    },
                );
            }
        }
        for l in &book.asks {
            if let Ok(size) = l.size.parse::<u64>() {
                self.asks.insert(
                    l.price,
                    Level {
                        price: l.price,
                        size,
                        orders: l.orders,
                    },
                );
            }
        }
        if book.last_trade_price.is_some() {
            self.last_trade_price = book.last_trade_price;
        }
        self.epoch = book.epoch.clone();
        self.update_seq = book.update_seq.clone();
    }

    pub fn apply(
        &mut self,
        changes: &[PriceChange],
        epoch: Option<String>,
        update_seq: Option<String>,
    ) {
        for c in changes {
            let book_side = match c.side {
                Side::Buy => &mut self.bids,
                Side::Sell => &mut self.asks,
            };
            if let Ok(size) = c.size.parse::<u64>() {
                if size == 0 {
                    book_side.remove(&c.price);
                } else {
                    book_side.insert(
                        c.price,
                        Level {
                            price: c.price,
                            size,
                            orders: c.orders,
                        },
                    );
                }
            }
        }
        if epoch.is_some() {
            self.epoch = epoch;
        }
        if update_seq.is_some() {
            self.update_seq = update_seq;
        }
    }

    pub fn best_bid(&self) -> Option<u32> {
        self.bids.keys().next_back().copied()
    }

    pub fn best_ask(&self) -> Option<u32> {
        self.asks.keys().next().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::BookLevel;

    #[test]
    fn btree_orderbook_tracks_best_levels_and_removals() {
        let mut ob = OrderBook::new("0x01");
        ob.replace(&Book {
            market_id: "0x01".to_string(),
            bids: vec![
                BookLevel {
                    price: 400_000,
                    size: "5000000".to_string(),
                    orders: 1,
                },
                BookLevel {
                    price: 420_000,
                    size: "3000000".to_string(),
                    orders: 1,
                },
            ],
            asks: vec![
                BookLevel {
                    price: 450_000,
                    size: "2000000".to_string(),
                    orders: 1,
                },
                BookLevel {
                    price: 480_000,
                    size: "4000000".to_string(),
                    orders: 1,
                },
            ],
            last_trade_price: Some(430_000),
            timestamp: None,
            epoch: Some("1".to_string()),
            update_seq: Some("1".to_string()),
        });
        assert_eq!(ob.best_bid(), Some(420_000));
        assert_eq!(ob.best_ask(), Some(450_000));

        ob.apply(
            &[PriceChange {
                side: Side::Buy,
                price: 420_000,
                size: "0".to_string(),
                orders: 0,
            }],
            None,
            Some("2".to_string()),
        );
        assert_eq!(ob.best_bid(), Some(400_000));
    }
}
