//! A FIFO counting semaphore per API key whose waiters can leave the queue.
//!
//! tokio's semaphore already hands permits out in arrival order and is
//! cancellation-safe: a waiter that is dropped (the client went away) simply
//! leaves the queue and never takes a permit. What it cannot tell us is who is
//! waiting and for how long, so that is tracked on the side.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::model::KeyStatus;

pub struct KeySlots {
    sem: Arc<Semaphore>,
    inflight: AtomicUsize,
    pub peak_inflight: AtomicUsize,
    pub peak_queued: AtomicUsize,
    next_id: AtomicU64,
    waiters: Mutex<BTreeMap<u64, Instant>>,
}

/// Holds one slot; the slot is free again when this is dropped.
pub struct Permit {
    slots: Arc<KeySlots>,
    _permit: OwnedSemaphorePermit,
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.slots.inflight.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Removes a waiter from the bookkeeping however the wait ends.
struct WaiterGuard<'a> {
    slots: &'a KeySlots,
    id: u64,
}

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        self.slots.waiters.lock().unwrap().remove(&self.id);
    }
}

impl KeySlots {
    pub fn new(n: usize) -> Arc<Self> {
        Arc::new(KeySlots {
            sem: Arc::new(Semaphore::new(n)),
            inflight: AtomicUsize::new(0),
            peak_inflight: AtomicUsize::new(0),
            peak_queued: AtomicUsize::new(0),
            next_id: AtomicU64::new(0),
            waiters: Mutex::new(BTreeMap::new()),
        })
    }

    /// Waits for a slot. Cancellation-safe: dropping the future leaves the queue.
    pub async fn acquire(self: &Arc<Self>) -> Permit {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut w = self.waiters.lock().unwrap();
            w.insert(id, Instant::now());
            self.peak_queued.fetch_max(w.len(), Ordering::Relaxed);
        }
        let _guard = WaiterGuard { slots: self, id };
        let permit = self.sem.clone().acquire_owned().await.expect("semaphore is never closed");
        let now = self.inflight.fetch_add(1, Ordering::Relaxed) + 1;
        self.peak_inflight.fetch_max(now, Ordering::Relaxed);
        Permit { slots: self.clone(), _permit: permit }
    }

    pub fn status(&self) -> KeyStatus {
        let w = self.waiters.lock().unwrap();
        KeyStatus {
            inflight: self.inflight.load(Ordering::Relaxed),
            queued: w.len(),
            oldest_wait_ms: w.values().next().map_or(0, |t| t.elapsed().as_millis() as u64),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn waiters_are_served_in_arrival_order() {
        let slots = KeySlots::new(1);
        let first = slots.acquire().await;
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut joins = Vec::new();
        for i in 0..4 {
            let (s, o) = (slots.clone(), order.clone());
            joins.push(tokio::spawn(async move {
                let _p = s.acquire().await;
                o.lock().unwrap().push(i);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(slots.status().queued, 4);
        drop(first);
        for j in joins {
            j.await.unwrap();
        }
        assert_eq!(*order.lock().unwrap(), vec![0, 1, 2, 3]);
        assert_eq!(slots.status().inflight, 0);
        assert_eq!(slots.peak_queued.load(Ordering::Relaxed), 4);
    }

    #[tokio::test]
    async fn a_waiter_that_leaves_never_takes_a_slot() {
        let slots = KeySlots::new(1);
        let held = slots.acquire().await;
        let s = slots.clone();
        let leaver = tokio::spawn(async move { s.acquire().await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(slots.status().queued, 1);
        leaver.abort();
        let _ = leaver.await;
        assert_eq!(slots.status().queued, 0, "left the queue");
        drop(held);
        let again = tokio::time::timeout(Duration::from_millis(200), slots.acquire()).await;
        assert!(again.is_ok(), "no phantom slot left behind");
    }
}
