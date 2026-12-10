//! Timing records for `docs/measurements.md`, appended as JSON lines.

use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tracing::{info, warn};

pub fn record(file: &Path, metric: &str, ms: f64, extra: Value) {
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let line = json!({ "ts_ms": ts, "metric": metric, "ms": (ms * 10.0).round() / 10.0, "extra": extra });
    info!(metric, ms, %extra, "metric");
    let res = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .and_then(|mut f| writeln!(f, "{line}"));
    if let Err(e) = res {
        warn!("could not write metric: {e}");
    }
}
