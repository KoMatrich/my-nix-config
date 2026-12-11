//! `llm`: the LLM toolkit's daemon, status view and OCR client in one binary.

mod registry;
mod tui;

use std::path::PathBuf;
use std::process::ExitCode;

use serde_json::json;

const HELP: &str = "\
llm: local LLM toolkit (request-queueing proxy + on-demand OCR)

  llm daemon                          run the service (systemd user unit llm-toolkit)
  llm tui                             live view, one tab per module (q quits)
  llm status [--json]                 one frame of the same, as plain text (or raw JSON)
  llm ocr image PATH                  text of an image (PNG, JPEG, WebP, GIF, TIFF, BMP)
  llm ocr pdf PATH [--pages 1,3-5]    text of a PDF: its text layer, OCR for scans and images
  llm ocr unload                      free the OCR engine's memory now

Jobs queue in the daemon (one at a time by default); Ctrl-C on an `llm ocr` call
leaves the queue or stops the job. Settings are environment variables of the
service, see docs/LLM-TOOLKIT.md.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["daemon"] => daemon(),
        ["tui"] => finish("llm tui", tui::run(false)),
        ["status"] | ["tui", "--once"] => finish("llm status", tui::run(true)),
        ["status", "--json"] => finish("llm status", status_json()),
        ["ocr", rest @ ..] => ocr(rest),
        ["--version"] | ["-V"] => {
            println!("llm {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        [] | ["help" | "--help" | "-h"] => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("llm: unknown command {:?}\n\n{HELP}", other.join(" "));
            ExitCode::from(64)
        }
    }
}

fn finish(who: &str, r: Result<(), String>) -> ExitCode {
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{who}: {e}");
            ExitCode::from(1)
        }
    }
}

fn status_json() -> Result<(), String> {
    let snap = llm_core::client::snapshot()?;
    println!("{}", serde_json::to_string_pretty(&snap).map_err(|e| e.to_string())?);
    Ok(())
}

fn daemon() -> ExitCode {
    let modules = match registry::modules_from_env() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("llm daemon: {e:#}");
            return ExitCode::from(78); // EX_CONFIG
        }
    };
    // One thread: nothing here is CPU-bound, and an idle process should hold as
    // little as possible. (The engine child is tied to this thread's lifetime.)
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
    match rt.block_on(llm_core::daemon::serve(modules)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("llm daemon: {e:#}");
            ExitCode::from(1)
        }
    }
}

/// `~/x` and relative paths mean what they mean to the caller, not to the
/// daemon (which has its own working directory).
fn absolute(arg: &str) -> PathBuf {
    let expanded = match arg.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(arg),
    };
    std::path::absolute(&expanded).unwrap_or(expanded)
}

fn ocr(args: &[&str]) -> ExitCode {
    let (method, params) = match args {
        ["image", path] => ("image", json!({ "path": absolute(path) })),
        ["pdf", path] => ("pdf", json!({ "path": absolute(path) })),
        ["pdf", path, "--pages", spec] => ("pdf", json!({ "path": absolute(path), "pages": spec })),
        ["unload"] => ("unload", json!({})),
        _ => {
            eprintln!("usage: llm ocr image PATH | llm ocr pdf PATH [--pages SPEC] | llm ocr unload");
            return ExitCode::from(64);
        }
    };
    match llm_core::client::call("ocr", method, params) {
        Ok(v) => {
            if let Some(text) = v.as_str() {
                println!("{text}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("llm ocr: {e}");
            ExitCode::from(2)
        }
    }
}
