//! Monotonic, process-scoped temporary paths for `hex-stream` integration tests.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static PROCESS_START_NANOS: OnceLock<u128> = OnceLock::new();
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn process_start_nanos() -> u128 {
    *PROCESS_START_NANOS.get_or_init(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    })
}

#[allow(dead_code)]
pub fn unique_path(prefix: &str, suffix: &str) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "{prefix}-{}-{}-{id}{suffix}",
        std::process::id(),
        process_start_nanos(),
    ))
}
