//! Global pacing configuration for smooth wheel scrolling (`WheelGlide`) and
//! painted marks (`MarkPace`).

use std::time::Duration;

use crate::{Global, Pixels};

/// Global configuration for Chrome-matched smooth wheel notch scrolling.
#[derive(Clone, Copy, Debug)]
pub struct WheelGlide {
    /// Pixels scrolled per wheel line.
    pub line: Pixels,
    /// Easing duration when starting a glide from rest (`None` scrolls immediately).
    pub rest: Option<Duration>,
    /// Maximum settling duration for subsequent notches during an active glide.
    pub again: Option<Duration>,
}

impl Global for WheelGlide {}

/// Global minimum interval between animated mark frames (`Duration::ZERO` paints every frame).
#[derive(Clone, Copy, Debug)]
pub struct MarkPace(pub Duration);

impl Global for MarkPace {}
