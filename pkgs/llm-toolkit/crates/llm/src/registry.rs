//! The one place that knows which modules exist. Adding a module = a new
//! crate that exports `panel()` and a `Module`, plus a line in each function.

use std::sync::Arc;

use llm_core::{Module, Panel};

/// Every tab the TUI can show, in display order.
pub fn panels() -> Vec<Panel> {
    vec![llm_proxy::panel(), llm_ocr::panel()]
}

/// The modules named in `LLM_MODULES` (default: all), built from their
/// environment settings.
pub fn modules_from_env() -> anyhow::Result<Vec<Arc<dyn Module>>> {
    let wanted = std::env::var("LLM_MODULES").unwrap_or_else(|_| "proxy,ocr".into());
    let mut out: Vec<Arc<dyn Module>> = Vec::new();
    for name in wanted.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match name {
            "proxy" => out.push(llm_proxy::Proxy::new(llm_proxy::Config::from_env()?)?),
            "ocr" => out.push(llm_ocr::Ocr::new(llm_ocr::Config::from_env()?)),
            other => anyhow::bail!("LLM_MODULES: unknown module {other:?} (known: proxy, ocr)"),
        }
    }
    anyhow::ensure!(!out.is_empty(), "LLM_MODULES names no module");
    Ok(out)
}
