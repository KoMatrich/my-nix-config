//! The OCR module's snapshot (control socket, TUI, `llm status`).

use serde::{Deserialize, Serialize};

use crate::engine::{Device, EngineView};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JobView {
    pub id: u64,
    /// `image` or `pdf`
    pub kind: String,
    /// File name only; the directory is nobody's business but yours.
    pub name: String,
    /// `queued` or `running`
    pub state: String,
    pub pages_done: usize,
    pub pages_total: usize,
    pub age_ms: u64,
    pub run_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecentView {
    pub name: String,
    pub kind: String,
    /// `ok`, `failed` or `cancelled`
    pub outcome: String,
    pub ms: u64,
    pub device: Option<Device>,
    pub chars: usize,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Totals {
    pub done: u64,
    pub failed: u64,
    pub cancelled: u64,
    /// Pictures run through the engine (a PDF page counts as one).
    pub runs: u64,
    pub gpu_runs: u64,
    pub cpu_runs: u64,
    pub busy_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelView {
    pub ready: bool,
    pub file: Option<String>,
    /// `downloading` or `verifying`
    pub what: Option<String>,
    pub done: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Snapshot {
    /// `idle` (engine off), `loading`, `ready` (engine up, no work) or `busy`.
    pub phase: String,
    pub engine: EngineView,
    pub concurrency: usize,
    pub running: usize,
    pub queued: usize,
    pub max_queue: usize,
    pub jobs: Vec<JobView>,
    pub totals: Totals,
    pub recent: Vec<RecentView>,
    pub model: ModelView,
    pub idle_secs: u64,
    pub device_pref: String,
    pub threads: usize,
}
