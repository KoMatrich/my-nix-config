//! One JSON object per line on stdout (the journal): `{"ts":..., "event":...}`.
//! Never put prompts, tokens or file contents in here.

use serde_json::{json, Map, Value};
use std::sync::Mutex;

/// When set (tests), events are collected here instead of printed.
static CAPTURE: Mutex<Option<Vec<Value>>> = Mutex::new(None);

pub fn event(name: &str, fields: Value) {
    let mut obj = Map::new();
    obj.insert("ts".into(), json!(crate::fmt::iso8601(crate::fmt::now_ms())));
    obj.insert("event".into(), json!(name));
    if let Value::Object(extra) = fields {
        obj.extend(extra);
    }
    let line = Value::Object(obj);
    if let Some(sink) = CAPTURE.lock().unwrap().as_mut() {
        sink.push(line);
    } else {
        println!("{line}");
    }
}

/// Test hook: from now on collect events instead of printing them.
pub fn capture_start() {
    CAPTURE.lock().unwrap().get_or_insert_with(Vec::new);
}

/// Test hook: everything captured so far.
pub fn captured() -> Vec<Value> {
    CAPTURE.lock().unwrap().clone().unwrap_or_default()
}
