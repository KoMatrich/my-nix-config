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
///   out_tokens  output tokens (the upstream's usage figure, else streamed chunks);
///               est_reqs counts the calls that had to be estimated
///   in_tokens   prompt tokens, as reported by the upstream
///   gen_tokens / gen_ms  tokens and time of the streaming part only (first to last
///               chunk): the model's own speed
///   ttft_ms / ttft_n     summed wait from sending the request to the first output,
///               and the number of calls that had one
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
    pub out_tokens: u64,
    pub in_tokens: u64,
    pub est_reqs: u64,
    pub gen_tokens: u64,
    pub gen_ms: u64,
    pub ttft_ms: u64,
    pub ttft_n: u64,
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

/// A call in progress: is it queued, waiting for the model, or producing output?
/// Never carries the prompt, the reply or the API key.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ActiveCall {
    pub key: String,
    pub model: Option<String>,
    /// `queued`, `waiting` (sent, nothing back yet) or `streaming`.
    pub state: String,
    pub age_ms: u64,
    pub retries: u32,
    /// Output tokens so far (chunks until the upstream reports usage).
    pub tokens: u64,
    pub bytes: u64,
    /// Time since the last output; before the first output, since the request was sent.
    pub silent_ms: u64,
}

/// Output chunks per second, over the last 10 s and the last minute.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Rate {
    pub now: f64,
    pub last60s: f64,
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
    pub active: Vec<ActiveCall>,
    pub rate: Rate,
    pub upstream: String,
    pub listen: String,
}
