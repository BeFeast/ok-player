//! Startup load-step trace for smokes (#1276).
//!
//! Under `OKP_DEBUG_INTERACTIONS` the app prints one line per step a launch reaches on the
//! way to playing its first source, on `CLOCK_MONOTONIC`:
//!
//! `interaction: load-step=<step> monotonic_ms=<n>`
//!
//! Steps, in order: `window-mapped`, `engine-created`, `launch-applied`, `loadfile-begin`,
//! `loadfile-sent`, `file-loaded`, `playing`. A run that never plays names the last step it
//! reached. Until the first source plays, a watchdog thread also reports a GTK main loop that
//! stops turning (`main-loop-stalled`), so a blocked main thread is told apart from an engine
//! that never answers. The lines carry no paths or URLs.

use std::env;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use gtk::glib;

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| env::var_os("OKP_DEBUG_INTERACTIONS").is_some())
}

fn monotonic_ms() -> i64 {
    glib::monotonic_time() / 1000
}

static PLAYING: AtomicBool = AtomicBool::new(false);

/// Print that the launch reached `step`. `playing` also retires the watchdog.
pub(crate) fn log_load_step(step: &str) {
    if !enabled() {
        return;
    }
    if step == "playing" {
        if PLAYING.swap(true, Ordering::SeqCst) {
            return;
        }
    } else if PLAYING.load(Ordering::SeqCst) {
        // Only the first source is traced: later loads would bury the startup steps.
        return;
    }
    eprintln!(
        "interaction: load-step={step} monotonic_ms={}",
        monotonic_ms()
    );
}

/// Start the main-loop watchdog. The main loop stamps a heartbeat every 250 ms; a thread
/// reports when it is older than 2 s, and again when it moves, until the first source plays.
pub(crate) fn start_main_loop_watchdog() {
    if !enabled() {
        return;
    }
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    static HEARTBEAT_MS: AtomicI64 = AtomicI64::new(0);
    HEARTBEAT_MS.store(monotonic_ms(), Ordering::SeqCst);
    glib::timeout_add_local(Duration::from_millis(250), || {
        HEARTBEAT_MS.store(monotonic_ms(), Ordering::SeqCst);
        if PLAYING.load(Ordering::SeqCst) {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
    let spawned = std::thread::Builder::new()
        .name("okp-load-watchdog".to_owned())
        .spawn(|| {
            let mut stalled_since = None;
            while !PLAYING.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(500));
                let beat = HEARTBEAT_MS.load(Ordering::SeqCst);
                let now = monotonic_ms();
                match stalled_since {
                    None if now - beat > 2000 => {
                        eprintln!(
                            "interaction: load-step=main-loop-stalled monotonic_ms={now} last_heartbeat_ms={beat}"
                        );
                        stalled_since = Some(beat);
                    }
                    Some(since) if beat != since => {
                        eprintln!(
                            "interaction: load-step=main-loop-resumed monotonic_ms={now} stalled_ms={}",
                            beat - since
                        );
                        stalled_since = None;
                    }
                    _ => {}
                }
            }
        });
    if let Err(error) = spawned {
        eprintln!("Failed to start the load-step watchdog: {error}");
    }
}
