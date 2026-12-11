//! Token metering: tells "the model is producing output" from "the connection
//! is open and silent".
//!
//! The proxy watches the response it forwards (it never changes it). A *chunk*
//! is one streamed event that carries output (text, reasoning or a tool call),
//! roughly one token each. When the upstream reports `usage` (always for
//! non-streaming calls, for streaming ones only if the client asked for it)
//! that exact count replaces the chunk count. Prompts and replies are never
//! stored: only counts and timestamps leave this module.

use std::time::Instant;

use serde_json::Value;

/// How much of a streamed line / JSON body is kept while parsing.
const MAX_LINE: usize = 4 * 1024 * 1024;
const MAX_JSON: usize = 8 * 1024 * 1024;

/// What one decoded event or body says.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct EventInfo {
    pub chunk: bool,
    pub input: Option<u64>,
    pub output: Option<u64>,
}

fn non_empty(v: Option<&Value>) -> bool {
    match v {
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(_)) => true,
        _ => false,
    }
}

/// Understands the OpenAI chat, OpenAI responses and Anthropic messages shapes.
pub fn read_event(ev: &Value) -> EventInfo {
    let mut r = EventInfo::default();
    if let Some(d) = ev.pointer("/choices/0/delta") {
        r.chunk = ["content", "reasoning_content", "reasoning", "tool_calls"].iter().any(|k| non_empty(d.get(k)));
    }
    if ev.get("type").and_then(Value::as_str).is_some_and(|t| t.ends_with(".delta") || t == "content_block_delta") {
        r.chunk = true;
    }
    let usage = ev.get("usage").or_else(|| ev.pointer("/response/usage")).or_else(|| ev.pointer("/message/usage"));
    if let Some(u) = usage {
        let first = |a: &str, b: &str| u.get(a).or_else(|| u.get(b)).and_then(Value::as_u64);
        r.output = first("completion_tokens", "output_tokens");
        r.input = first("prompt_tokens", "input_tokens");
    }
    r
}

/// What a finished call adds to the stats.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Tokens {
    pub out_tokens: u64,
    pub in_tokens: u64,
    /// `out_tokens` was counted from chunks, the upstream sent no usage.
    pub estimated: bool,
    /// Sending the request -> first output.
    pub ttft_ms: u64,
    /// Tokens and time of the streaming part only (first -> last chunk):
    /// the model's own speed, without queueing or thinking before the first token.
    pub gen_tokens: u64,
    pub gen_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Sse,
    Json,
    Other,
}

pub struct Meter {
    mode: Mode,
    sent: Instant,
    buf: Vec<u8>,
    input: Option<u64>,
    output: Option<u64>,
    chunks: u64,
    first: Option<Instant>,
    last: Option<Instant>,
    /// Body bytes seen so far (any kind, keep-alive comments included).
    pub bytes: u64,
}

impl Meter {
    /// `sent`: when the request that produced this response went upstream.
    pub fn new(content_type: Option<&str>, sent: Instant) -> Meter {
        let ct = content_type.unwrap_or("").to_ascii_lowercase();
        let mode = if ct.contains("text/event-stream") {
            Mode::Sse
        } else if ct.contains("json") {
            Mode::Json
        } else {
            Mode::Other
        };
        Meter { mode, sent, buf: Vec::new(), input: None, output: None, chunks: 0, first: None, last: None, bytes: 0 }
    }

    /// Output tokens so far: the upstream's figure if it gave one, else chunks.
    pub fn tokens(&self) -> u64 {
        self.output.unwrap_or(self.chunks)
    }

    pub fn last_output(&self) -> Option<Instant> {
        self.last
    }

    fn absorb(&mut self, ev: &Value) -> u64 {
        let r = read_event(ev);
        if r.input.is_some() {
            self.input = r.input;
        }
        if let Some(o) = r.output {
            self.output = Some(self.output.unwrap_or(0).max(o));
        }
        if r.chunk {
            let now = Instant::now();
            self.chunks += 1;
            self.first.get_or_insert(now);
            self.last = Some(now);
        }
        u64::from(r.chunk)
    }

    /// Takes the next piece of the response body; returns how many new output
    /// chunks it completed.
    pub fn feed(&mut self, data: &[u8]) -> u64 {
        self.bytes += data.len() as u64;
        match self.mode {
            Mode::Sse => {
                self.buf.extend_from_slice(data);
                let mut found = 0;
                let mut start = 0;
                while let Some(nl) = self.buf[start..].iter().position(|&b| b == b'\n') {
                    let line = &self.buf[start..start + nl];
                    start += nl + 1;
                    let Some(rest) = line.trim_ascii().strip_prefix(b"data:") else { continue };
                    let rest = rest.trim_ascii();
                    if rest.is_empty() || rest == b"[DONE]" {
                        continue;
                    }
                    if let Ok(ev) = serde_json::from_slice::<Value>(rest) {
                        found += self.absorb(&ev);
                    }
                }
                self.buf.drain(..start);
                if self.buf.len() > MAX_LINE {
                    self.buf.clear(); // a stream with no newlines must not grow this forever
                }
                found
            }
            Mode::Json => {
                if self.buf.len() < MAX_JSON {
                    self.buf.extend_from_slice(data);
                }
                0
            }
            Mode::Other => 0,
        }
    }

    /// The response is over: reads the usage out of a non-streaming JSON body.
    pub fn finish(&mut self) {
        if self.mode == Mode::Json {
            if let Ok(ev) = serde_json::from_slice::<Value>(&self.buf) {
                self.absorb(&ev);
            }
        }
        self.buf = Vec::new();
    }

