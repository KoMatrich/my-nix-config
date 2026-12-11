//! llm-proxy: a local reverse proxy that keeps clients inside an upstream's
//! per-key `max_parallel_requests` limit by queueing instead of failing.
//!
//! Clients talk to `http://127.0.0.1:4141/v1` instead of the upstream and keep
//! sending their own `Authorization` header, so the proxy stores no secret.
//! Design, behaviour and the settings: docs/LLM-TOOLKIT.md.

mod call;
mod handler;
mod live;
mod meter;
pub mod model;
pub mod panel;
mod slots;
mod stats;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyper::http::uri::{Authority, Scheme};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use llm_core::http::Client;
use llm_core::{BoxFuture, Module, Shutdown};
use serde_json::{json, Value};
use tokio::net::TcpListener;

use crate::live::Live;
use crate::model::{Peak, Snapshot};
use crate::slots::KeySlots;
use crate::stats::Stats;

pub use panel::panel;

#[derive(Debug, Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub upstream: String,
    /// Parallel requests allowed per API key.
    pub slots: usize,
    /// Upstream silent this long: cut the stream, free the slot.
    pub idle: Duration,
    pub max_duration: Duration,
    /// Longest a request may wait for a slot before it gets a 503.
    pub max_queue: Duration,
    pub retry_base: Duration,
    pub retry_max: Duration,
    /// How long a call keeps retrying an upstream parallel-limit rejection.
    pub retry_total: Duration,
    pub max_body: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            host: "127.0.0.1".into(),
            port: 4141,
            upstream: "https://llm.ai.e-infra.cz".into(),
            slots: 4,
            idle: Duration::from_secs(300),
            max_duration: Duration::from_secs(3600),
            max_queue: Duration::from_secs(3600),
            retry_base: Duration::from_millis(500),
            retry_max: Duration::from_secs(5),
            retry_total: Duration::from_secs(1800),
            max_body: 128 * 1024 * 1024,
        }
    }
}

impl Config {
    /// `LLM_PROXY_HOST`, `_PORT`, `_UPSTREAM`, `_SLOTS`, `_IDLE_MS`,
    /// `_MAX_DURATION_MS`, `_MAX_QUEUE_MS`, `_RETRY_TOTAL_MS`.
    pub fn from_env() -> anyhow::Result<Config> {
        fn num<T: std::str::FromStr>(name: &str, dflt: T) -> anyhow::Result<T> {
            match std::env::var(name) {
                Ok(v) if !v.is_empty() => {
                    v.parse().map_err(|_| anyhow::anyhow!("{name}={v:?} is not a valid number"))
                }
                _ => Ok(dflt),
            }
        }
        let d = Config::default();
        let ms = |name: &str, dflt: Duration| -> anyhow::Result<Duration> {
            Ok(Duration::from_millis(num(name, dflt.as_millis() as u64)?))
        };
        let slots: usize = num("LLM_PROXY_SLOTS", d.slots)?;
        anyhow::ensure!(slots >= 1, "LLM_PROXY_SLOTS must be at least 1");
        Ok(Config {
            host: std::env::var("LLM_PROXY_HOST").unwrap_or(d.host),
            port: num("LLM_PROXY_PORT", d.port)?,
            upstream: std::env::var("LLM_PROXY_UPSTREAM").unwrap_or(d.upstream),
            slots,
            idle: ms("LLM_PROXY_IDLE_MS", d.idle)?,
            max_duration: ms("LLM_PROXY_MAX_DURATION_MS", d.max_duration)?,
            max_queue: ms("LLM_PROXY_MAX_QUEUE_MS", d.max_queue)?,
            retry_total: ms("LLM_PROXY_RETRY_TOTAL_MS", d.retry_total)?,
            ..d
        })
    }
}

/// State shared by every connection.
pub(crate) struct Shared {
    pub cfg: Config,
    pub client: Client,
    pub scheme: Scheme,
    pub authority: Authority,
    pub keys: Mutex<HashMap<String, Arc<KeySlots>>>,
    pub stats: Stats,
    /// Gated calls in progress.
    pub live: Mutex<Vec<Arc<Live>>>,
    listen: Mutex<String>,
}

