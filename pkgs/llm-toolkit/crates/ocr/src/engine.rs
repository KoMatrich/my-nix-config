//! The OCR engine: a `llama-server` child process running PaddleOCR-VL.
//!
//! It exists only while there is work. The first job starts it (about 3 s with
//! the weights in the page cache), it sits on the GPU when the GPU has room and
//! on the CPU otherwise, and it is killed `idle` after the last job finished, so
//! an idle machine holds none of its ~2 GB.

use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use llm_core::http::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

use crate::config::{Config, DevicePref};
use crate::model::{Models, Paths};
use crate::prep::Prepared;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Device {
    Gpu,
    Cpu,
}

impl Device {
    pub fn label(self) -> &'static str {
        match self {
            Device::Gpu => "GPU",
            Device::Cpu => "CPU",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[default]
    Stopped,
    Starting,
    Ready,
}

struct Running {
    child: Child,
    port: u16,
    device: Device,
    /// Which start this is, so a late failure report cannot kill a newer engine.
    generation: u64,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
}

#[derive(Default)]
struct Info {
    phase: Phase,
    device: Option<Device>,
    pid: Option<u32>,
    started: Option<Instant>,
    last_active: Option<Instant>,
    gpu_blocked_until: Option<Instant>,
    last_error: Option<String>,
    starts: u64,
}

/// What the TUI shows about the engine.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EngineView {
    pub phase: Phase,
    pub device: Option<Device>,
    pub pid: Option<u32>,
    pub rss_kib: Option<u64>,
    pub uptime_s: Option<u64>,
    /// Seconds until an idle engine is unloaded.
    pub unload_in_s: Option<u64>,
    /// Seconds the GPU stays off-limits after a failure.
    pub gpu_blocked_for_s: Option<u64>,
    pub last_error: Option<String>,
    pub starts: u64,
}

pub struct Engine {
    cfg: Arc<Config>,
    client: Client,
    models: Arc<Models>,
    state: tokio::sync::Mutex<Option<Running>>,
    info: Mutex<Info>,
    active: AtomicUsize,
    idle_gen: AtomicU64,
    generation: AtomicU64,
}

pub struct Inference {
    pub text: String,
    pub device: Device,
    pub ms: u64,
}

enum ReqError {
    /// The engine is gone or broken: try again somewhere else.
    Engine(String),
    /// The engine understood and said no (unreadable image, ...).
    Rejected(String),
}

/// Counts jobs in flight; the idle clock starts when the last one ends.
struct ActiveGuard(Arc<Engine>);

impl ActiveGuard {
    fn new(engine: &Arc<Engine>) -> Self {
        engine.active.fetch_add(1, Ordering::SeqCst);
        engine.idle_gen.fetch_add(1, Ordering::SeqCst); // cancels a pending unload
        ActiveGuard(engine.clone())
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let e = &self.0;
        e.info.lock().unwrap().last_active = Some(Instant::now());
        if e.active.fetch_sub(1, Ordering::SeqCst) == 1 {
            e.schedule_unload();
        }
    }
}

impl Engine {
    pub fn new(cfg: Arc<Config>, client: Client, models: Arc<Models>) -> Arc<Self> {
        Arc::new(Engine {
            cfg,
            client,
            models,
            state: tokio::sync::Mutex::new(None),
            info: Mutex::new(Info::default()),
            active: AtomicUsize::new(0),
            idle_gen: AtomicU64::new(0),
            generation: AtomicU64::new(0),
        })
    }

    pub fn view(&self) -> EngineView {
        let i = self.info.lock().unwrap();
        let now = Instant::now();
        let idle_left = (self.active.load(Ordering::SeqCst) == 0 && i.phase == Phase::Ready)
            .then(|| i.last_active.map(|t| (t + self.cfg.idle).saturating_duration_since(now).as_secs()))
            .flatten();
        EngineView {
            phase: i.phase,
            device: i.device,
            pid: i.pid,
            rss_kib: i.pid.and_then(rss_kib),
            uptime_s: i.started.map(|t| t.elapsed().as_secs()),
            unload_in_s: idle_left,
            gpu_blocked_for_s: i
                .gpu_blocked_until
                .filter(|t| *t > now)
                .map(|t| t.saturating_duration_since(now).as_secs()),
            last_error: i.last_error.clone(),
            starts: i.starts,
        }
    }

