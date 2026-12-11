//! llm-proxy against a mock upstream that behaves like e-INFRA's LiteLLM: a
//! per-key max_parallel_requests limit, answered with HTTP 429, a
//! `rate_limit_type` header and a 5 hour `retry-after`.
//!
//! These are timing-based, so `nix build` does not run them (a flaky failure
//! would otherwise block a rebuild); run them with `cargo test -p llm-proxy`.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::channel::Channel;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use llm_core::module::{shutdown_pair, ShutdownTrigger};
use llm_core::Module;
use llm_proxy::model::Snapshot;
use llm_proxy::{Config, Proxy};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::sleep;

const LIMIT_MSG: &str = "Rate limit exceeded for api_key: abc123. Limit type: max_parallel_requests. \
                         Current limit: 4, Remaining: 0. Limit resets at: 2026-12-11 04:19:21 UTC";

// ---- mock upstream ------------------------------------------------------------

#[derive(Clone, Copy)]
enum Reject {
    Parallel429,
    Parallel400,
    Rpm429,
}

#[derive(Clone)]
struct MockCfg {
    limit: usize,
    stream_ms: u64,
    chunks: u32,
    stall: bool,
    /// Answer with one JSON body that has a Content-Length (a non-streaming completion).
    json_reply: bool,
    reject: Reject,
    /// Non-zero: stream like a real chat endpoint (role chunk, this many deltas, finish chunk)
    /// instead of the bare `{"chunk":i}` events.
    deltas: usize,
    /// Report `usage` (prompt 321, completion 77) in the stream / JSON body.
    usage: bool,
}

impl Default for MockCfg {
    fn default() -> Self {
        MockCfg { limit: 4, stream_ms: 200, chunks: 4, stall: false, json_reply: false, reject: Reject::Parallel429, deltas: 0, usage: false }
    }
}

#[derive(Default)]
struct MockState {
    inflight: AtomicUsize,
    max: AtomicUsize,
    rejected: AtomicUsize,
    aborted: AtomicUsize,
    hits: AtomicUsize,
    started: Mutex<Vec<String>>,
    auths: Mutex<Vec<String>>,
}

struct Mock {
    state: Arc<MockState>,
    url: String,
}

