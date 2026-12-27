//! Object-safe async execution venue boundary (`PaperVenue`, `TinyLiveVenue`, `ReplayVenue`).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use crate::types::{BookTop, ExecutionEvent, MarketWindow, OrderIntent, PositionSnapshot};

/// Boxed `Send` future alias used to keep [`ExecutionVenue`] object-safe with zero extra crates.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Abstract execution boundary unifying Paper, Live, and Replay venues.
pub trait ExecutionVenue: Send {
    fn mode_name(&self) -> &'static str;

    fn positions(&self) -> &HashMap<String, PositionSnapshot>;

    fn mark_stop_sent(&mut self, market_id: &str);

    fn submit<'a>(
        &'a mut self,
        intent: &'a OrderIntent,
        window: &'a MarketWindow,
        book: BookTop,
    ) -> BoxFuture<'a, Result<(), String>>;

    fn poll_events<'a>(
        &'a mut self,
        now_ms: u64,
        spots_by_market: &'a HashMap<String, f64>,
        windows: &'a HashMap<String, MarketWindow>,
    ) -> BoxFuture<'a, Vec<ExecutionEvent>>;

    fn sync_equity<'a>(&'a mut self) -> BoxFuture<'a, Option<f64>>;

    fn cancel_all<'a>(&'a mut self) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { Ok(()) })
    }

    fn shutdown<'a>(&'a mut self) -> BoxFuture<'a, ()>;
}
