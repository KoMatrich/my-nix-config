//! The trait a daemon module implements.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::watch;

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Resolves when the daemon is shutting down.
#[derive(Clone)]
pub struct Shutdown(watch::Receiver<bool>);

pub struct ShutdownTrigger(watch::Sender<bool>);

pub fn shutdown_pair() -> (ShutdownTrigger, Shutdown) {
    let (tx, rx) = watch::channel(false);
    (ShutdownTrigger(tx), Shutdown(rx))
}

impl ShutdownTrigger {
    pub fn fire(&self) {
        let _ = self.0.send(true);
    }
}

impl Shutdown {
    pub async fn wait(&mut self) {
        while !*self.0.borrow_and_update() {
            if self.0.changed().await.is_err() {
                return; // trigger dropped: treat as shutdown
            }
        }
    }
}

pub trait Module: Send + Sync + 'static {
    /// Key in the snapshot and in `Call` requests (`proxy`, `ocr`).
    fn name(&self) -> &'static str;

    /// The module's long-running part (its listeners). Returning an error is
    /// fatal for the daemon: systemd then restarts it, which is what you want
    /// for e.g. a port that is still held by a previous instance.
    fn run(self: Arc<Self>, shutdown: Shutdown) -> BoxFuture<anyhow::Result<()>>;

    /// Cheap, lock-light state for the TUI and `llm status`.
    fn snapshot(&self) -> Value;

    /// A method callable from the CLI. Dropping the future cancels the call.
    fn call(self: Arc<Self>, method: String, _params: Value) -> BoxFuture<Result<Value, String>> {
        let name = self.name();
        Box::pin(async move { Err(format!("module {name} has no method {method:?}")) })
    }
}
