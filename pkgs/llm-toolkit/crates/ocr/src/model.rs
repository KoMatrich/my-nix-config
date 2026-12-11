//! The PaddleOCR-VL-1.6 GGUF weights: pinned to one revision of the official
//! repo, downloaded on first use into the cache directory (never into /nix),
//! and verified by sha256 so a truncated file can never be loaded.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{LOCATION, RANGE};
use hyper::{Request, StatusCode};
use llm_core::http::Client;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::config::Config;

pub const REPO: &str = "PaddlePaddle/PaddleOCR-VL-1.6-GGUF";
pub const REVISION: &str = "511b09642bb324401f15f97cc23bc67e8f0a291d";
pub const MODEL_FILE: &str = "PaddleOCR-VL-1.6-GGUF.gguf";
pub const MMPROJ_FILE: &str = "PaddleOCR-VL-1.6-GGUF-mmproj.gguf";

#[derive(Debug, Clone)]
pub struct FileSpec {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// Sizes and hashes of the two files at [`REVISION`] (from the Hugging Face
/// API: `/api/models/<repo>/tree/<revision>`, the LFS `oid`).
pub fn default_files() -> Vec<FileSpec> {
    vec![
        FileSpec {
            name: MODEL_FILE.into(),
            size: 935_769_056,
            sha256: "f3ae46ec885050acf4b3d31944431e1fd90d50664fb09126af4a3c050ba14ee8".into(),
        },
        FileSpec {
            name: MMPROJ_FILE.into(),
            size: 881_770_560,
            sha256: "204d757d7610d9b3faab10d506d69e5b244e32bf765e2bab2d0167e65e0a058a".into(),
        },
    ]
}

#[derive(Debug, Clone)]
pub struct Progress {
    pub file: String,
    pub what: &'static str, // "downloading" | "verifying"
    pub done: u64,
    pub total: u64,
}

pub struct Paths {
    pub model: PathBuf,
    pub mmproj: PathBuf,
}

pub struct Models {
    dir: PathBuf,
    base_url: String,
    files: Vec<FileSpec>,
    client: Client,
    /// One download at a time, however many jobs are waiting for the model.
    lock: tokio::sync::Mutex<()>,
    progress: Arc<Mutex<Option<Progress>>>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_file(path: &Path, mut on_chunk: impl FnMut(u64)) -> std::io::Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(hex(&h.finalize()));
        }
        h.update(&buf[..n]);
        on_chunk(n as u64);
    }
}

impl Models {
    pub fn new(cfg: &Config, client: Client) -> Self {
        let base_url = cfg
            .model_base_url
            .clone()
            .unwrap_or_else(|| format!("https://huggingface.co/{REPO}/resolve/{REVISION}"));
        Models::with_files(cfg.model_dir.clone(), base_url, default_files(), client)
    }

    pub fn with_files(dir: PathBuf, base_url: String, files: Vec<FileSpec>, client: Client) -> Self {
        Models {
            dir,
            base_url: base_url.trim_end_matches('/').to_string(),
            files,
            client,
            lock: tokio::sync::Mutex::new(()),
            progress: Arc::new(Mutex::new(None)),
        }
    }

    pub fn progress(&self) -> Option<Progress> {
        self.progress.lock().unwrap().clone()
    }

    /// Cheap check for the TUI: every file is there with the right size.
    /// (The sha256 is checked once, on first use, and remembered by a marker.)
    pub fn present(&self) -> bool {
        self.files.iter().all(|f| std::fs::metadata(self.dir.join(&f.name)).is_ok_and(|m| m.len() == f.size))
    }

    fn marker(&self, f: &FileSpec) -> PathBuf {
        self.dir.join(format!("{}.verified", f.name))
    }

    fn set_progress(&self, p: Option<Progress>) {
        *self.progress.lock().unwrap() = p;
    }

    /// Makes sure both files are there and intact; downloads what is missing.
    pub async fn ensure(&self) -> Result<Paths, String> {
        let _one_at_a_time = self.lock.lock().await;
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(|e| format!("cannot create {}: {e}", self.dir.display()))?;
        for f in &self.files {
            let result = self.ensure_file(f).await;
            self.set_progress(None);
            result?;
        }
        let path = |name: &str| self.dir.join(name);
        Ok(Paths { model: path(MODEL_FILE), mmproj: path(MMPROJ_FILE) })
    }

    async fn ensure_file(&self, f: &FileSpec) -> Result<(), String> {
        let path = self.dir.join(&f.name);
        let size_ok = tokio::fs::metadata(&path).await.is_ok_and(|m| m.len() == f.size);
        if size_ok {
            if tokio::fs::read_to_string(self.marker(f)).await.is_ok_and(|s| s.trim() == f.sha256) {
                return Ok(());
            }
            // Right size but never checked (copied in by hand, or an interrupted
            // run): hash it once and remember the result.
            if self.verify(&path, f).await? {
                return self.mark(f).await;
            }
            llm_core::log::event("ocr-model-corrupt", serde_json::json!({ "file": f.name }));
            let _ = tokio::fs::remove_file(&path).await;
        }
        self.download(f, &path).await?;
        if !self.verify(&path, f).await? {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(format!("{}: checksum mismatch after download (removed; will retry next time)", f.name));
        }
        self.mark(f).await
    }

