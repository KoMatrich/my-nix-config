//! The life of one request through the proxy, and the streaming body that
//! carries the upstream's answer back.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use serde_json::json;
use tokio::time::Sleep;

use crate::slots::Permit;
use crate::stats::Outcome;
use crate::Shared;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Records the request's outcome in the stats and the log when it is dropped,
/// whichever way that happens: normal end of stream, a timeout, or hyper
/// dropping the whole request because the client went away.
pub struct Call {
    pub sh: Arc<Shared>,
    pub key: String,
    pub model: Option<String>,
    pub gated: bool,
    pub t0: Instant,
    /// Set once the upstream request is first sent.
    pub t1: Option<Instant>,
    pub queue_ms: u64,
    pub retries: u32,
    pub status: Option<u16>,
    /// Still waiting for a slot. Dropped in this state = the client left the queue.
    pub waiting: bool,
    outcome: Option<Outcome>,
}

impl Call {
    pub fn new(sh: Arc<Shared>, key: String, model: Option<String>, gated: bool) -> Self {
        Call {
            sh,
            key,
            model,
            gated,
            t0: Instant::now(),
            t1: None,
            queue_ms: 0,
            retries: 0,
            status: None,
            waiting: false,
            outcome: None,
        }
    }

    pub fn set_outcome(&mut self, outcome: Outcome) {
        self.outcome = Some(outcome);
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let outcome = self
            .outcome
            .unwrap_or(if self.waiting { Outcome::LeftQueue } else { Outcome::ClientAbort });
        let queue_ms =
            if self.waiting { self.t0.elapsed().as_millis() as u64 } else { self.queue_ms };
        if self.gated {
            self.sh.stats.done(outcome, self.status, queue_ms, self.retries);
        }
        let mut fields = json!({
            "key": self.key,
            "model": self.model,
            "outcome": outcome.as_str(),
            "retries": self.retries,
            "queueMs": queue_ms,
        });
        if let Some(status) = self.status {
            fields["status"] = json!(status);
        }
        if let Some(t1) = self.t1 {
            fields["upstreamMs"] = json!(t1.elapsed().as_millis() as u64);
        }
        llm_core::log::event("done", fields);
    }
}

/// Streams the upstream body to the client, chunk by chunk, without buffering.
///
/// It also owns the slot, so the slot is held exactly as long as the upstream
/// is producing the answer: freed when the stream ends, is cut, or the client
/// drops the response. Cut-offs: nothing from upstream for `idle`, or the whole
/// stream longer than `max`.
pub struct GuardedBody {
    inner: Incoming,
    call: Option<Call>,
    permit: Option<Permit>,
    idle_for: Duration,
    idle: Pin<Box<Sleep>>,
    max: Pin<Box<Sleep>>,
}

impl GuardedBody {
    pub fn new(
        inner: Incoming,
        call: Call,
        permit: Option<Permit>,
        idle_for: Duration,
        max_for: Duration,
    ) -> Self {
        let mut body = GuardedBody {
            inner,
            call: Some(call),
            permit,
            idle_for,
            idle: Box::pin(tokio::time::sleep(idle_for)),
            max: Box::pin(tokio::time::sleep(max_for)),
        };
        // hyper never polls a body that is empty from the start (204, HEAD, ...).
        if body.inner.is_end_stream() {
            body.finish(Outcome::Ok);
        }
        body
    }

    /// Settles the stats and frees the slot; later calls do nothing.
    fn finish(&mut self, outcome: Outcome) {
        self.permit = None;
        if let Some(mut call) = self.call.take() {
            call.set_outcome(outcome);
        }
    }
}

impl Body for GuardedBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = &mut *self;
        if this.call.is_none() {
            return Poll::Ready(None);
        }
        if this.max.as_mut().poll(cx).is_ready() {
            this.finish(Outcome::MaxDuration);
            return Poll::Ready(Some(Err("llm-proxy: stream exceeded the maximum duration".into())));
        }
        match Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                let next = tokio::time::Instant::now() + this.idle_for;
                this.idle.as_mut().reset(next);
                // With a Content-Length, hyper stops after the last byte and never
                // polls for the end marker, so the end has to be noticed here.
                if this.inner.is_end_stream() {
                    this.finish(Outcome::Ok);
                }
                Poll::Ready(Some(Ok(frame)))
            }
            // Upstream died mid-stream: sever the client's connection so it sees
            // a stream error rather than a response that quietly stops.
            Poll::Ready(Some(Err(e))) => {
                this.finish(Outcome::UpstreamError);
                Poll::Ready(Some(Err(e.into())))
            }
            Poll::Ready(None) => {
                this.finish(Outcome::Ok);
                Poll::Ready(None)
            }
            Poll::Pending => {
                if this.idle.as_mut().poll(cx).is_ready() {
                    this.finish(Outcome::IdleTimeout);
                    return Poll::Ready(Some(Err("llm-proxy: upstream went silent".into())));
                }
                Poll::Pending
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.call.is_none() || self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}