    /// Runs one image through the engine, starting it if needed and falling
    /// back to the CPU if the GPU path fails.
    pub async fn infer(self: &Arc<Self>, image: &Prepared) -> Result<Inference, String> {
        let _active = ActiveGuard::new(self);
        let data = base64::engine::general_purpose::STANDARD.encode(&image.bytes);
        let body = Bytes::from(
            json!({
                "model": "paddleocr-vl",
                "temperature": 0,
                "max_tokens": self.cfg.max_tokens,
                "stream": false,
                "messages": [{
                    "role": "user",
                    "content": [
                        { "type": "image_url", "image_url": { "url": format!("data:{};base64,{data}", image.mime) } },
                        { "type": "text", "text": "OCR:" },
                    ],
                }],
            })
            .to_string(),
        );
        let mut last = String::from("the OCR engine failed");
        for attempt in 0..2 {
            let (port, device, generation) = self.ensure_running().await?;
            // Time the picture itself, not the engine start or the model check.
            let t_request = Instant::now();
            match self.request(port, &body).await {
                Ok(text) => {
                    return Ok(Inference { text, device, ms: t_request.elapsed().as_millis() as u64 });
                }
                Err(ReqError::Rejected(m)) => return Err(m),
                Err(ReqError::Engine(m)) => {
                    self.stop_generation(generation, &m).await;
                    if device == Device::Gpu && self.cfg.device == DevicePref::Auto {
                        self.block_gpu(&m);
                    }
                    last = m;
                    if attempt == 1 {
                        break;
                    }
                }
            }
        }
        self.info.lock().unwrap().last_error = Some(last.clone());
        Err(last)
    }

    async fn request(&self, port: u16, body: &Bytes) -> Result<String, ReqError> {
        let req = Request::post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
            .header("content-type", "application/json")
            .body(Full::new(body.clone()))
            .map_err(|e| ReqError::Engine(e.to_string()))?;
        let work = async {
            let resp = self.client.request(req).await.map_err(|e| ReqError::Engine(format!("engine connection lost: {e}")))?;
            let status = resp.status();
            let bytes = resp
                .into_body()
                .collect()
                .await
                .map_err(|e| ReqError::Engine(format!("engine connection lost: {e}")))?
                .to_bytes();
            let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            if status.is_server_error() {
                return Err(ReqError::Engine(format!("engine error: HTTP {status}")));
            }
            if !status.is_success() {
                let msg = v["error"]["message"].as_str().unwrap_or("request refused");
                return Err(ReqError::Rejected(format!("the OCR engine refused the image: {msg}")));
            }
            let choice = &v["choices"][0];
            if choice["finish_reason"] == "length" {
                llm_core::log::event("ocr-truncated", json!({ "maxTokens": self.cfg.max_tokens }));
            }
            choice["message"]["content"]
                .as_str()
                .map(|s| s.trim().to_string())
                .ok_or_else(|| ReqError::Engine("engine reply had no text".into()))
        };
        tokio::time::timeout(self.cfg.request_timeout, work)
            .await
            .unwrap_or_else(|_| Err(ReqError::Engine(format!("no answer after {:?}", self.cfg.request_timeout))))
    }

    fn pick_device(&self) -> Device {
        match self.cfg.device {
            DevicePref::Cpu => Device::Cpu,
            DevicePref::Gpu => Device::Gpu,
            DevicePref::Auto => {
                let blocked = self.info.lock().unwrap().gpu_blocked_until.is_some_and(|t| t > Instant::now());
                if !blocked && std::path::Path::new("/dev/nvidiactl").exists() {
                    Device::Gpu
                } else {
                    Device::Cpu
                }
            }
        }
    }

    fn block_gpu(&self, why: &str) {
        self.info.lock().unwrap().gpu_blocked_until = Some(Instant::now() + self.cfg.gpu_cooldown);
        llm_core::log::event("ocr-gpu-fallback", json!({ "reason": why, "cooldownS": self.cfg.gpu_cooldown.as_secs() }));
    }

    /// The running engine's (port, device, generation), starting one if needed.
    async fn ensure_running(self: &Arc<Self>) -> Result<(u16, Device, u64), String> {
        let mut st = self.state.lock().await;
        if let Some(r) = st.as_mut() {
            if matches!(r.child.try_wait(), Ok(None)) {
                return Ok((r.port, r.device, r.generation));
            }
            *st = None;
            self.set_stopped(Some("the OCR engine exited unexpectedly".into()));
        }
        let paths = self.models.ensure().await?;
        let mut device = self.pick_device();
        loop {
            {
                let mut i = self.info.lock().unwrap();
                i.phase = Phase::Starting;
                i.device = Some(device);
            }
            let t0 = Instant::now();
            match self.spawn(&paths, device).await {
                Ok(running) => {
                    let out = (running.port, running.device, running.generation);
                    {
                        let mut i = self.info.lock().unwrap();
                        i.phase = Phase::Ready;
                        i.pid = running.child.id();
                        i.started = Some(Instant::now());
                        i.last_active = Some(Instant::now());
                        i.last_error = None;
                        i.starts += 1;
                    }
                    llm_core::log::event(
                        "ocr-engine-started",
                        json!({ "device": device.label(), "pid": running.child.id(), "ms": t0.elapsed().as_millis() as u64 }),
                    );
                    *st = Some(running);
                    return Ok(out);
                }
                Err(e) => {
                    if device == Device::Gpu && self.cfg.device == DevicePref::Auto {
                        self.block_gpu(&e);
                        device = Device::Cpu;
                        continue;
                    }
                    self.set_stopped(Some(e.clone()));
                    return Err(e);
                }
            }
        }
    }

