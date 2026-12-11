//! llm-ocr: on-demand local OCR for images and PDFs.
//!
//! A bounded FIFO queue (default: one job at a time) in front of a
//! `llama-server` running PaddleOCR-VL-1.6 that is started when work arrives
//! and unloaded when it has been idle for a while. Design: docs/LLM-TOOLKIT.md.

pub mod config;
mod engine;
mod model;
pub mod panel;
pub mod pdf;
pub mod prep;
pub mod snap;

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use llm_core::{BoxFuture, Module, Shutdown};
use serde_json::{json, Value};
use tokio::sync::Semaphore;

pub use config::Config;
pub use engine::Device;
pub use panel::panel;

use crate::engine::{Engine, Phase};
use crate::model::Models;
use crate::prep::Prepared;
use crate::snap::{JobView, ModelView, RecentView, Snapshot, Totals};

const RECENT: usize = 12;

struct Live {
    kind: &'static str,
    name: String,
    running: bool,
    pages_done: usize,
    pages_total: usize,
    created: Instant,
    started: Option<Instant>,
}

pub struct Ocr {
    cfg: Arc<Config>,
    engine: Arc<Engine>,
    models: Arc<Models>,
    /// The concurrency cap. tokio's semaphore is FIFO, so jobs (and the pages
    /// of different PDFs) are served in the order they asked.
    sem: Arc<Semaphore>,
    waiting: AtomicUsize,
    next_id: AtomicU64,
    live: Mutex<BTreeMap<u64, Live>>,
    recent: Mutex<VecDeque<RecentView>>,
    totals: Mutex<Totals>,
}

/// One user-visible job. Dropping it unfinished (the caller went away) counts
/// as cancelled, so the TUI never keeps a ghost.
struct Job {
    ocr: Arc<Ocr>,
    id: u64,
    kind: &'static str,
    name: String,
    t0: Instant,
    device: Option<Device>,
    outcome: Option<(&'static str, Option<String>, usize)>,
}

impl Job {
    fn finish(&mut self, outcome: &'static str, error: Option<String>, chars: usize) {
        self.outcome = Some((outcome, error, chars));
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.ocr.live.lock().unwrap().remove(&self.id);
        let (outcome, error, chars) = self.outcome.take().unwrap_or(("cancelled", None, 0));
        {
            let mut t = self.ocr.totals.lock().unwrap();
            match outcome {
                "ok" => t.done += 1,
                "failed" => t.failed += 1,
                _ => t.cancelled += 1,
            }
        }
        let mut recent = self.ocr.recent.lock().unwrap();
        if recent.len() == RECENT {
            recent.pop_back();
        }
        recent.push_front(RecentView {
            name: self.name.clone(),
            kind: self.kind.into(),
            outcome: outcome.into(),
            ms: self.t0.elapsed().as_millis() as u64,
            device: self.device,
            chars,
            error,
        });
    }
}

/// Counts a call as waiting until it holds a slot (or gives up).
struct Waiting<'a>(&'a AtomicUsize);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Ocr {
    pub fn new(cfg: Config) -> Arc<Ocr> {
        let cfg = Arc::new(cfg);
        let client = llm_core::http::client();
        let models = Arc::new(Models::new(&cfg, client.clone()));
        Arc::new(Ocr {
            engine: Engine::new(cfg.clone(), client, models.clone()),
            models,
            sem: Arc::new(Semaphore::new(cfg.concurrency)),
            waiting: AtomicUsize::new(0),
            next_id: AtomicU64::new(1),
            live: Mutex::new(BTreeMap::new()),
            recent: Mutex::new(VecDeque::new()),
            totals: Mutex::new(Totals::default()),
            cfg,
        })
    }

    fn begin(self: &Arc<Self>, kind: &'static str, path: &Path, pages_total: usize) -> Job {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let name = path.file_name().map_or_else(|| "?".into(), |n| n.to_string_lossy().into_owned());
        self.live.lock().unwrap().insert(
            id,
            Live {
                kind,
                name: name.clone(),
                running: false,
                pages_done: 0,
                pages_total,
                created: Instant::now(),
                started: None,
            },
        );
        Job { ocr: self.clone(), id, kind, name, t0: Instant::now(), device: None, outcome: None }
    }

