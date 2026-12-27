//! Lock-free atomic salt counter for Tiny orders and cancels.
//!
//! Uses `AtomicU64` compare-and-swap (`fetch_update`) and `fetch_max` — zero `Mutex`.

use std::sync::atomic::{AtomicU64, Ordering};

pub struct SaltCounter {
    last: AtomicU64,
}

impl SaltCounter {
    /// Creates an unseeded counter that seeds from `now_ms * 1_000_000` on first `next()`.
    pub const fn new() -> Self {
        Self {
            last: AtomicU64::new(0),
        }
    }

    /// Creates a counter starting at an explicit `start` value (the next salt will be `start + 1`).
    pub const fn with_start(start: u64) -> Self {
        Self {
            last: AtomicU64::new(start),
        }
    }

    /// Returns the newest salt handed out, or `None` before the first call.
    pub fn last(&self) -> Option<u64> {
        let v = self.last.load(Ordering::Acquire);
        if v == 0 { None } else { Some(v) }
    }

    /// Lock-free strictly monotonic next salt.
    pub fn next(&self, now_ms: u64) -> Result<u64, String> {
        let seed = now_ms.saturating_mul(1_000_000);
        let mut out = 0_u64;
        self.last
            .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                let base = if cur == 0 { seed } else { cur };
                let next = base.checked_add(1)?;
                out = next;
                Some(next)
            })
            .map_err(|_| "salt counter overflowed u64::MAX".to_string())?;
        Ok(out)
    }

    /// Raises the counter to at least `mark` after a `salt_too_old` refusal.
    pub fn raise(&self, mark: u64) {
        self.last.fetch_max(mark, Ordering::AcqRel);
    }
}

impl Default for SaltCounter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_and_raise_are_lock_free() {
        let c = SaltCounter::new();
        assert_eq!(c.last(), None);
        let a = c.next(1_700_000_000_000).unwrap();
        let b = c.next(1_700_000_000_000).unwrap();
        assert_eq!(a, 1_700_000_000_000_000_001);
        assert_eq!(b, a + 1);
        c.raise(a + 100);
        let d = c.next(0).unwrap();
        assert_eq!(d, a + 101);
        c.raise(10); // smaller mark does not lower counter
        assert_eq!(c.last(), Some(d));
    }
}