    async fn spawn(&self, paths: &Paths, device: Device) -> Result<Running, String> {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("no free port: {e}"))?;
            l.local_addr().map_err(|e| e.to_string())?.port()
        };
        let slots = self.cfg.concurrency;
        let mut cmd = Command::new(&self.cfg.llama_server);
        cmd.arg("-m").arg(&paths.model)
            .arg("--mmproj").arg(&paths.mmproj)
            .args(["--host", "127.0.0.1", "--port", &port.to_string()])
            .args(["-np", &slots.to_string()])
            // `-c` is split between the slots.
            .args(["-c", &(self.cfg.ctx_per_slot as usize * slots).to_string()])
            .args(["--temp", "0", "--jinja", "--no-webui", "--no-warmup", "-cram", "0"]);
        match device {
            // The GPU does the work; the CPU threads only feed it. A small pool
            // keeps the other cores free (one still spins in CUDA's sync wait).
            Device::Gpu => {
                cmd.args(["-ngl", "99", "-t", "2"]);
            }
            Device::Cpu => {
                cmd.args(["-ngl", "0", "--no-mmproj-offload", "-t", &self.cfg.threads.to_string()]);
            }
        }
        let nice = self.cfg.nice;
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
        // SAFETY: only async-signal-safe calls (setpriority, prctl) run between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                // Background work: yield to the desktop and to the proxy.
                libc::setpriority(libc::PRIO_PROCESS, 0, nice);
                // Die with the daemon even if it is killed outright. (This is
                // tied to the spawning thread, which is the daemon's only one.)
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", self.cfg.llama_server.display()))?;
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail = tail.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let mut t = tail.lock().unwrap();
                    if t.len() == 30 {
                        t.pop_front();
                    }
                    t.push_back(line);
                }
            });
        }
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let mut running = Running { child, port, device, generation, stderr_tail: tail };

        let deadline = Instant::now() + self.cfg.startup_timeout;
        loop {
            if let Ok(Some(status)) = running.child.try_wait() {
                return Err(format!("llama-server exited ({status}) while loading: {}", last_lines(&running.stderr_tail)));
            }
            let health = Request::get(format!("http://127.0.0.1:{port}/health")).body(Full::new(Bytes::new())).unwrap();
            if let Ok(resp) = self.client.request(health).await {
                if resp.status().is_success() {
                    return Ok(running);
                }
            }
            if Instant::now() > deadline {
                let _ = running.child.start_kill();
                return Err(format!("llama-server did not become ready within {:?}", self.cfg.startup_timeout));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn set_stopped(&self, error: Option<String>) {
        let mut i = self.info.lock().unwrap();
        i.phase = Phase::Stopped;
        i.device = None;
        i.pid = None;
        i.started = None;
        if error.is_some() {
            i.last_error = error;
        }
    }

    fn schedule_unload(self: &Arc<Self>) {
        if self.info.lock().unwrap().phase == Phase::Stopped {
            return;
        }
        let gen = self.idle_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(me.cfg.idle).await;
            if me.idle_gen.load(Ordering::SeqCst) == gen && me.active.load(Ordering::SeqCst) == 0 {
                me.stop("idle").await;
            }
        });
    }

    pub async fn stop(&self, reason: &str) {
        let mut st = self.state.lock().await;
        if let Some(r) = st.take() {
            self.kill(r, reason).await;
        }
    }

    async fn stop_generation(&self, generation: u64, reason: &str) {
        let mut st = self.state.lock().await;
        if st.as_ref().is_some_and(|r| r.generation == generation) {
            if let Some(r) = st.take() {
                self.kill(r, reason).await;
            }
        }
    }

    async fn kill(&self, mut r: Running, reason: &str) {
        let _ = r.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(5), r.child.wait()).await;
        self.set_stopped(None);
        llm_core::log::event("ocr-engine-stopped", json!({ "reason": reason }));
    }
}

fn last_lines(tail: &Mutex<VecDeque<String>>) -> String {
    let t = tail.lock().unwrap();
    let lines: Vec<&str> = t.iter().rev().take(4).map(String::as_str).collect();
    lines.into_iter().rev().collect::<Vec<_>>().join(" | ")
}

fn rss_kib(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status.lines().find_map(|l| l.strip_prefix("VmRSS:")?.split_whitespace().next()?.parse().ok())
}
