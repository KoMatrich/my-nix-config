//! Where the daemon's control socket lives.

use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

/// `$LLM_TOOLKIT_SOCKET`, else `<runtime dir>/llm-toolkit.sock`, where the
/// runtime dir is `$XDG_RUNTIME_DIR`, or `/run/user/<uid>` when that is not set
/// (a subprocess of an agent often has a trimmed environment). Only without
/// either does it fall back to a per-uid file in `/tmp`.
pub fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("LLM_TOOLKIT_SOCKET") {
        return p.into();
    }
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir).join("llm-toolkit.sock");
    }
    let uid = std::fs::metadata("/proc/self").map_or(0, |m| m.uid());
    let run = PathBuf::from(format!("/run/user/{uid}"));
    if run.is_dir() {
        return run.join("llm-toolkit.sock");
    }
    PathBuf::from(format!("/tmp/llm-toolkit-{uid}.sock"))
}

/// `$XDG_CACHE_HOME/llm-toolkit` (default `~/.cache/llm-toolkit`): big,
/// re-downloadable files such as model weights.
pub fn cache_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("LLM_TOOLKIT_CACHE") {
        return p.into();
    }
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/tmp".into())).join(".cache")
    });
    base.join("llm-toolkit")
}