    fn mark(&self, job: &Job, f: impl FnOnce(&mut Live)) {
        if let Some(l) = self.live.lock().unwrap().get_mut(&job.id) {
            f(l);
        }
    }

    /// Waits for a slot, runs one picture through the engine, frees the slot.
    async fn run_one(self: &Arc<Self>, job: &mut Job, image: &Prepared) -> Result<String, String> {
        let queued = self.waiting.fetch_add(1, Ordering::SeqCst) + 1;
        let waiting = Waiting(&self.waiting);
        if queued > self.cfg.max_queue {
            return Err(format!("the OCR queue is full ({} waiting); try again later", queued - 1));
        }
        self.mark(job, |l| l.running = false);
        let permit = self.sem.clone().acquire_owned().await.map_err(|e| e.to_string())?;
        drop(waiting);
        self.mark(job, |l| {
            l.running = true;
            l.started = Some(Instant::now());
        });
        let result = self.engine.infer(image).await;
        drop(permit);
        self.mark(job, |l| l.running = false);
        let inference = result?;
        job.device = Some(inference.device);
        {
            let mut t = self.totals.lock().unwrap();
            t.runs += 1;
            t.busy_ms += inference.ms;
            match inference.device {
                Device::Gpu => t.gpu_runs += 1,
                Device::Cpu => t.cpu_runs += 1,
            }
        }
        Ok(inference.text)
    }

    pub async fn image(self: &Arc<Self>, path: &Path) -> Result<String, String> {
        let p = path.to_path_buf();
        let prepared = tokio::task::spawn_blocking(move || prep::prepare(&p)).await.map_err(|e| e.to_string())??;
        let mut job = self.begin("image", path, 1);
        match self.run_one(&mut job, &prepared).await {
            Ok(text) => {
                job.finish("ok", None, text.chars().count());
                Ok(if text.is_empty() { "[No text detected]".into() } else { text })
            }
            Err(e) => {
                job.finish("failed", Some(e.clone()), 0);
                Err(e)
            }
        }
    }

    pub async fn pdf(self: &Arc<Self>, path: &Path, spec: Option<&str>) -> Result<String, String> {
        if !path.is_file() {
            return Err(format!("File not found: {}", path.display()));
        }
        let pages = pdf::parse_page_spec(spec, pdf::page_count(path).await?)?;
        let mut results = pdf::native_pages(path, &pages).await?;
        let raster = pdf::raster_page_indexes(path, &pages).await?;
        let ocr_indexes = pdf::pages_needing_ocr(&results, &raster);

        if !ocr_indexes.is_empty() {
            let mut job = self.begin("pdf", path, ocr_indexes.len());
            let outcome = self.ocr_pages(&mut job, path, &pages, &ocr_indexes, &mut results).await;
            match &outcome {
                Ok(()) => job.finish("ok", None, results.iter().map(|r| r.chars().count()).sum()),
                Err(e) => job.finish("failed", Some(e.clone()), 0),
            }
            outcome?;
        }
        Ok(pages
            .iter()
            .zip(&results)
            .map(|(page, text)| {
                let text = text.trim();
                format!("--- Page {page} ---\n{}", if text.is_empty() { "[No text detected]" } else { text })
            })
            .collect::<Vec<_>>()
            .join("\n\n"))
    }

    async fn ocr_pages(
        self: &Arc<Self>,
        job: &mut Job,
        path: &Path,
        pages: &[usize],
        indexes: &[usize],
        results: &mut [String],
    ) -> Result<(), String> {
        // Removed when this function ends, including when the caller cancels it.
        let tmp = tempfile::tempdir().map_err(|e| format!("cannot create a temporary directory: {e}"))?;
        for &index in indexes {
            let png = pdf::render_page(path, pages[index], tmp.path()).await?;
            let p = png.clone();
            let prepared = tokio::task::spawn_blocking(move || prep::prepare(&p)).await.map_err(|e| e.to_string())??;
            let _ = std::fs::remove_file(&png);
            let text = self.run_one(job, &prepared).await?;
            results[index] = pdf::merge_ocr_text(&results[index], &text);
            self.mark(job, |l| l.pages_done += 1);
        }
        Ok(())
    }

