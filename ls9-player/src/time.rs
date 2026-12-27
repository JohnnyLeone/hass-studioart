//! Wall-clock time shared by the sources and the `clock` command.

use std::time::{SystemTime, UNIX_EPOCH};

/// Microseconds since the Unix epoch on the system clock (0 before 1970).
pub fn unix_us() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as i64
}
