//! Animation clock readable by GPUI motion and widgets, overridable under the `lab` feature.

use std::cell::Cell;
use std::time::Instant;

thread_local! {
    static SET: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Returns the current animation time (`Instant::now()`, or the frozen `lab` clock if set).
pub fn clock_now() -> Instant {
    SET.with(|s| s.get()).unwrap_or_else(Instant::now)
}

/// Holds the animation clock at `at` on this thread (`None` resumes wall time).
#[cfg(feature = "lab")]
pub fn set_clock(at: Option<Instant>) {
    SET.with(|s| s.set(at));
}
