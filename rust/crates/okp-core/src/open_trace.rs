//! An opt-in timing trace of a URL open. With `OKP_OPEN_TRACE` set in the
//! environment, every mark goes to stderr as `OKP-TRACE +<ms> <label>`,
//! counted from the latest [`begin`] (`@<ms>` counts from the first trace
//! line of the process). Without it every call is a no-op.

use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static ORIGIN: Mutex<Option<Instant>> = Mutex::new(None);
static PROCESS: OnceLock<Instant> = OnceLock::new();

fn since_process() -> u128 {
    PROCESS.get_or_init(Instant::now).elapsed().as_millis()
}

/// Whether the trace is on for this process.
#[must_use]
pub fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("OKP_OPEN_TRACE").is_some())
}

/// Start a new open: later marks count from now.
pub fn begin(label: &str) {
    if !enabled() {
        return;
    }
    *ORIGIN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Instant::now());
    eprintln!("OKP-TRACE @{} +0 {label}", since_process());
}

/// Record one step of the current open.
pub fn mark(label: &str) {
    if !enabled() {
        return;
    }
    let origin = *ORIGIN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let elapsed = origin.map_or(0, |origin| origin.elapsed().as_millis());
    eprintln!("OKP-TRACE @{} +{elapsed} {label}", since_process());
}
