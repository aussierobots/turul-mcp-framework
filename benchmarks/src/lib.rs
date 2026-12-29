//! Shared by the benchmark server and the load tool.

use std::time::{SystemTime, UNIX_EPOCH};

/// Progress notifications in one `stream` call.
pub const PROGRESS_EVENTS: usize = 16;

/// This machine's clock in microseconds, which both processes read.
pub fn wall_us() -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after 1970");
    u64::try_from(now.as_micros()).expect("microseconds fit in u64")
}