    async fn mark(&self, f: &FileSpec) -> Result<(), String> {
        tokio::fs::write(self.marker(f), &f.sha256)
            .await
            .map_err(|e| format!("cannot write {}: {e}", self.marker(f).display()))
    }

    async fn verify(&self, path: &Path, f: &FileSpec) -> Result<bool, String> {
        self.set_progress(Some(Progress { file: f.name.clone(), what: "verifying", done: 0, total: f.size }));
        // Hashing 1 GB is blocking work; progress goes to the TUI through the
        // shared slot from the hashing thread.
        let (p, slot, name, total) = (path.to_path_buf(), self.progress.clone(), f.name.clone(), f.size);
        let sum = tokio::task::spawn_blocking(move || {
            let mut done = 0u64;
            sha256_file(&p, |n| {
                done += n;
                *slot.lock().unwrap() = Some(Progress { file: name.clone(), what: "verifying", done, total });
            })
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Ok(sum == f.sha256)
    }

    async fn download(&self, f: &FileSpec, dest: &Path) -> Result<(), String> {
        let part = dest.with_extension("gguf.part");
        let mut offset = tokio::fs::metadata(&part).await.map_or(0, |m| m.len());
        if offset >= f.size {
            let _ = tokio::fs::remove_file(&part).await;
            offset = 0;
        }
        llm_core::log::event("ocr-model-download", serde_json::json!({ "file": f.name, "resumeAt": offset }));
        let mut url = format!("{}/{}", self.base_url, f.name);
        let mut redirects = 0;
        loop {
            let mut req = Request::get(&url);
            if offset > 0 {
                req = req.header(RANGE, format!("bytes={offset}-"));
            }
            let req = req.body(Full::new(Bytes::new())).map_err(|e| e.to_string())?;
            let resp = self.client.request(req).await.map_err(|e| format!("download of {} failed: {e}", f.name))?;
            let status = resp.status();
            if status.is_redirection() {
                redirects += 1;
                let loc = resp
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| format!("redirect without a Location header for {}", f.name))?;
                url = absolute(&url, loc);
                if redirects > 6 {
                    return Err(format!("too many redirects downloading {}", f.name));
                }
                continue;
            }
            let append = match status {
                StatusCode::PARTIAL_CONTENT => true,
                StatusCode::OK => false, // the server ignored Range: start over
                StatusCode::RANGE_NOT_SATISFIABLE => {
                    let _ = tokio::fs::remove_file(&part).await;
                    offset = 0;
                    continue;
                }
                s => return Err(format!("download of {} failed: HTTP {s}", f.name)),
            };
            let mut file = tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(append)
                .truncate(!append)
                .open(&part)
                .await
                .map_err(|e| format!("cannot write {}: {e}", part.display()))?;
            let mut done = if append { offset } else { 0 };
            let mut body = resp.into_body();
            while let Some(frame) = body.frame().await {
                let frame = frame.map_err(|e| format!("download of {} interrupted: {e}", f.name))?;
                if let Some(data) = frame.data_ref() {
                    file.write_all(data).await.map_err(|e| format!("cannot write {}: {e}", part.display()))?;
                    done += data.len() as u64;
                    self.set_progress(Some(Progress { file: f.name.clone(), what: "downloading", done, total: f.size }));
                }
            }
            file.flush().await.map_err(|e| e.to_string())?;
            drop(file);
            if done != f.size {
                return Err(format!(
                    "download of {} ended after {done} of {} bytes (run again to resume)",
                    f.name, f.size
                ));
            }
            return tokio::fs::rename(&part, dest).await.map_err(|e| format!("cannot move {}: {e}", part.display()));
        }
    }
}

/// Resolves a `Location` header against the URL it answered.
fn absolute(base: &str, location: &str) -> String {
    if location.starts_with("http://") || location.starts_with("https://") {
        return location.to_string();
    }
    let scheme_end = base.find("://").map_or(0, |i| i + 3);
    let host_end = base[scheme_end..].find('/').map_or(base.len(), |i| scheme_end + i);
    if location.starts_with('/') {
        format!("{}{}", &base[..host_end], location)
    } else {
        let dir_end = base.rfind('/').map_or(base.len(), |i| i + 1).max(host_end);
        format!("{}{}", &base[..dir_end], location)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations_resolve_against_the_requesting_url() {
        assert_eq!(absolute("https://h/a/b.gguf", "https://cdn/x?sig=1"), "https://cdn/x?sig=1");
        assert_eq!(absolute("https://h/a/b.gguf", "/cdn/b.gguf"), "https://h/cdn/b.gguf");
        assert_eq!(absolute("https://h/a/b.gguf", "c.gguf"), "https://h/a/c.gguf");
    }
}
