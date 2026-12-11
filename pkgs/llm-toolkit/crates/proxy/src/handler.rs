//! Request handling: gate, forward, retry, stream.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::header::{HeaderMap, HeaderValue, ACCEPT_ENCODING, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HOST};
use hyper::{Method, Request, Response, StatusCode};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::call::{BoxError, Call, GuardedBody};
use crate::meter::Meter;
use crate::stats::Outcome;
use crate::Shared;

pub type Body = UnsyncBoxBody<Bytes, BoxError>;

/// Never copied between the two connections (we re-frame the body ourselves).
/// `expect` is hyper's business on each side, not ours to forward.
const HOP: [&str; 8] =
    ["connection", "keep-alive", "proxy-connection", "transfer-encoding", "te", "trailer", "upgrade", "expect"];

/// Calls that count towards the limit; everything else (model lists, ...) is
/// forwarded without waiting.
fn is_gated(method: &Method, path: &str) -> bool {
    if method != Method::POST {
        return false;
    }
    let p = path.strip_prefix("/v1").unwrap_or(path);
    matches!(p, "/chat/completions" | "/completions" | "/responses" | "/embeddings" | "/messages")
}

fn full(body: impl Into<Bytes>) -> Body {
    Full::new(body.into()).map_err(|never| match never {}).boxed_unsync()
}

fn json_response(status: StatusCode, value: &serde_json::Value) -> Response<Body> {
    let mut r = Response::new(full(value.to_string()));
    *r.status_mut() = status;
    r.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    r
}

fn error_response(status: StatusCode, message: &str, kind: &str) -> Response<Body> {
    json_response(
        status,
        &json!({ "error": { "message": format!("llm-proxy: {message}"), "type": kind, "param": null, "code": null } }),
    )
}

fn out_headers(src: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (k, v) in src {
        if !HOP.contains(&k.as_str()) {
            out.append(k.clone(), v.clone());
        }
    }
    out
}

