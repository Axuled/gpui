//! Animation clock readable by GPUI motion and widgets, overridable under the `lab` feature.

use std::cell::Cell;
use std::time::Instant;

thread_local! {
    static SET: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Returns the frozen `lab` clock if set, or `None` when running on wall/executor time.
pub(crate) fn clock_override() -> Option<Instant> {
    SET.with(|s| s.get())
}

/// Returns the current animation time (`Instant::now()`, or the frozen `lab` clock if set).
pub fn clock_now() -> Instant {
    clock_override().unwrap_or_else(Instant::now)
}

/// Holds the animation clock at `at` on this thread (`None` resumes wall time).
#[cfg(any(test, feature = "lab"))]
pub fn set_clock(at: Option<Instant>) {
    SET.with(|s| s.set(at));
}
