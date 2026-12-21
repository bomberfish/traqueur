//! The clock. Browsers have no `std::time`: there the same types come from
//! the page's own timers.

#[cfg(not(target_family = "wasm"))]
pub use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
#[cfg(target_family = "wasm")]
pub use web_time::{Duration, Instant, SystemTime, UNIX_EPOCH};