/// e-INFRA answers 429 + `rate_limit_type: max_parallel_requests` (+ a useless
/// 5 h retry-after); other LiteLLM setups have been seen using 400. The text is
/// checked as a fallback.
pub fn is_parallel_limit(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> bool {
    if status != StatusCode::TOO_MANY_REQUESTS && status != StatusCode::BAD_REQUEST {
        return false;
    }
    if headers.get("rate_limit_type").is_some_and(|v| v == "max_parallel_requests") {
        return true;
    }
    let head = String::from_utf8_lossy(&body[..body.len().min(4096)]);
    head.match_indices("Limit type:")
        .any(|(i, m)| head[i + m.len()..].trim_start().starts_with("max_parallel_requests"))
}

#[derive(Deserialize)]
struct ModelOnly {
    model: Option<String>,
}

fn key_id(auth: Option<&HeaderValue>) -> String {
    match auth {
        None => "anon".into(),
        Some(v) => {
            let digest = Sha256::digest(v.as_bytes());
            digest[..4].iter().map(|b| format!("{b:02x}")).collect()
        }
    }
}

pub async fn handle(sh: Arc<Shared>, req: Request<Incoming>) -> Result<Response<Body>, Infallible> {
    Ok(handle_inner(sh, req).await)
}

async fn handle_inner(sh: Arc<Shared>, req: Request<Incoming>) -> Response<Body> {
    let (parts, body) = req.into_parts();
    let path = parts.uri.path().to_string();
    match path.as_str() {
        "/_gate/status" => {
            let snap = sh.snapshot();
            return json_response(
                StatusCode::OK,
                &json!({ "slots": snap.slots, "keys": snap.keys }),
            );
        }
        "/_gate/stats" => {
            return json_response(StatusCode::OK, &serde_json::to_value(sh.snapshot()).unwrap_or_default());
        }
        _ => {}
    }

    let body = match Limited::new(body, sh.cfg.max_body).collect().await {
        Ok(c) => c.to_bytes(),
        Err(e) => {
            let too_large = e.downcast_ref::<LengthLimitError>().is_some();
            return error_response(
                if too_large { StatusCode::PAYLOAD_TOO_LARGE } else { StatusCode::BAD_REQUEST },
                &format!("cannot read request: {e}"),
                "gate_error",
            );
        }
    };

    let gated = is_gated(&parts.method, &path);
    let key = key_id(parts.headers.get(AUTHORIZATION));
    let model = if gated {
        serde_json::from_slice::<ModelOnly>(&body).ok().and_then(|m| m.model)
    } else {
        None
    };
    let mut call = Call::new(sh.clone(), key.clone(), model.clone(), gated);

    // Wait for a slot. Dropping this future (the client left) leaves the queue.
    let mut permit = None;
    if gated {
        call.waiting = true;
        match tokio::time::timeout(sh.cfg.max_queue, sh.slots_for(&key).acquire()).await {
            Ok(p) => permit = Some(p),
            Err(_) => {
                call.waiting = false;
                call.queue_ms = call.t0.elapsed().as_millis() as u64;
                call.set_outcome(Outcome::QueueTimeout);
                return error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    &format!("waited {}s for a free slot", sh.cfg.max_queue.as_secs()),
                    "gate_timeout",
                );
            }
        }
        call.waiting = false;
    }
    call.queue_ms = call.t0.elapsed().as_millis() as u64;
    let t1 = Instant::now();
    call.t1 = Some(t1);

    let mut retries = 0u32;
    loop {
        let sent = Instant::now();
        if let Some(l) = &call.live {
            l.sent(sent, retries);
        }
        let up = match sh.send(&parts, &body).await {
            Ok(r) => r,
            Err(e) => {
                call.set_outcome(Outcome::UpstreamUnreachable);
                return error_response(
                    StatusCode::BAD_GATEWAY,
                    &format!("cannot reach upstream: {e}"),
                    "gate_upstream_error",
                );
            }
        };
        let status = up.status();
        call.status = Some(status.as_u16());
        let (uparts, ubody) = up.into_parts();

        if gated && (status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::BAD_REQUEST) {
            let small = Limited::new(ubody, 65_536).collect().await.ok().map(|c| c.to_bytes());
            let limited = small.as_ref().is_some_and(|b| is_parallel_limit(status, &uparts.headers, b));
            if limited {
                sh.stats.rejected();
            }
            if limited && t1.elapsed() < sh.cfg.retry_total {
                retries += 1;
                call.retries = retries;
                if retries == 1 || retries % 10 == 0 {
                    llm_core::log::event("retry", json!({ "key": key, "model": model, "attempt": retries }));
                }
                let wait = sh.cfg.retry_max.min(sh.cfg.retry_base * 2u32.pow(retries.min(10)));
                // Jitter, so a burst of rejected calls does not retry in lockstep.
                tokio::time::sleep(wait.mul_f64(0.5 + fastrand::f64() / 2.0)).await;
                continue;
            }
            return match small {
                // Some other 429/400: hand it to the client unchanged.
                Some(bytes) => {
                    call.set_outcome(Outcome::Ok);
                    let mut r = Response::new(full(bytes));
                    *r.status_mut() = status;
                    *r.headers_mut() = out_headers(&uparts.headers);
                    r
                }
                None => {
                    call.set_outcome(Outcome::UpstreamError);
                    error_response(StatusCode::BAD_GATEWAY, "unreadable upstream error", "gate_upstream_error")
                }
            };
        }

        if gated {
            let ct = uparts.headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok());
            call.meter = Some(Meter::new(ct, sent));
        }
        let guarded = GuardedBody::new(ubody, call, permit, sh.cfg.idle, sh.cfg.max_duration);
        let mut r = Response::new(guarded.boxed_unsync());
        *r.status_mut() = status;
        *r.headers_mut() = out_headers(&uparts.headers);
        return r;
    }
}

impl Shared {
    /// Sends the (already buffered) request upstream.
    async fn send(&self, parts: &hyper::http::request::Parts, body: &Bytes) -> Result<Response<Incoming>, String> {
        let pq = parts.uri.path_and_query().map_or("/", |p| p.as_str());
        let uri = format!("{}://{}{}", self.scheme, self.authority, pq);
        let mut b = Request::builder().method(parts.method.clone()).uri(uri);
        for (k, v) in &parts.headers {
            let name = k.as_str();
            if !HOP.contains(&name) && k != HOST && k != CONTENT_LENGTH && k != ACCEPT_ENCODING {
                b = b.header(k, v);
            }
        }
        // Raw bytes both ways: nothing to decompress or re-frame.
        let req = b
            .header(ACCEPT_ENCODING, "identity")
            .header(CONTENT_LENGTH, body.len())
            .body(Full::new(body.clone()))
            .map_err(|e| e.to_string())?;
        self.client.request(req).await.map_err(|e| describe(&e))
    }
}

/// `ConnectionRefused`-style reason for a failed upstream connection.
fn describe(e: &hyper_util::client::legacy::Error) -> String {
    let mut src: Option<&(dyn std::error::Error + 'static)> = Some(e);
    let mut last = e.to_string();
    while let Some(s) = src {
        if let Some(io) = s.downcast_ref::<std::io::Error>() {
            return format!("{:?}", io.kind());
        }
        last = s.to_string();
        src = s.source();
    }
    last
}