    pub fn summary(&self) -> Tokens {
        let tokens = self.tokens();
        let span = match (self.first, self.last) {
            (Some(f), Some(l)) if self.chunks >= 2 && l > f => Some(l - f),
            _ => None,
        };
        Tokens {
            out_tokens: tokens,
            in_tokens: self.input.unwrap_or(0),
            estimated: self.output.is_none() && self.chunks > 0,
            ttft_ms: self.first.map_or(0, |f| f.saturating_duration_since(self.sent).as_millis() as u64),
            gen_tokens: span.map_or(0, |_| tokens.saturating_sub(1)),
            gen_ms: span.map_or(0, |d| d.as_millis() as u64),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::thread::sleep;
    use std::time::Duration;

    fn sse(ev: Value) -> Vec<u8> {
        format!("data: {ev}\n\n").into_bytes()
    }

    fn stream_meter() -> Meter {
        Meter::new(Some("text/event-stream; charset=utf-8"), Instant::now())
    }

    #[test]
    fn counts_only_events_that_carry_output() {
        let mut m = stream_meter();
        let mut n = 0;
        n += m.feed(&sse(json!({"choices":[{"delta":{"role":"assistant","content":""}}]})));
        n += m.feed(&sse(json!({"choices":[{"delta":{"reasoning_content":"th"}}]})));
        n += m.feed(&sse(json!({"choices":[{"delta":{"content":"é字"}}]})));
        n += m.feed(&sse(json!({"choices":[{"delta":{"tool_calls":[{"index":0}]}}]})));
        n += m.feed(&sse(json!({"choices":[{"delta":{},"finish_reason":"stop"}]})));
        n += m.feed(b": keep-alive\n\ndata: [DONE]\n\n");
        assert_eq!(n, 3);
        assert_eq!(m.tokens(), 3);
        let s = m.summary();
        assert!(s.estimated && s.in_tokens == 0);
    }

    #[test]
    fn events_split_across_reads_and_crlf_are_still_seen() {
        let mut m = stream_meter();
        let frame = "data: {\"choices\":[{\"delta\":{\"content\":\"é字\"}}]}\r\n\r\n".as_bytes();
        // split in the middle of a multi-byte character
        let cut = frame.iter().position(|&b| b == 0xC3).unwrap() + 1;
        assert_eq!(m.feed(&frame[..cut]), 0);
        assert_eq!(m.feed(&frame[cut..]), 1);
        assert_eq!(m.tokens(), 1);
    }

    #[test]
    fn usage_replaces_the_estimate() {
        let mut m = stream_meter();
        m.feed(&sse(json!({"choices":[{"delta":{"content":"a"}}]})));
        m.feed(&sse(json!({"choices":[],"usage":{"prompt_tokens":321,"completion_tokens":77}})));
        let s = m.summary();
        assert_eq!((s.out_tokens, s.in_tokens, s.estimated), (77, 321, false));
    }

    #[test]
    fn a_non_streaming_json_body_is_read_for_usage_on_finish() {
        let mut m = Meter::new(Some("application/json"), Instant::now());
        let body = json!({"choices":[{"message":{"content":"hi"}}],"usage":{"prompt_tokens":10,"completion_tokens":4}}).to_string();
        let (a, b) = body.as_bytes().split_at(20);
        m.feed(a);
        m.feed(b);
        m.finish();
        let s = m.summary();
        assert_eq!((s.out_tokens, s.in_tokens, s.gen_ms), (4, 10, 0));
        assert!(!s.estimated);
    }

    #[test]
    fn generation_speed_covers_first_to_last_chunk_only() {
        let mut m = Meter::new(Some("text/event-stream"), Instant::now());
        sleep(Duration::from_millis(30));
        m.feed(&sse(json!({"choices":[{"delta":{"content":"a"}}]})));
        sleep(Duration::from_millis(40));
        m.feed(&sse(json!({"choices":[{"delta":{"content":"b"}}]})));
        let s = m.summary();
        assert!(s.ttft_ms >= 30, "time to first output {}", s.ttft_ms);
        assert!(s.gen_ms >= 40 && s.gen_ms < 200, "{}", s.gen_ms);
        assert_eq!(s.gen_tokens, 1, "n tokens over n-1 intervals");
    }

    #[test]
    fn other_content_types_and_garbage_are_ignored() {
        let mut m = Meter::new(Some("text/plain"), Instant::now());
        let line = b"data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n";
        assert_eq!(m.feed(line), 0);
        let mut s = stream_meter();
        assert_eq!(s.feed(b"data: {not json\ndata:\n\xff\xfe\n"), 0);
        assert_eq!(m.bytes, line.len() as u64, "bytes are still counted");
    }

    #[test]
    fn a_stream_without_newlines_cannot_grow_the_buffer_forever() {
        let mut m = stream_meter();
        for _ in 0..6 {
            m.feed(&vec![b'x'; 1024 * 1024]);
        }
        assert!(m.buf.len() <= MAX_LINE);
    }

    #[test]
    fn read_event_understands_responses_and_anthropic_shapes() {
        let e = read_event(&json!({"type":"response.output_text.delta","delta":"x"}));
        assert_eq!(e, EventInfo { chunk: true, input: None, output: None });
        let e = read_event(&json!({"type":"response.completed","response":{"usage":{"input_tokens":3,"output_tokens":9}}}));
        assert_eq!(e, EventInfo { chunk: false, input: Some(3), output: Some(9) });
        assert!(read_event(&json!({"type":"content_block_delta","delta":{"text":"x"}})).chunk);
        let e = read_event(&json!({"type":"message_delta","usage":{"output_tokens":15}}));
        assert_eq!((e.chunk, e.output), (false, Some(15)));
        assert_eq!(read_event(&json!({"usage":null,"choices":[{"delta":{"content":"x"}}]})).output, None);
        assert_eq!(read_event(&Value::Null), EventInfo::default());
    }
}
