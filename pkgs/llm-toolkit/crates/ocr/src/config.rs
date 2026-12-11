//! OCR settings, all from `LLM_OCR_*` environment variables.

use std::path::PathBuf;
use std::time::Duration;

use llm_core::paths::cache_dir;

use crate::model::REVISION;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevicePref {
    /// GPU first, CPU when the GPU is missing, full or the engine crashes on it.
    Auto,
    Gpu,
    Cpu,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// `llama-server` binary (CUDA build) the engine runs.
    pub llama_server: PathBuf,
    /// Where the GGUF weights live; downloaded there on first use.
    pub model_dir: PathBuf,
    /// Override of the download URL prefix (tests, mirrors).
    pub model_base_url: Option<String>,
    /// OCR calls running at once. One already uses every core on the CPU path
    /// and the whole 4 GB card on the GPU path.
    pub concurrency: usize,
    /// Calls allowed to wait; more are refused instead of piling up.
    pub max_queue: usize,
    /// The engine (and its ~2 GB) is unloaded after this long without work.
    pub idle: Duration,
    pub device: DevicePref,
    /// CPU threads for the CPU path (half the logical CPUs by default: the
    /// machine stays usable and stays cool).
    pub threads: usize,
    /// `nice` value of the engine process.
    pub nice: i32,
    pub max_tokens: u32,
    pub ctx_per_slot: u32,
    pub request_timeout: Duration,
    /// After a GPU failure, stay on the CPU this long before trying again.
    pub gpu_cooldown: Duration,
    pub startup_timeout: Duration,
}

impl Default for Config {
    fn default() -> Self {
        let cpus = std::thread::available_parallelism().map_or(2, |n| n.get());
        Config {
            llama_server: "llama-server".into(),
            model_dir: cache_dir().join("models/PaddleOCR-VL-1.6-GGUF").join(REVISION),
            model_base_url: None,
            concurrency: 1,
            max_queue: 64,
            idle: Duration::from_secs(90),
            device: DevicePref::Auto,
            threads: (cpus / 2).max(1),
            nice: 10,
            max_tokens: 4096,
            ctx_per_slot: 8192,
            request_timeout: Duration::from_secs(30 * 60),
            gpu_cooldown: Duration::from_secs(10 * 60),
            startup_timeout: Duration::from_secs(180),
        }
    }
}

impl Config {
    /// `LLM_OCR_LLAMA_SERVER`, `_MODEL_DIR`, `_CONCURRENCY`, `_MAX_QUEUE`,
    /// `_IDLE_SECS`, `_DEVICE` (auto|gpu|cpu), `_THREADS`, `_NICE`.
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
        let device = match std::env::var("LLM_OCR_DEVICE").as_deref() {
            Ok("gpu") => DevicePref::Gpu,
            Ok("cpu") => DevicePref::Cpu,
            Ok("auto") | Ok("") | Err(_) => DevicePref::Auto,
            Ok(other) => anyhow::bail!("LLM_OCR_DEVICE={other:?}: expected auto, gpu or cpu"),
        };
        let concurrency: usize = num("LLM_OCR_CONCURRENCY", d.concurrency)?;
        anyhow::ensure!(concurrency >= 1, "LLM_OCR_CONCURRENCY must be at least 1");
        Ok(Config {
            llama_server: std::env::var_os("LLM_OCR_LLAMA_SERVER").map_or(d.llama_server, Into::into),
            model_dir: std::env::var_os("LLM_OCR_MODEL_DIR").map_or(d.model_dir, Into::into),
            model_base_url: std::env::var("LLM_OCR_MODEL_BASE_URL").ok().filter(|s| !s.is_empty()),
            concurrency,
            max_queue: num("LLM_OCR_MAX_QUEUE", d.max_queue)?,
            idle: Duration::from_secs(num("LLM_OCR_IDLE_SECS", d.idle.as_secs())?),
            device,
            threads: num::<usize>("LLM_OCR_THREADS", d.threads)?.max(1),
            nice: num("LLM_OCR_NICE", d.nice)?,
            ..d
        })
    }
}
