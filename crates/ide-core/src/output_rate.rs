//! How often the terminal and Run console pumps hand output to the UI, from
//! Settings › Tools › Terminal › Max FPS (#5897). The frontend paints at most that
//! often anyway; batching at half its frame interval keeps a fresh batch ready for
//! every frame while cutting the IPC events (and their handling on the UI thread)
//! that would only be buffered there.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// Frames per second; 0 is Unlimited.
static MAX_FPS: AtomicU32 = AtomicU32::new(0);

/// Applies the `terminal.maxFps` setting: `"unlimited"` or a number of frames per second.
/// Running sessions pick it up at their next batch.
pub fn set_max_fps(setting: &str) {
    MAX_FPS.store(setting.trim().parse::<u32>().unwrap_or(0), Ordering::Relaxed);
}

/// The batch interval for a pump whose Unlimited interval is `unlimited`.
pub fn batch_interval(unlimited: Duration) -> Duration {
    interval_for(MAX_FPS.load(Ordering::Relaxed), unlimited)
}

/// Half the paint interval, within 4–200 ms, and never faster than the Unlimited rate.
fn interval_for(fps: u32, unlimited: Duration) -> Duration {
    if fps == 0 {
        return unlimited;
    }
    Duration::from_millis((500 / u64::from(fps)).clamp(4, 200)).max(unlimited)
}

