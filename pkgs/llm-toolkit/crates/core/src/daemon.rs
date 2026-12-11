//! The daemon: hosts the modules and serves the control socket.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedReadHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::mpsc;

use crate::log::event;
use crate::module::{shutdown_pair, Module};
use crate::paths::socket_path;
use crate::proto::{Reply, Request, Snapshot};

const MAX_REQUEST_BYTES: u64 = 1 << 20;

struct Daemon {
    modules: BTreeMap<&'static str, Arc<dyn Module>>,
    started: Instant,
}

impl Daemon {
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            version: env!("CARGO_PKG_VERSION").into(),
            uptime_s: self.started.elapsed().as_secs(),
            modules: self.modules.iter().map(|(n, m)| ((*n).to_string(), m.snapshot())).collect(),
        }
    }
}

/// Runs until SIGTERM/SIGINT or until a module's `run` ends. Returns an error
/// in the second case so the process exits non-zero and systemd restarts it.
pub async fn serve(modules: Vec<Arc<dyn Module>>) -> anyhow::Result<()> {
    let path = socket_path();
    if path.exists() {
        // A live daemon answers; a stale socket file from a crash does not.
        if std::os::unix::net::UnixStream::connect(&path).is_ok() {
            anyhow::bail!("another llm-toolkit daemon is already listening on {}", path.display());
        }
        let _ = std::fs::remove_file(&path);
    }
    let listener = UnixListener::bind(&path)
        .map_err(|e| anyhow::anyhow!("cannot bind {}: {e}", path.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }

    let daemon = Arc::new(Daemon {
        modules: modules.iter().map(|m| (m.name(), m.clone())).collect(),
        started: Instant::now(),
    });
    let (trigger, shutdown) = shutdown_pair();
    let (done_tx, mut done_rx) = mpsc::unbounded_channel();
    let mut tasks = Vec::new();
    for m in modules {
        let (name, tx, sd) = (m.name(), done_tx.clone(), shutdown.clone());
        tasks.push(tokio::spawn(async move {
            let _ = tx.send((name, m.run(sd).await));
        }));
    }
    drop(done_tx);
    event(
        "daemon-started",
        json!({ "socket": path, "modules": daemon.modules.keys().collect::<Vec<_>>() }),
    );

    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let mut failure: Option<anyhow::Error> = None;
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => { tokio::spawn(connection(daemon.clone(), stream)); }
                Err(e) => event("accept-error", json!({ "message": e.to_string() })),
            },
            _ = term.recv() => break,
            _ = int.recv() => break,
            Some((name, result)) = done_rx.recv() => {
                failure = Some(match result {
                    Err(e) => anyhow::anyhow!("module {name} failed: {e:#}"),
                    Ok(()) => anyhow::anyhow!("module {name} stopped unexpectedly"),
                });
                break;
            }
        }
    }

    trigger.fire();
    let drain = async {
        for t in tasks {
            let _ = t.await;
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(3), drain).await;
    let _ = std::fs::remove_file(&path);
    event("daemon-stopped", json!({}));
    failure.map_or(Ok(()), Err)
}

/// Resolves when the peer closes its end (or the socket errors).
async fn closed(r: &mut BufReader<OwnedReadHalf>) {
    let mut sink = [0u8; 256];
    loop {
        match r.read(&mut sink).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
    }
}

async fn write_reply(w: &mut tokio::net::unix::OwnedWriteHalf, reply: &Reply) -> bool {
    let Ok(mut line) = serde_json::to_string(reply) else { return false };
    line.push('\n');
    w.write_all(line.as_bytes()).await.is_ok()
}

async fn connection(daemon: Arc<Daemon>, stream: UnixStream) {
    let (r, mut w) = stream.into_split();
    let mut r = BufReader::new(r);
    let mut line = String::new();
    match (&mut r).take(MAX_REQUEST_BYTES).read_line(&mut line).await {
        Ok(0) | Err(_) => return,
        Ok(_) => {}
    }
    let request: Request = match serde_json::from_str(&line) {
        Ok(q) => q,
        Err(e) => {
            write_reply(&mut w, &Reply::err(format!("bad request: {e}"))).await;
            return;
        }
    };
    match request {
        Request::Snapshot => {
            write_reply(&mut w, &Reply::snapshot(daemon.snapshot())).await;
        }
        Request::Subscribe { interval_ms } => {
            let every = Duration::from_millis(interval_ms.unwrap_or(1000).clamp(200, 60_000));
            loop {
                if !write_reply(&mut w, &Reply::snapshot(daemon.snapshot())).await {
                    return;
                }
                tokio::select! {
                    _ = tokio::time::sleep(every) => {}
                    _ = closed(&mut r) => return,
                }
            }
        }
        Request::Call { module, method, params } => {
            let Some(m) = daemon.modules.get(module.as_str()).cloned() else {
                write_reply(&mut w, &Reply::err(format!("no module named {module:?}"))).await;
                return;
            };
            let call = m.call(method, params);
            tokio::select! {
                result = call => {
                    let reply = match result {
                        Ok(v) => Reply::result(v),
                        Err(e) => Reply::err(e),
                    };
                    write_reply(&mut w, &reply).await;
                }
                // The caller gave up (Ctrl-C): dropping `call` leaves any
                // queue and stops the work.
                _ = closed(&mut r) => {}
            }
        }
    }
}
