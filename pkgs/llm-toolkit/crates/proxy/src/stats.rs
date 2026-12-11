//! Counters for the TUI: totals since start plus per-minute buckets for the
//! last hour. In memory only; a restart resets them.

use std::sync::Mutex;
use std::time::Instant;

use llm_core::fmt::now_ms;

use crate::model::{Counts, Minute};

const QUEUED_MS: u64 = 100;
const BUCKET_MS: u64 = 60_000;
pub const BUCKETS: usize = 60;

/// How a gated call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    ClientAbort,
    LeftQueue,
    QueueTimeout,
    UpstreamUnreachable,
    UpstreamError,
    IdleTimeout,
    MaxDuration,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::ClientAbort => "client-abort",
            Outcome::LeftQueue => "left-queue",
            Outcome::QueueTimeout => "queue-timeout",
            Outcome::UpstreamUnreachable => "upstream-unreachable",
            Outcome::UpstreamError => "upstream-error",
            Outcome::IdleTimeout => "idle-timeout",
            Outcome::MaxDuration => "max-duration",
        }
    }
}

struct Inner {
    total: Counts,
    /// Ring of (minute id, counts); a slot is reused once its id is stale.
    ring: [(u64, Counts); BUCKETS],
}

pub struct Stats {
    pub started_at: u64,
    started: Instant,
    inner: Mutex<Inner>,
}

impl Default for Stats {
    fn default() -> Self {
        Stats::new()
    }
}

impl Stats {
    pub fn new() -> Self {
        Stats {
            started_at: now_ms(),
            started: Instant::now(),
            inner: Mutex::new(Inner {
                total: Counts::default(),
                ring: std::array::from_fn(|_| (u64::MAX, Counts::default())),
            }),
        }
    }

    pub fn uptime_s(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// Applies `f` to the totals and to the current minute's bucket.
    fn add(&self, f: impl Fn(&mut Counts)) {
        let id = now_ms() / BUCKET_MS;
        let mut inner = self.inner.lock().unwrap();
        f(&mut inner.total);
        let slot = &mut inner.ring[(id % BUCKETS as u64) as usize];
        if slot.0 != id {
            *slot = (id, Counts::default());
        }
        f(&mut slot.1);
    }

    /// The upstream refused with max_parallel_requests (and the proxy will retry).
    pub fn rejected(&self) {
        self.add(|c| c.rejected += 1);
    }

    pub fn done(&self, outcome: Outcome, status: Option<u16>, queue_ms: u64, retries: u32) {
        self.add(|c| {
            c.requests += 1;
            if queue_ms >= QUEUED_MS {
                c.queued += 1;
            }
            c.wait_ms += queue_ms;
            c.max_wait_ms = c.max_wait_ms.max(queue_ms);
            if retries > 0 {
                c.hit_limit += 1;
            }
            match outcome {
                Outcome::Ok => {
                    if status.is_some_and(|s| s >= 400) {
                        c.http_errors += 1;
                    }
                }
                Outcome::ClientAbort | Outcome::LeftQueue => c.aborted += 1,
                _ => c.failed += 1,
            }
        });
    }

    pub fn snapshot(&self) -> (Counts, Vec<Minute>) {
        let now_id = now_ms() / BUCKET_MS;
        let inner = self.inner.lock().unwrap();
        let minutes = (0..BUCKETS as u64)
            .map(|i| {
                let id = now_id + 1 + i - BUCKETS as u64;
                let slot = &inner.ring[(id % BUCKETS as u64) as usize];
                Minute {
                    t: id * BUCKET_MS,
                    counts: if slot.0 == id { slot.1.clone() } else { Counts::default() },
                }
            })
            .collect();
        (inner.total.clone(), minutes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn done_classifies_outcomes() {
        let s = Stats::new();
        s.done(Outcome::Ok, Some(200), 0, 0);
        s.done(Outcome::Ok, Some(429), 250, 2);
        s.done(Outcome::LeftQueue, None, 40, 0);
        s.done(Outcome::QueueTimeout, None, 900, 0);
        s.rejected();
        let (t, minutes) = s.snapshot();
        assert_eq!(t.requests, 4);
        assert_eq!(t.queued, 2, "250 ms and 900 ms count as waiting, 40 ms does not");
        assert_eq!(t.http_errors, 1);
        assert_eq!(t.hit_limit, 1);
        assert_eq!(t.aborted, 1);
        assert_eq!(t.failed, 1);
        assert_eq!(t.rejected, 1);
        assert_eq!(t.max_wait_ms, 900);
        assert_eq!(minutes.len(), BUCKETS);
        assert_eq!(minutes.iter().map(|m| m.counts.requests).sum::<u64>(), 4);
    }
}
