//! The calls in progress, for the "is the model doing anything" view.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::model::ActiveCall;

struct Inner {
    /// When the upstream request was last sent; `None` while queued.
    sent: Option<Instant>,
    retries: u32,
    bytes: u64,
    tokens: u64,
    last_output: Option<Instant>,
}

pub struct Live {
    key: String,
    model: Option<String>,
    started: Instant,
    inner: Mutex<Inner>,
}

impl Live {
    pub fn new(key: &str, model: Option<String>, started: Instant) -> Arc<Live> {
        Arc::new(Live {
            key: key.to_string(),
            model,
            started,
            inner: Mutex::new(Inner { sent: None, retries: 0, bytes: 0, tokens: 0, last_output: None }),
        })
    }

    /// The request went (again) to the upstream.
    pub fn sent(&self, at: Instant, retries: u32) {
        let mut i = self.inner.lock().unwrap();
        i.sent = Some(at);
        i.retries = retries;
    }

    /// New response data arrived. `output`: it carried output tokens.
    pub fn data(&self, bytes: u64, tokens: u64, output: Option<Instant>) {
        let mut i = self.inner.lock().unwrap();
        i.bytes = bytes;
        i.tokens = tokens;
        if output.is_some() {
            i.last_output = output;
        }
    }

    pub fn view(&self, now: Instant) -> ActiveCall {
        let i = self.inner.lock().unwrap();
        let ms = |d: std::time::Duration| d.as_millis() as u64;
        let state = if i.sent.is_none() {
            "queued"
        } else if i.bytes == 0 {
            "waiting"
        } else {
            "streaming"
        };
        let since = i.last_output.or(i.sent).unwrap_or(self.started);
        ActiveCall {
            key: self.key.clone(),
            model: self.model.clone(),
            state: state.into(),
            age_ms: ms(now.saturating_duration_since(self.started)),
            retries: i.retries,
            tokens: i.tokens,
            bytes: i.bytes,
            silent_ms: ms(now.saturating_duration_since(since)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_call_goes_from_queued_to_waiting_to_streaming() {
        let t0 = Instant::now() - Duration::from_secs(10);
        let l = Live::new("abcd1234", Some("kimi".into()), t0);
        let v = l.view(Instant::now());
        assert_eq!((v.state.as_str(), v.model.as_deref()), ("queued", Some("kimi")));
        assert!(v.age_ms >= 10_000);

        l.sent(Instant::now() - Duration::from_secs(4), 2);
        let v = l.view(Instant::now());
        assert_eq!((v.state.as_str(), v.retries), ("waiting", 2));
        assert!((4000..5000).contains(&v.silent_ms), "silent since it was sent: {}", v.silent_ms);

        l.data(300, 7, Some(Instant::now() - Duration::from_millis(1500)));
        let v = l.view(Instant::now());
        assert_eq!((v.state.as_str(), v.tokens, v.bytes), ("streaming", 7, 300));
        assert!((1500..2500).contains(&v.silent_ms), "silent since the last output: {}", v.silent_ms);

        // bytes without output (keep-alive comments) do not reset the silence
        l.data(340, 7, None);
        assert!(l.view(Instant::now()).silent_ms >= 1500);
    }
}