    pub fn view(&self) -> Snapshot {
        let now = Instant::now();
        let engine = self.engine.view();
        let running = self.cfg.concurrency - self.sem.available_permits().min(self.cfg.concurrency);
        let progress = self.models.progress();
        let phase = if engine.phase == Phase::Starting || progress.is_some() {
            "loading"
        } else if running > 0 {
            "busy"
        } else if engine.phase == Phase::Ready {
            "ready"
        } else {
            "idle"
        };
        Snapshot {
            phase: phase.into(),
            engine,
            concurrency: self.cfg.concurrency,
            running,
            queued: self.waiting.load(Ordering::SeqCst),
            max_queue: self.cfg.max_queue,
            jobs: self
                .live
                .lock()
                .unwrap()
                .iter()
                .map(|(id, l)| JobView {
                    id: *id,
                    kind: l.kind.into(),
                    name: l.name.clone(),
                    state: if l.running { "running" } else { "queued" }.into(),
                    pages_done: l.pages_done,
                    pages_total: l.pages_total,
                    age_ms: now.duration_since(l.created).as_millis() as u64,
                    run_ms: l.started.map_or(0, |t| now.duration_since(t).as_millis() as u64),
                })
                .collect(),
            totals: self.totals.lock().unwrap().clone(),
            recent: self.recent.lock().unwrap().iter().cloned().collect(),
            model: ModelView {
                ready: self.models.present(),
                file: progress.as_ref().map(|p| p.file.clone()),
                what: progress.as_ref().map(|p| p.what.to_string()),
                done: progress.as_ref().map_or(0, |p| p.done),
                total: progress.as_ref().map_or(0, |p| p.total),
            },
            idle_secs: self.cfg.idle.as_secs(),
            device_pref: format!("{:?}", self.cfg.device).to_lowercase(),
            threads: self.cfg.threads,
        }
    }
}

fn path_param(params: &Value) -> Result<PathBuf, String> {
    params["path"].as_str().map(PathBuf::from).ok_or_else(|| "missing \"path\"".to_string())
}

impl Module for Ocr {
    fn name(&self) -> &'static str {
        "ocr"
    }

    /// Nothing runs here until a job arrives: the daemon just waits to be told
    /// to stop, then takes the engine down with it.
    fn run(self: Arc<Self>, mut shutdown: Shutdown) -> BoxFuture<anyhow::Result<()>> {
        Box::pin(async move {
            llm_core::log::event(
                "ocr-ready",
                json!({ "concurrency": self.cfg.concurrency, "device": format!("{:?}", self.cfg.device).to_lowercase(),
                        "idleSecs": self.cfg.idle.as_secs(), "modelPresent": self.models.present() }),
            );
            shutdown.wait().await;
            self.engine.stop("daemon shutdown").await;
            Ok(())
        })
    }

    fn snapshot(&self) -> Value {
        serde_json::to_value(self.view()).unwrap_or(Value::Null)
    }

    fn call(self: Arc<Self>, method: String, params: Value) -> BoxFuture<Result<Value, String>> {
        Box::pin(async move {
            match method.as_str() {
                "image" => Ok(Value::String(self.image(&path_param(&params)?).await?)),
                "pdf" => {
                    let pages = params["pages"].as_str();
                    Ok(Value::String(self.pdf(&path_param(&params)?, pages).await?))
                }
                // Free the ~2 GB now instead of waiting for the idle timer.
                "unload" => {
                    self.engine.stop("requested").await;
                    Ok(Value::Null)
                }
                other => Err(format!("ocr has no method {other:?} (try image, pdf, unload)")),
            }
        })
    }
}
