//! The control-socket protocol: one JSON object per line, in both directions.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// One snapshot of every module.
    Snapshot,
    /// A stream of snapshots, one line every `interval_ms` (default 1000),
    /// until the client closes the connection.
    Subscribe { interval_ms: Option<u64> },
    /// Run a module method (an OCR job, ...). The call is cancelled if the
    /// client closes the connection before the reply.
    Call { module: String, method: String, #[serde(default)] params: Value },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub version: String,
    pub uptime_s: u64,
    /// Module name -> that module's own snapshot (see the module's `model`).
    pub modules: BTreeMap<String, Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Reply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<Snapshot>,
}

impl Reply {
    pub fn err(message: impl Into<String>) -> Self {
        Reply { ok: false, error: Some(message.into()), ..Default::default() }
    }
    pub fn result(v: Value) -> Self {
        Reply { ok: true, result: Some(v), ..Default::default() }
    }
    pub fn snapshot(s: Snapshot) -> Self {
        Reply { ok: true, snapshot: Some(s), ..Default::default() }
    }
}