impl Shared {
    pub fn slots_for(&self, key: &str) -> Arc<KeySlots> {
        let mut keys = self.keys.lock().unwrap();
        keys.entry(key.to_string()).or_insert_with(|| KeySlots::new(self.cfg.slots)).clone()
    }

    pub fn snapshot(&self) -> Snapshot {
        let keys = self.keys.lock().unwrap();
        let mut peak = Peak::default();
        let mut status = BTreeMap::new();
        for (id, s) in keys.iter() {
            peak.inflight = peak.inflight.max(s.peak_inflight.load(std::sync::atomic::Ordering::Relaxed));
            peak.queued = peak.queued.max(s.peak_queued.load(std::sync::atomic::Ordering::Relaxed));
            status.insert(id.clone(), s.status());
        }
        let (total, minutes) = self.stats.snapshot();
        let now = std::time::Instant::now();
        let mut active: Vec<_> = self.live.lock().unwrap().iter().map(|l| l.view(now)).collect();
        active.sort_by_key(|a| std::cmp::Reverse(a.age_ms));
        Snapshot {
            started_at: self.stats.started_at,
            uptime_s: self.stats.uptime_s(),
            slots: self.cfg.slots,
            keys: status,
            peak,
            total,
            minutes,
            active,
            rate: self.stats.rate(),
            upstream: self.cfg.upstream.clone(),
            listen: self.listen.lock().unwrap().clone(),
        }
    }
}

pub struct Proxy {
    shared: Arc<Shared>,
}

impl Proxy {
    pub fn new(cfg: Config) -> anyhow::Result<Arc<Proxy>> {
        let uri: hyper::Uri = cfg
            .upstream
            .parse()
            .map_err(|e| anyhow::anyhow!("LLM_PROXY_UPSTREAM {:?} is not a URL: {e}", cfg.upstream))?;
        let parts = uri.into_parts();
        let (Some(scheme), Some(authority)) = (parts.scheme, parts.authority) else {
            anyhow::bail!("LLM_PROXY_UPSTREAM {:?} needs a scheme and a host", cfg.upstream);
        };
        Ok(Arc::new(Proxy {
            shared: Arc::new(Shared {
                listen: Mutex::new(format!("{}:{}", cfg.host, cfg.port)),
                cfg,
                client: llm_core::http::client(),
                scheme,
                authority,
                keys: Mutex::new(HashMap::new()),
                stats: Stats::new(),
                live: Mutex::new(Vec::new()),
            }),
        }))
    }

    /// Accepts connections until `shutdown`. The listener is passed in so tests
    /// can bind port 0.
    pub async fn serve(&self, listener: TcpListener, mut shutdown: Shutdown) -> anyhow::Result<()> {
        if let Ok(addr) = listener.local_addr() {
            *self.shared.listen.lock().unwrap() = addr.to_string();
        }
        llm_core::log::event(
            "proxy-listening",
            json!({ "listen": self.shared.listen.lock().unwrap().clone(),
                    "upstream": self.shared.cfg.upstream, "slots": self.shared.cfg.slots }),
        );
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, _) = match accepted {
                        Ok(a) => a,
                        Err(e) => {
                            llm_core::log::event("accept-error", json!({ "message": e.to_string() }));
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            continue;
                        }
                    };
                    let sh = self.shared.clone();
                    tokio::spawn(async move {
                        let service = service_fn(move |req| handler::handle(sh.clone(), req));
                        // A connection that ends badly (client reset) is normal here.
                        let _ = http1::Builder::new()
                            .serve_connection(TokioIo::new(stream), service)
                            .await;
                    });
                }
                _ = shutdown.wait() => return Ok(()),
            }
        }
    }
}

impl Module for Proxy {
    fn name(&self) -> &'static str {
        "proxy"
    }

    fn run(self: Arc<Self>, shutdown: Shutdown) -> BoxFuture<anyhow::Result<()>> {
        Box::pin(async move {
            let cfg = &self.shared.cfg;
            let listener = TcpListener::bind((cfg.host.as_str(), cfg.port))
                .await
                .map_err(|e| anyhow::anyhow!("cannot listen on {}:{}: {e}", cfg.host, cfg.port))?;
            self.serve(listener, shutdown).await
        })
    }

    fn snapshot(&self) -> Value {
        serde_json::to_value(self.shared.snapshot()).unwrap_or(Value::Null)
    }
}
