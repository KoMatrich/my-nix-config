//! The proxy's snapshot, as served on the control socket and on
//! `/_gate/stats`. The field names (camelCase) are the ones the old Node
//! `einfra-gate` used, so existing `curl | jq` habits keep working.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Counters, kept both since start and per minute.
///   requests    gated calls that finished (any outcome)
///   queued      of those, calls that waited >= 100 ms for a local slot
///   wait_ms     summed local queue wait (max_wait_ms: the longest single wait)
///   rejected    upstream max_parallel_requests rejections (the proxy retried them)
///   hit_limit   calls that saw at least one such rejection
///   failed      calls that ended in a timeout / upstream error / queue timeout
///   http_errors calls answered with an upstream 4xx/5xx passed through unchanged
///   aborted     calls the client gave up on
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Counts {
    pub requests: u64,
    pub queued: u64,
    pub wait_ms: u64,
    pub max_wait_ms: u64,
    pub rejected: u64,
    pub hit_limit: u64,
    pub failed: u64,
    pub http_errors: u64,
    pub aborted: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Minute {
    /// Start of the minute, ms since the epoch.
    pub t: u64,
    #[serde(flatten)]
    pub counts: Counts,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeyStatus {
    pub inflight: usize,
    pub queued: usize,
    pub oldest_wait_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Peak {
    pub inflight: usize,
    pub queued: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Snapshot {
    pub started_at: u64,
    pub uptime_s: u64,
    pub slots: usize,
    /// Per API key (sha256 prefix, never the key itself).
    pub keys: BTreeMap<String, KeyStatus>,
    pub peak: Peak,
    pub total: Counts,
    /// The last 60 minutes, oldest first.
    pub minutes: Vec<Minute>,
    pub upstream: String,
    pub listen: String,
}
