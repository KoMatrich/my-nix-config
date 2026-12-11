//! Blocking client for the control socket. The CLI and the TUI use it, so a
//! short-lived `llm ocr ...` never starts an async runtime.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use serde_json::Value;

use crate::paths::socket_path;
use crate::proto::{Reply, Request, Snapshot};

pub fn connect() -> Result<UnixStream, String> {
    let path = socket_path();
    UnixStream::connect(&path).map_err(|e| {
        format!(
            "cannot reach the llm-toolkit daemon at {} ({e}). Is it running? \
             systemctl --user status llm-toolkit",
            path.display()
        )
    })
}

fn send(stream: &mut UnixStream, req: &Request) -> Result<(), String> {
    let mut line = serde_json::to_string(req).map_err(|e| e.to_string())?;
    line.push('\n');
    stream.write_all(line.as_bytes()).map_err(|e| format!("cannot send request: {e}"))
}

fn read_reply(reader: &mut BufReader<UnixStream>) -> Result<Reply, String> {
    let mut line = String::new();
    let n = reader.read_line(&mut line).map_err(|e| format!("cannot read reply: {e}"))?;
    if n == 0 {
        return Err("the daemon closed the connection (restarted?)".into());
    }
    serde_json::from_str(&line).map_err(|e| format!("malformed reply: {e}"))
}

pub fn snapshot() -> Result<Snapshot, String> {
    let mut stream = connect()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    send(&mut stream, &Request::Snapshot)?;
    let reply = read_reply(&mut BufReader::new(stream))?;
    reply.snapshot.ok_or_else(|| reply.error.unwrap_or_else(|| "empty reply".into()))
}

/// Calls a module method and waits for the result, however long a queue ahead
/// of it takes. Closing this process (Ctrl-C) cancels the job in the daemon.
pub fn call(module: &str, method: &str, params: Value) -> Result<Value, String> {
    let mut stream = connect()?;
    send(
        &mut stream,
        &Request::Call { module: module.into(), method: method.into(), params },
    )?;
    let reply = read_reply(&mut BufReader::new(stream))?;
    if reply.ok {
        Ok(reply.result.unwrap_or(Value::Null))
    } else {
        Err(reply.error.unwrap_or_else(|| "failed".into()))
    }
}

/// Streams snapshots to `on_snapshot` until it returns `false`, the daemon
/// goes away or the read fails. The returned error says why it stopped.
pub fn subscribe(interval_ms: u64, mut on_snapshot: impl FnMut(Snapshot) -> bool) -> String {
    let mut stream = match connect() {
        Ok(s) => s,
        Err(e) => return e,
    };
    if let Err(e) = send(&mut stream, &Request::Subscribe { interval_ms: Some(interval_ms) }) {
        return e;
    }
    let mut reader = BufReader::new(stream);
    loop {
        match read_reply(&mut reader) {
            Ok(Reply { snapshot: Some(s), .. }) => {
                if !on_snapshot(s) {
                    return String::new();
                }
            }
            Ok(r) => return r.error.unwrap_or_else(|| "unexpected reply".into()),
            Err(e) => return e,
        }
    }
}