async fn mock_handle(
    cfg: MockCfg,
    st: Arc<MockState>,
    req: Request<Incoming>,
) -> Result<Response<http_body_util::combinators::UnsyncBoxBody<Bytes, Infallible>>, Infallible> {
    type B = http_body_util::combinators::UnsyncBoxBody<Bytes, Infallible>;
    let full = |s: &str| -> B { Full::new(Bytes::from(s.to_string())).boxed_unsync() };
    st.hits.fetch_add(1, Relaxed);
    if req.method() == Method::GET {
        let mut r = Response::new(full(r#"{"data":[{"id":"m"}]}"#));
        r.headers_mut().insert("content-type", "application/json".parse().unwrap());
        return Ok(r);
    }
    let auth = req.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let body = req.into_body().collect().await.map(|c| c.to_bytes()).unwrap_or_default();
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let id = match &parsed["id"] {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    st.auths.lock().unwrap().push(auth);

    if st.inflight.load(Relaxed) >= cfg.limit {
        st.rejected.fetch_add(1, Relaxed);
        let mut r;
        match cfg.reject {
            Reject::Parallel429 => {
                r = Response::new(full(
                    &json!({"error": {"message": LIMIT_MSG, "type": "throttling_error", "param": null, "code": "429"}})
                        .to_string(),
                ));
                *r.status_mut() = StatusCode::TOO_MANY_REQUESTS;
                r.headers_mut().insert("rate_limit_type", "max_parallel_requests".parse().unwrap());
                r.headers_mut().insert("retry-after", "18000".parse().unwrap());
            }
            Reject::Parallel400 => {
                r = Response::new(full(&json!({"error": {"message": LIMIT_MSG}}).to_string()));
                *r.status_mut() = StatusCode::BAD_REQUEST;
            }
            Reject::Rpm429 => {
                r = Response::new(full(r#"{"error":{"message":"rpm limit"}}"#));
                *r.status_mut() = StatusCode::TOO_MANY_REQUESTS;
                r.headers_mut().insert("rate_limit_type", "rpm".parse().unwrap());
                r.headers_mut().insert("retry-after", "7".parse().unwrap());
            }
        }
        r.headers_mut().insert("content-type", "application/json".parse().unwrap());
        return Ok(r);
    }

    if cfg.json_reply {
        st.started.lock().unwrap().push(id);
        let body = if cfg.usage {
            r#"{"choices":[{"message":{"content":"hi"}}],"usage":{"prompt_tokens":10,"completion_tokens":4}}"#
        } else {
            r#"{"choices":[{"message":{"content":"hi"}}]}"#
        };
        let mut r = Response::new(full(body));
        r.headers_mut().insert("content-type", "application/json".parse().unwrap());
        return Ok(r);
    }

    let now = st.inflight.fetch_add(1, Relaxed) + 1;
    st.max.fetch_max(now, Relaxed);
    st.started.lock().unwrap().push(id.clone());
    let (mut tx, chan) = Channel::<Bytes, Infallible>::new(16);
    let stall = cfg.stall;
    tokio::spawn(async move {
        if stall {
            sleep(Duration::from_secs(30)).await;
            st.inflight.fetch_sub(1, Relaxed);
            return;
        }
        let openai = cfg.deltas > 0;
        let n = if openai { cfg.deltas } else { cfg.chunks as usize };
        let mut frames = Vec::new();
        if openai {
            frames.push(sse(json!({"choices":[{"delta":{"role":"assistant","content":""}}]})));
        }
        for i in 0..n {
            frames.push(if openai {
                let delta = if i < 2 { json!({"reasoning_content":"th"}) } else { json!({"content":"é字"}) };
                sse(json!({"choices":[{"delta":delta}]}))
            } else {
                format!("data: {{\"id\":\"{id}\",\"chunk\":{i}}}\n\n")
            });
        }
        if openai {
            frames.push(sse(json!({"choices":[{"delta":{},"finish_reason":"stop"}]})));
            if cfg.usage {
                frames.push(sse(json!({"choices":[],"usage":{"prompt_tokens":321,"completion_tokens":77}})));
            }
        }
        // one frame per sleep, except the bookkeeping frames around the deltas
        let delta_from = usize::from(openai);
        for (i, frame) in frames.into_iter().enumerate() {
            if i >= delta_from && i < delta_from + n {
                sleep(Duration::from_millis(cfg.stream_ms / n as u64)).await;
            }
            if tx.send_data(Bytes::from(frame)).await.is_err() {
                st.aborted.fetch_add(1, Relaxed);
                st.inflight.fetch_sub(1, Relaxed);
                return;
            }
        }
        let _ = tx.send_data(Bytes::from("data: [DONE]\n\n")).await;
        st.inflight.fetch_sub(1, Relaxed);
    });
    let mut r = Response::new(chan.boxed_unsync());
    r.headers_mut().insert("content-type", "text/event-stream".parse().unwrap());
    Ok(r)
}

fn sse(ev: Value) -> String {
    format!("data: {ev}\n\n")
}

async fn start_mock(cfg: MockCfg) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let state = Arc::new(MockState::default());
    let st = state.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { return };
            let (cfg, st) = (cfg.clone(), st.clone());
            tokio::spawn(async move {
                let svc = service_fn(move |r| mock_handle(cfg.clone(), st.clone(), r));
                let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), svc).await;
            });
        }
    });
    Mock { state, url }
}

// ---- the proxy under test -------------------------------------------------------

struct Gate {
    addr: SocketAddr,
    proxy: Arc<Proxy>,
    _trigger: ShutdownTrigger,
}

impl Gate {
    fn status(&self) -> Snapshot {
        serde_json::from_value(self.proxy.snapshot()).unwrap()
    }
    fn stats_http(&self) -> impl std::future::Future<Output = Value> {
        let addr = self.addr;
        async move {
            let mut r = get(addr, "/_gate/stats").await;
            serde_json::from_str(&r.text().await).unwrap()
        }
    }
}

