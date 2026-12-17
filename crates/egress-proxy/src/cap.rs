//! The cap on connections served at once.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Counts running handlers against a maximum.
#[derive(Debug)]
pub struct ConnectionLimit {
    max: usize,
    running: AtomicUsize,
}

/// A place in the cap. Dropping it, including while unwinding from a
/// panic, gives the place back.
#[derive(Debug)]
pub struct Slot {
    limit: Arc<ConnectionLimit>,
}

impl ConnectionLimit {
    pub fn new(max: usize) -> Arc<Self> {
        Arc::new(Self {
            max,
            running: AtomicUsize::new(0),
        })
    }

    pub fn max(&self) -> usize {
        self.max
    }

    pub fn running(&self) -> usize {
        self.running.load(Ordering::SeqCst)
    }

    /// Take a place, or `None` if `max` handlers are already running.
    pub fn try_acquire(self: &Arc<Self>) -> Option<Slot> {
        self.running
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < self.max).then_some(n + 1)
            })
            .ok()
            .map(|_| Slot {
                limit: Arc::clone(self),
            })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.limit.running.fetch_sub(1, Ordering::SeqCst);
    }
}
