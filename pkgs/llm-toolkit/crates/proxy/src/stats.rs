//! Counters for the TUI: totals since start plus per-minute buckets for the
//! last hour. In memory only; a restart resets them.

use std::sync::Mutex;
use std::time::Instant;

use llm_core::fmt::now_ms;

use crate::meter::Tokens;
use crate::model::{Counts, Minute, Rate};

const QUEUED_MS: u64 = 100;
const BUCKET_MS: u64 = 60_000;
pub const BUCKETS: usize = 60;
/// Seconds of output history kept for the live tokens/s figure.
const RATE_SECS: usize = 128;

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
    /// Ring of (second, output chunks) for the live rate.
    ring: Mutex<[(u64, u64); RATE_SECS]>,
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
            ring: Mutex::new([(u64::MAX, 0); RATE_SECS]),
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

    /// `n` more output chunks were just streamed to a client.
    pub fn chunks(&self, n: u64) {
        let sec = now_ms() / 1000;
        let mut ring = self.ring.lock().unwrap();
        let slot = &mut ring[(sec % RATE_SECS as u64) as usize];
        if slot.0 != sec {
            *slot = (sec, 0);
        }
        slot.1 += n;
    }

    /// Output chunks per second over the last `secs` complete seconds. Time
    /// before the first output inside that window does not count, so a stream
    /// that started 3 s ago is not averaged down by 7 s of silence before it.
    fn rate_over(&self, secs: u64) -> f64 {
        let now = now_ms() / 1000;
        let ring = self.ring.lock().unwrap();
        let (mut total, mut oldest) = (0u64, 0u64);
        for i in 1..=secs {
            let id = now.saturating_sub(i);
            let slot = ring[(id % RATE_SECS as u64) as usize];
            if slot.0 == id && slot.1 > 0 {
                total += slot.1;
                oldest = i;
            }
        }
        if oldest == 0 { 0.0 } else { total as f64 / oldest as f64 }
    }

    pub fn rate(&self) -> Rate {
        Rate { now: self.rate_over(10), last60s: self.rate_over(60) }
    }

    pub fn done(
        &self,
        outcome: Outcome,
        status: Option<u16>,
        queue_ms: u64,
        retries: u32,
        tokens: Option<&Tokens>,
    ) {
        self.add(|c| {
            if let Some(t) = tokens {
                c.out_tokens += t.out_tokens;
                c.in_tokens += t.in_tokens;
                if t.estimated {
                    c.est_reqs += 1;
                }
                if t.gen_ms > 0 {
                    c.gen_tokens += t.gen_tokens;
                    c.gen_ms += t.gen_ms;
                }
                if t.ttft_ms > 0 {
                    c.ttft_ms += t.ttft_ms;
                    c.ttft_n += 1;
                }
            }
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
        s.done(Outcome::Ok, Some(200), 0, 0, None);
        s.done(Outcome::Ok, Some(429), 250, 2, None);
        s.done(Outcome::LeftQueue, None, 40, 0, None);
        s.done(Outcome::QueueTimeout, None, 900, 0, None);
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

    #[test]
    fn done_adds_token_figures() {
        let s = Stats::new();
        let t = Tokens { out_tokens: 120, in_tokens: 900, estimated: true, ttft_ms: 700, gen_tokens: 119, gen_ms: 5000 };
        s.done(Outcome::Ok, Some(200), 0, 0, Some(&t));
        s.done(Outcome::Ok, Some(200), 0, 0, Some(&Tokens { out_tokens: 4, in_tokens: 10, ..Tokens::default() }));
        let (c, minutes) = s.snapshot();
        assert_eq!((c.out_tokens, c.in_tokens, c.est_reqs), (124, 910, 1));
        assert_eq!((c.gen_tokens, c.gen_ms, c.ttft_ms, c.ttft_n), (119, 5000, 700, 1));
        assert_eq!(minutes.iter().map(|m| m.counts.out_tokens).sum::<u64>(), 124);
    }

    #[test]
    fn rate_counts_complete_seconds_only() {
        let s = Stats::new();
        let sec = now_ms() / 1000;
        {
            let mut ring = s.ring.lock().unwrap();
            for i in 1..=10u64 {
                ring[((sec - i) % RATE_SECS as u64) as usize] = (sec - i, 20);
            }
            ring[((sec - 30) % RATE_SECS as u64) as usize] = (sec - 30, 600);
            ring[((sec - 100) % RATE_SECS as u64) as usize] = (sec - 100, 9999); // too old
            ring[(sec % RATE_SECS as u64) as usize] = (sec, 5000); // the current second is incomplete
        }
        let r = s.rate();
        assert!((r.now - 20.0).abs() < 1e-9, "{}", r.now);
        assert!((r.last60s - (200.0 + 600.0) / 30.0).abs() < 1e-9, "{}", r.last60s);
        // a stream that began 3 s ago is not averaged down by the silence before it
        let fresh = Stats::new();
        {
            let mut ring = fresh.ring.lock().unwrap();
            for i in 1..=3u64 {
                ring[((sec - i) % RATE_SECS as u64) as usize] = (sec - i, 100);
            }
        }
        assert!((fresh.rate().now - 100.0).abs() < 1e-9, "{}", fresh.rate().now);
        assert_eq!(Stats::new().rate().now, 0.0);
        s.chunks(3);
        assert!(s.ring.lock().unwrap().iter().any(|&(id, n)| id == now_ms() / 1000 && n >= 3));
    }
}