async fn start_gate(upstream: &str, tweak: impl FnOnce(&mut Config)) -> Gate {
    llm_core::log::capture_start();
    let mut cfg = Config {
        upstream: upstream.to_string(),
        slots: 4,
        idle: Duration::from_secs(5),
        max_duration: Duration::from_secs(30),
        max_queue: Duration::from_secs(30),
        retry_base: Duration::from_millis(20),
        retry_max: Duration::from_millis(80),
        retry_total: Duration::from_secs(10),
        ..Config::default()
    };
    tweak(&mut cfg);
    let proxy = Proxy::new(cfg).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (trigger, shutdown) = shutdown_pair();
    let p = proxy.clone();
    tokio::spawn(async move { p.serve(listener, shutdown).await });
    Gate { addr, proxy, _trigger: trigger }
}

// ---- a deliberately dumb HTTP client: we need to drop sockets mid-flight ----------

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    stream: TcpStream,
    buffered: Vec<u8>,
}

impl Resp {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    /// Whatever arrives next; empty at EOF.
    async fn chunk(&mut self) -> Vec<u8> {
        if !self.buffered.is_empty() {
            return std::mem::take(&mut self.buffered);
        }
        let mut buf = vec![0u8; 8192];
        let n = self.stream.read(&mut buf).await.unwrap_or(0);
        buf.truncate(n);
        buf
    }
    /// The raw body (chunked framing included) until the connection ends.
    async fn text(&mut self) -> String {
        let mut out = std::mem::take(&mut self.buffered);
        let mut buf = vec![0u8; 8192];
        loop {
            match self.stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }
}

async fn send(addr: SocketAddr, method: &str, path: &str, auth: Option<&str>, body: &str) -> Resp {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: gate\r\nConnection: close\r\n");
    if let Some(a) = auth {
        req += &format!("Authorization: {a}\r\n");
    }
    if !body.is_empty() {
        req += &format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len());
    }
    req += "\r\n";
    req += body;
    s.write_all(req.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    let mut buf = [0u8; 4096];
    let end = loop {
        let n = s.read(&mut buf).await.unwrap();
        assert!(n > 0, "connection closed before the response headers");
        head.extend_from_slice(&buf[..n]);
        if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
    };
    let text = String::from_utf8_lossy(&head[..end]).into_owned();
    let mut lines = text.lines();
    let status = lines.next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    Resp { status, headers, stream: s, buffered: head[end + 4..].to_vec() }
}

async fn get(addr: SocketAddr, path: &str) -> Resp {
    send(addr, "GET", path, Some("Bearer secret-token-1"), "").await
}

async fn post(addr: SocketAddr, id: impl ToString, model: &str, auth: &str) -> Resp {
    let body = json!({"id": id.to_string(), "model": model, "stream": true,
                      "messages": [{"role": "user", "content": "SECRET PROMPT"}]});
    send(addr, "POST", "/v1/chat/completions", Some(auth), &body.to_string()).await
}

const AUTH: &str = "Bearer secret-token-1";

fn logs_for(model: &str) -> Vec<Value> {
    llm_core::log::captured().into_iter().filter(|e| e["model"] == model).collect()
}

// ---- tests ------------------------------------------------------------------------

#[tokio::test]
async fn ten_concurrent_streams_never_exceed_four_upstream_and_all_succeed() {
    let m = start_mock(MockCfg::default()).await;
    let g = start_gate(&m.url, |_| {}).await;
    let mut joins = Vec::new();
    for i in 0..10 {
        let addr = g.addr;
        joins.push(tokio::spawn(async move {
            let mut r = post(addr, i, "t-ten", AUTH).await;
            (r.status, r.text().await)
        }));
    }
    for j in joins {
        let (status, body) = j.await.unwrap();
        assert_eq!(status, 200);
        assert!(body.contains("[DONE]"));
    }
    assert!(m.state.max.load(Relaxed) <= 4, "max in flight upstream was {}", m.state.max.load(Relaxed));
    assert_eq!(m.state.max.load(Relaxed), 4, "should actually use all 4 slots");
    assert_eq!(m.state.rejected.load(Relaxed), 0, "the proxy must never forward a rejection");
}

#[tokio::test]
async fn requests_are_served_first_come_first_served() {
    let m = start_mock(MockCfg { stream_ms: 100, ..Default::default() }).await;
    let g = start_gate(&m.url, |c| c.slots = 1).await;
    let mut joins = Vec::new();
    for i in 0..5 {
        let addr = g.addr;
        joins.push(tokio::spawn(async move { post(addr, i, "t-fifo", AUTH).await.text().await }));
        sleep(Duration::from_millis(15)).await;
    }
    for j in joins {
        j.await.unwrap();
    }
    assert_eq!(*m.state.started.lock().unwrap(), ["0", "1", "2", "3", "4"]);
}

#[tokio::test]
async fn a_client_that_leaves_the_queue_is_never_sent_upstream_and_frees_no_phantom_slot() {
    let m = start_mock(MockCfg { stream_ms: 300, ..Default::default() }).await;
    let g = start_gate(&m.url, |c| c.slots = 1).await;
    let addr = g.addr;
    let first = tokio::spawn(async move { post(addr, "a", "t-leave", AUTH).await.text().await });
    sleep(Duration::from_millis(30)).await;
    let queued = tokio::spawn(async move { post(addr, "b", "t-leave", AUTH).await.status });
    sleep(Duration::from_millis(30)).await;
    queued.abort(); // drops the socket while the request is still waiting for a slot
    let _ = queued.await;
    first.await.unwrap();
    let mut r = post(addr, "c", "t-leave", AUTH).await;
    assert_eq!(r.status, 200);
    r.text().await;
    assert_eq!(*m.state.started.lock().unwrap(), ["a", "c"]);
    sleep(Duration::from_millis(50)).await;
    let st = g.status();
    assert_eq!(st.keys.values().next().unwrap().inflight, 0);
    assert_eq!(st.keys.values().next().unwrap().queued, 0);
    assert_eq!(st.total.aborted, 1);
}

#[tokio::test]
async fn client_abort_mid_stream_closes_the_upstream_request_and_frees_the_slot() {
    let m = start_mock(MockCfg { stream_ms: 2000, chunks: 20, ..Default::default() }).await;
    let g = start_gate(&m.url, |c| c.slots = 1).await;
    let mut r = post(g.addr, "a", "t-abort", AUTH).await;
    assert!(!r.chunk().await.is_empty());
    drop(r); // the client goes away
    sleep(Duration::from_millis(400)).await;
    assert_eq!(m.state.aborted.load(Relaxed), 1, "upstream saw the disconnect");
    let r2 = tokio::time::timeout(Duration::from_secs(2), post(g.addr, "b", "t-abort", AUTH))
        .await
        .expect("must not wait for a leaked slot");
    assert_eq!(r2.status, 200);
}

#[tokio::test]
async fn upstream_rejection_is_retried_and_the_client_never_sees_429() {
    // one slot of the key is taken by someone else
    let m = start_mock(MockCfg { limit: 3, stream_ms: 150, ..Default::default() }).await;
    let g = start_gate(&m.url, |c| c.slots = 4).await;
    let mut joins = Vec::new();
    for i in 0..8 {
        let addr = g.addr;
        joins.push(tokio::spawn(async move {
            let mut r = post(addr, i, "t-retry", AUTH).await;
            (r.status, r.text().await)
        }));
    }
    for j in joins {
        assert_eq!(j.await.unwrap().0, 200);
    }
    assert!(m.state.rejected.load(Relaxed) > 0, "scenario must really trigger rejections");
    assert!(
        logs_for("t-retry").iter().any(|e| e["event"] == "retry"),
        "the first retry of a call is logged"
    );
}

#[tokio::test]
async fn a_400_carrying_the_max_parallel_requests_text_is_retried_as_well() {
    let m = start_mock(MockCfg { limit: 1, stream_ms: 100, reject: Reject::Parallel400, ..Default::default() }).await;
    let g = start_gate(&m.url, |c| c.slots = 3).await;
    let mut joins = Vec::new();
    for i in 0..3 {
        let addr = g.addr;
        joins.push(tokio::spawn(async move { post(addr, i, "t-400", AUTH).await.status }));
    }
    for j in joins {
        assert_eq!(j.await.unwrap(), 200);
    }
}

#[tokio::test]
async fn other_rate_limits_are_passed_through_untouched() {
    let m = start_mock(MockCfg { limit: 0, reject: Reject::Rpm429, ..Default::default() }).await;
    let g = start_gate(&m.url, |_| {}).await;
    let mut r = post(g.addr, "a", "t-rpm", AUTH).await;
    assert_eq!(r.status, 429);
    assert_eq!(r.header("retry-after"), Some("7"));
    assert!(r.text().await.ends_with(r#"{"error":{"message":"rpm limit"}}"#));
    assert_eq!(m.state.hits.load(Relaxed), 1, "no retry");
}

#[tokio::test]
async fn after_retry_total_a_persistent_parallel_limit_rejection_is_returned() {
    let m = start_mock(MockCfg { limit: 0, ..Default::default() }).await;
    let g = start_gate(&m.url, |c| c.retry_total = Duration::from_millis(200)).await;
    let mut r = post(g.addr, "a", "t-giveup", AUTH).await;
    assert_eq!(r.status, 429);
    assert!(r.text().await.contains("max_parallel_requests"));
}

#[tokio::test]
async fn chunks_are_streamed_through_not_buffered_until_the_end() {
    let m = start_mock(MockCfg { stream_ms: 1000, chunks: 5, ..Default::default() }).await;
    let g = start_gate(&m.url, |_| {}).await;
    let t0 = Instant::now();
    let mut r = post(g.addr, "a", "t-stream", AUTH).await;
    assert!(!r.chunk().await.is_empty());
    assert!(t0.elapsed() < Duration::from_millis(700), "first chunk took {:?}", t0.elapsed());
}

#[tokio::test]
async fn an_upstream_that_goes_silent_is_cut_off_and_its_slot_freed() {
    let m = start_mock(MockCfg { stall: true, ..Default::default() }).await;
    let g = start_gate(&m.url, |c| {
        c.slots = 1;
        c.idle = Duration::from_millis(150);
    })
    .await;
    let mut r = post(g.addr, "a", "t-idle", AUTH).await;
    let body = r.text().await;
    assert!(!body.ends_with("0\r\n\r\n"), "the stream must be severed, not ended cleanly: {body:?}");
    sleep(Duration::from_millis(50)).await;
    assert_eq!(g.status().keys.values().next().unwrap().inflight, 0);
    assert!(logs_for("t-idle").iter().any(|e| e["event"] == "done" && e["outcome"] == "idle-timeout"));
}

#[tokio::test]
async fn waiting_longer_than_max_queue_gives_a_clear_503() {
    let m = start_mock(MockCfg { stream_ms: 600, ..Default::default() }).await;
    let g = start_gate(&m.url, |c| {
        c.slots = 1;
        c.max_queue = Duration::from_millis(100);
    })
    .await;
    let addr = g.addr;
    let first = tokio::spawn(async move { post(addr, "a", "t-503", AUTH).await.text().await });
    sleep(Duration::from_millis(20)).await;
    let mut r = post(g.addr, "b", "t-503", AUTH).await;
    assert_eq!(r.status, 503);
    assert!(r.text().await.contains("llm-proxy"));
    first.await.unwrap();
}

#[tokio::test]
async fn model_listing_is_not_gated_and_gate_status_reports_the_queue() {
    let m = start_mock(MockCfg { stream_ms: 500, ..Default::default() }).await;
    let g = start_gate(&m.url, |c| c.slots = 1).await;
    let addr = g.addr;
    let busy = tokio::spawn(async move { post(addr, "a", "t-status", AUTH).await.text().await });
    let waiting = tokio::spawn(async move { post(addr, "b", "t-status", AUTH).await.text().await });
    sleep(Duration::from_millis(60)).await;
    let models = get(g.addr, "/v1/models").await;
    assert_eq!(models.status, 200);
    let mut s = get(g.addr, "/_gate/status").await;
    assert_eq!(s.status, 200);
    let v: Value = serde_json::from_str(&s.text().await).expect("status endpoint serves JSON");
    let k = v["keys"].as_object().unwrap().values().next().unwrap();
    assert_eq!(v["slots"], 1);
    assert_eq!(k["inflight"], 1);
    assert_eq!(k["queued"], 1);
    assert!(k["oldestWaitMs"].as_u64().unwrap() > 0);
    busy.await.unwrap();
    waiting.await.unwrap();
}

#[tokio::test]
async fn authorization_is_forwarded_but_neither_tokens_nor_prompts_are_logged() {
    let m = start_mock(MockCfg::default()).await;
    let g = start_gate(&m.url, |_| {}).await;
    post(g.addr, "a", "t-secret", AUTH).await.text().await;
    sleep(Duration::from_millis(50)).await;
    assert_eq!(*m.state.auths.lock().unwrap(), [AUTH]);
    let dump = serde_json::to_string(&llm_core::log::captured()).unwrap();
    assert!(!dump.contains("secret-token-1"), "token leaked into logs");
    assert!(!dump.contains("SECRET PROMPT"), "prompt leaked into logs");
    assert!(logs_for("t-secret").iter().any(|e| e["event"] == "done" && e["status"] == 200));
}

#[tokio::test]
async fn unreachable_upstream_gives_a_502_and_does_not_leak_the_slot() {
    let g = start_gate("http://127.0.0.1:1", |c| c.slots = 1).await;
    for i in 0..3 {
        let mut r = tokio::time::timeout(Duration::from_secs(5), post(g.addr, i, "t-502", AUTH))
            .await
            .expect("a leaked slot would hang the next request");
        assert_eq!(r.status, 502);
        r.text().await;
    }
}

#[tokio::test]
async fn stats_count_calls_local_waiting_and_peaks() {
    let m = start_mock(MockCfg { stream_ms: 250, ..Default::default() }).await;
    let g = start_gate(&m.url, |_| {}).await;
    let mut joins = Vec::new();
    for i in 0..10 {
        let addr = g.addr;
        joins.push(tokio::spawn(async move { post(addr, i, "t-stats", AUTH).await.text().await }));
    }
    for j in joins {
        j.await.unwrap();
    }
    sleep(Duration::from_millis(50)).await;
    let st = g.stats_http().await;
    assert_eq!(st["total"]["requests"], 10);
    let per_minute: u64 = st["minutes"].as_array().unwrap().iter().map(|m| m["requests"].as_u64().unwrap()).sum();
    assert_eq!(per_minute, 10, "per-minute buckets add up to the total");
    assert_eq!(st["minutes"].as_array().unwrap().len(), 60);
    assert!(st["total"]["queued"].as_u64().unwrap() >= 6, "6 of 10 had to wait: {}", st["total"]["queued"]);
    assert!(st["total"]["waitMs"].as_u64().unwrap() > 0 && st["total"]["maxWaitMs"].as_u64().unwrap() > 0);
    assert_eq!(st["total"]["rejected"], 0);
    assert_eq!(st["total"]["failed"], 0);
    assert_eq!(st["peak"]["inflight"], 4);
    assert!(st["peak"]["queued"].as_u64().unwrap() >= 5);
    assert_eq!(st["slots"], 4);
}

#[tokio::test]
async fn stats_count_upstream_rejections_the_proxy_absorbed() {
    // upstream allows 1 although the proxy lets 4 through: the other 3 get 429s
    let m = start_mock(MockCfg { limit: 1, stream_ms: 60, ..Default::default() }).await;
    let g = start_gate(&m.url, |_| {}).await;
    let mut joins = Vec::new();
    for i in 0..4 {
        let addr = g.addr;
        joins.push(tokio::spawn(async move {
            let mut r = post(addr, i, "t-absorb", AUTH).await;
            let s = r.status;
            r.text().await;
            s
        }));
    }
    for j in joins {
        assert_eq!(j.await.unwrap(), 200);
    }
    sleep(Duration::from_millis(50)).await;
    let st = g.stats_http().await;
    assert!(st["total"]["rejected"].as_u64().unwrap() >= 3, "rejections counted: {}", st["total"]["rejected"]);
    let hit = st["total"]["hitLimit"].as_u64().unwrap();
    assert!((3..=4).contains(&hit));
    assert_eq!(st["total"]["requests"], 4);
    assert_eq!(st["total"]["failed"], 0);
}

#[tokio::test]
async fn stats_count_timeouts_as_failures_and_clients_leaving_as_aborts() {
    let m = start_mock(MockCfg { stream_ms: 2000, ..Default::default() }).await;
    let g = start_gate(&m.url, |c| {
        c.slots = 1;
        c.max_queue = Duration::from_millis(100);
    })
    .await;
    let addr = g.addr;
    let first = tokio::spawn(async move { post(addr, 0, "t-fail", AUTH).await });
    sleep(Duration::from_millis(30)).await;
    let mut late = post(g.addr, 1, "t-fail", AUTH).await;
    assert_eq!(late.status, 503);
    late.text().await;
    let gone = tokio::spawn(async move { post(addr, 2, "t-fail", AUTH).await.status });
    sleep(Duration::from_millis(30)).await;
    gone.abort();
    let _ = gone.await;
    drop(first.await.unwrap());
    sleep(Duration::from_millis(100)).await;
    let st = g.status();
    assert_eq!(st.total.failed, 1, "queue timeout");
    assert!(st.total.aborted >= 1, "client left");
}

#[tokio::test]
async fn stats_never_contain_tokens_or_prompts() {
    let m = start_mock(MockCfg { stream_ms: 20, ..Default::default() }).await;
    let g = start_gate(&m.url, |_| {}).await;
    post(g.addr, 0, "t-nostats", AUTH).await.text().await;
    let text = g.stats_http().await.to_string();
    assert!(!text.contains("secret-token") && !text.contains("SECRET PROMPT"));
}

#[tokio::test]
async fn a_response_with_a_content_length_is_recorded_as_ok_and_frees_its_slot() {
    // hyper stops polling a body once content-length bytes went out, so this
    // only works if the end is noticed from the last data frame.
    let m = start_mock(MockCfg { json_reply: true, ..Default::default() }).await;
    let g = start_gate(&m.url, |c| c.slots = 1).await;
    for i in 0..3 {
        let mut r = post(g.addr, i, "t-clen", AUTH).await;
        assert_eq!(r.status, 200);
        assert!(r.header("content-length").is_some(), "the scenario needs a non-chunked reply");
        assert!(r.text().await.contains("\"hi\""));
    }
    sleep(Duration::from_millis(100)).await;
    let st = g.status();
    assert_eq!(st.total.requests, 3);
    assert_eq!(st.total.aborted, 0, "a normal reply is not an abandoned one");
    assert_eq!(st.total.failed, 0);
    assert_eq!(st.keys.values().next().unwrap().inflight, 0);
    let done: Vec<_> = logs_for("t-clen").into_iter().filter(|e| e["event"] == "done").collect();
    assert_eq!(done.len(), 3);
    assert!(done.iter().all(|e| e["outcome"] == "ok"), "{done:?}");
}

#[tokio::test]
async fn an_ungated_reply_is_logged_as_ok_too() {
    let m = start_mock(MockCfg::default()).await;
    let g = start_gate(&m.url, |_| {}).await;
    let before = llm_core::log::captured().len();
    let mut r = get(g.addr, "/v1/models").await;
    assert_eq!(r.status, 200);
    r.text().await;
    sleep(Duration::from_millis(100)).await;
    let new: Vec<_> = llm_core::log::captured().into_iter().skip(before).filter(|e| e["event"] == "done" && e["key"] != "anon").collect();
    assert!(new.iter().any(|e| e["outcome"] == "ok" && e["status"] == 200), "{new:?}");
}

// ---- token metering -----------------------------------------------------------------

#[tokio::test]
async fn tokens_are_estimated_from_streamed_chunks_when_no_usage_is_sent() {
    let m = start_mock(MockCfg { deltas: 12, stream_ms: 240, ..Default::default() }).await;
    let g = start_gate(&m.url, |_| {}).await;
    post(g.addr, 0, "t-tok-est", AUTH).await.text().await;
    sleep(Duration::from_millis(50)).await;
    let st = g.stats_http().await;
    let t = &st["total"];
    assert_eq!(t["outTokens"], 12, "role and finish chunks carry no output: {t}");
    assert_eq!(t["estReqs"], 1);
    assert_eq!(t["inTokens"], 0);
    assert_eq!(t["ttftN"], 1);
    let speed = 1000.0 * t["genTokens"].as_f64().unwrap() / t["genMs"].as_f64().unwrap();
    assert!((20.0..120.0).contains(&speed), "mock streams 50 tok/s, saw {speed}");
    let per_minute: u64 = st["minutes"].as_array().unwrap().iter().map(|m| m["outTokens"].as_u64().unwrap()).sum();
    assert_eq!(per_minute, 12);
    let done = logs_for("t-tok-est").into_iter().find(|e| e["event"] == "done").unwrap();
    assert_eq!((&done["outTokens"], &done["estimated"]), (&json!(12), &json!(true)));
}

#[tokio::test]
async fn usage_from_the_upstream_replaces_the_estimate() {
    let m = start_mock(MockCfg { deltas: 5, usage: true, stream_ms: 50, ..Default::default() }).await;
    let g = start_gate(&m.url, |_| {}).await;
    post(g.addr, 0, "t-tok-usage", AUTH).await.text().await;
    sleep(Duration::from_millis(50)).await;
    let t = g.stats_http().await["total"].clone();
    assert_eq!((&t["outTokens"], &t["inTokens"], &t["estReqs"]), (&json!(77), &json!(321), &json!(0)));
}

#[tokio::test]
async fn a_non_streaming_reply_is_metered_from_its_usage() {
    // The body has a Content-Length: the call ends on the last frame, which must still be metered.
    let m = start_mock(MockCfg { json_reply: true, usage: true, ..Default::default() }).await;
    let g = start_gate(&m.url, |_| {}).await;
    post(g.addr, 0, "t-tok-json", AUTH).await.text().await;
    sleep(Duration::from_millis(50)).await;
    let t = g.stats_http().await["total"].clone();
    assert_eq!((&t["outTokens"], &t["inTokens"], &t["genMs"]), (&json!(4), &json!(10), &json!(0)));
}

#[tokio::test]
async fn calls_in_progress_are_listed_until_they_end_and_never_show_prompts() {
    let m = start_mock(MockCfg { stall: true, ..Default::default() }).await;
    let g = start_gate(&m.url, |c| c.slots = 1).await;
    let first = post(g.addr, "a", "t-live", AUTH).await; // holds the only slot, never answers
    let addr = g.addr;
    let queued = tokio::spawn(async move { post(addr, "b", "t-live", AUTH).await });
    sleep(Duration::from_millis(300)).await;

    let st = g.stats_http().await;
    let active = st["active"].as_array().unwrap();
    let states: Vec<_> = active.iter().map(|a| a["state"].as_str().unwrap()).collect();
    assert_eq!(states, ["waiting", "queued"], "oldest first: {active:?}");
    assert_eq!(active[0]["model"], "t-live");
    assert!(active[0]["silentMs"].as_u64().unwrap() >= 250, "silent since it was sent: {active:?}");
    assert_eq!(active[0]["tokens"], 0);
    let text = st.to_string();
    assert!(!text.contains("SECRET PROMPT") && !text.contains("secret-token"));

    drop(first);
    queued.abort();
    sleep(Duration::from_millis(300)).await;
    assert!(g.stats_http().await["active"].as_array().unwrap().is_empty(), "finished calls leave the list");
}

#[tokio::test]
async fn the_live_rate_follows_streamed_output() {
    let m = start_mock(MockCfg { deltas: 400, stream_ms: 4000, ..Default::default() }).await;
    let g = start_gate(&m.url, |_| {}).await;
    let mut r = post(g.addr, 0, "t-rate", AUTH).await;
    sleep(Duration::from_millis(2500)).await;
    let st = g.stats_http().await;
    let rate = st["rate"]["now"].as_f64().unwrap();
    assert!(rate > 30.0, "100 chunks/s are streaming, saw {rate}/s");
    assert_eq!(st["active"][0]["state"], "streaming");
    assert!(st["active"][0]["tokens"].as_u64().unwrap() > 100);
    r.text().await;
}
