//! Append-only, redacted JSONL audit of every tool call (one line per call).
//! Never records secrets: arguments go through `redact_value`, `_control` is never present
//! in arguments (rejected earlier), and results are summarized, not copied.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{json, Value};

pub struct Audit {
    path: Option<PathBuf>,
    lock: Mutex<()>,
    /// In-memory copy of the last records (tests and `maa_status`).
    recent: Mutex<Vec<Value>>,
}

const RECENT: usize = 64;

impl Audit {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
            recent: Mutex::new(Vec::new()),
        }
    }

    pub fn record(&self, mut entry: Value) {
        entry["ts"] =
            json!(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        let entry = maa_types::redact::redact_value(&entry);
        if let Ok(mut r) = self.recent.lock() {
            r.push(entry.clone());
            let n = r.len();
            if n > RECENT {
                r.drain(..n - RECENT);
            }
        }
        let Some(path) = &self.path else { return };
        let _g = self.lock.lock();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match OpenOptions::new().create(true).append(true).open(path) {
            Ok(mut f) => {
                let _ = writeln!(f, "{entry}");
            }
            Err(e) => eprintln!(
                "{}",
                json!({"warning": "audit_write_failed", "error": e.to_string()})
            ),
        }
    }

    pub fn recent(&self) -> Vec<Value> {
        self.recent.lock().map(|r| r.clone()).unwrap_or_default()
    }
}
