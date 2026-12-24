//! Unified smooth mouse-wheel notch glide and middle-button autoscroll engine
//! owned directly by `ScrollHandleState` / `InteractiveElementState` (`ScrollMotion`)
//! and `ListState` (`ListMotion`) with zero global scroll maps.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use crate::{App, Pixels, Point, WheelGlide, Window, clock_now, geometry::PrecisePixels, px};

const EXTERNAL_CHANGE_TOLERANCE_PX: f64 = 0.5;
const DONE_EPS_PX: f64 = 0.01;
const MIN_DT_SECS: f64 = 0.001;
const MAX_DT_SECS: f64 = 0.05;
const DEFAULT_FRAME_DT_SECS: f64 = 1.0 / 60.0;
const DEFAULT_REST_SECS: f64 = 0.180;
const DEFAULT_AGAIN_SECS: f64 = 0.120;
const MIN_DURATION_SECS: f64 = 0.016;
/// Initial tangent fraction from rest (`s0 = REST_SLOPE * D`).
/// In `[0, 3.0]` for strict cubic Hermite monotonicity with zero overshoot and zero frame-1 jolt.
const REST_SLOPE: f64 = 0.45;
/// Upper bound on velocity-blended initial tangent (`s0 <= MAX_SLOPE * D < 3.0 * D`).
const MAX_SLOPE: f64 = 2.4;
/// Middle-click autoscroll release drag threshold and hold duration.
const AUTO_RELEASE_MOVE_PX: f32 = 12.0;
const AUTO_RELEASE_HOLD_MS: u128 = 350;
const AUTO_DEADZONE_PX: f32 = 10.0;
const AUTO_MOVED_PX: f32 = 2.0;
const AUTO_LINEAR_SPEED: f32 = 6.0;
const AUTO_QUAD_SPEED: f32 = 0.06;

thread_local! {
    /// Weak cancellation token for whichever container currently owns middle-click autoscroll.
    /// Dropping the owning scroll container automatically invalidates the token with zero leaks.
    static ACTIVE_AUTO: RefCell<Option<Weak<Cell<bool>>>> = const { RefCell::new(None) };
}

/// Stops any active middle-click autoscroll across both `Div` and `List` containers.
/// Returns `true` if an active autoscroll was stopped.
pub(crate) fn stop_any_auto() -> bool {
    ACTIVE_AUTO.with(|slot| {
        let Some(token) = slot.borrow_mut().take().and_then(|w| w.upgrade()) else {
            return false;
        };
        token.replace(false)
    })
}

fn claim_auto_token() -> Rc<Cell<bool>> {
    let _ = stop_any_auto();
    let token = Rc::new(Cell::new(true));
    ACTIVE_AUTO.with(|slot| {
        *slot.borrow_mut() = Some(Rc::downgrade(&token));
    });
    token
}

/// Whether smooth wheel notch gliding is enabled in `cx` (opt-in via `WheelGlide` global
/// and disabled automatically when `reduce_motion` is active).
pub(crate) fn glide_enabled(cx: &App) -> bool {
    !cx.reduce_motion() && cx.try_global::<WheelGlide>().is_some_and(|g| g.rest.is_some())
}

/// Returns the discrete mouse-wheel line step from `WheelGlide`, falling back to `fallback`.
pub(crate) fn wheel_line_height(cx: &App, fallback: Pixels) -> Pixels {
    cx.try_global::<WheelGlide>()
        .map(|g| g.line)
        .filter(|line| *line > px(0.))
        .unwrap_or(fallback)
}

fn glide_durations(cx: Option<&App>) -> (f64, f64) {
    let Some(glide) = cx.and_then(|cx| cx.try_global::<WheelGlide>()) else {
        return (DEFAULT_REST_SECS, DEFAULT_AGAIN_SECS);
    };
    let rest = glide
        .rest
        .map(|d| d.as_secs_f64())
        .unwrap_or(DEFAULT_REST_SECS)
        .max(MIN_DURATION_SECS);
    let again = glide
        .again
        .map(|d| d.as_secs_f64())
        .unwrap_or(rest)
        .max(MIN_DURATION_SECS);
    (rest, again)
}

fn next_step_dt(last: &mut Instant, started: &mut bool, refresh: Option<Duration>) -> f64 {
    let now = clock_now();
    let elapsed = now.saturating_duration_since(*last).as_secs_f64();
    let dt = if !*started {
        *started = true;
        if elapsed >= MIN_DT_SECS {
            elapsed
        } else {
            refresh.map_or(DEFAULT_FRAME_DT_SECS, |d| d.as_secs_f64())
        }
    } else {
        elapsed
    };
    *last = now;
    dt.clamp(MIN_DT_SECS, MAX_DT_SECS)
}

/// One-dimensional C1 cubic Hermite wheel glide honoring `WheelGlide.rest` and `WheelGlide.again`.
///
/// `p(u) = (3u^2 - 2u^3) D + (u^3 - 2u^2 + u) s0` with `u = elapsed / duration` in `[0, 1]`.
/// Because `0 <= s0 / D <= 2.4 < 3.0`, velocity `p'(u)` is strictly monotonic to zero at `u = 1`
/// with zero frame-1 spike and zero overshoot across 60 / 120 / 165 / 240 Hz displays.
#[derive(Clone, Copy, Debug, Default)]
struct GlideAxis {
    distance: f64,
    moved: f64,
    elapsed: f64,
    duration: f64,
    initial_slope: f64,
}

impl GlideAxis {
    fn remaining(&self) -> f64 {
        self.distance - self.moved
    }

    fn is_active(&self) -> bool {
        self.remaining().abs() >= DONE_EPS_PX
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    fn current_velocity(&self) -> f64 {
        if !self.is_active() || self.duration <= 0.0 {
            return 0.0;
        }
        let u = (self.elapsed / self.duration).clamp(0.0, 1.0);
        let one_minus_u = 1.0 - u;
        let dp_du = 6.0 * u * one_minus_u * self.distance
            + (3.0 * u * u - 4.0 * u + 1.0) * self.initial_slope;
        dp_du / self.duration
    }

    fn retarget(&mut self, new_remaining: f64, rest_secs: f64, again_secs: f64) {
        if new_remaining.abs() < DONE_EPS_PX {
            self.clear();
            return;
        }
        let was_active = self.is_active();
        let velocity = if was_active {
            self.current_velocity()
        } else {
            0.0
        };
        let duration = if was_active { again_secs } else { rest_secs }.max(MIN_DURATION_SECS);
        let initial_slope = if was_active && velocity * new_remaining > 0.0 {
            let min_mag = REST_SLOPE * new_remaining.abs();
            let max_mag = MAX_SLOPE * new_remaining.abs();
            (velocity * duration)
                .abs()
                .clamp(min_mag, max_mag)
                .copysign(new_remaining)
        } else {
            REST_SLOPE * new_remaining
        };
        self.distance = new_remaining;
        self.moved = 0.0;
        self.elapsed = 0.0;
        self.duration = duration;
        self.initial_slope = initial_slope;
    }

    fn reconcile_shift(&mut self, shift: f64) {
        let old_rem = self.remaining();
        let new_rem = if shift > 0.0 {
            if old_rem <= 0.0 {
                0.0
            } else {
                (old_rem - shift).max(0.0)
            }
        } else if shift < 0.0 {
            if old_rem >= 0.0 {
                0.0
            } else {
                (old_rem - shift).min(0.0)
            }
        } else {
            return;
        };
        if new_rem.abs() < DONE_EPS_PX {
            self.clear();
            return;
        }
        let rem_duration = (self.duration - self.elapsed).max(MIN_DURATION_SECS);
        self.retarget(new_rem, rem_duration, rem_duration);
    }

    fn advance(&mut self, dt: f64) -> f64 {
        if !self.is_active() {
            self.clear();
            return 0.0;
        }
        self.elapsed = (self.elapsed + dt).min(self.duration);
        let u = (self.elapsed / self.duration).clamp(0.0, 1.0);
        let next_pos = if u >= 1.0 {
            self.distance
        } else {
            let u2 = u * u;
            let u3 = u2 * u;
            (3.0 * u2 - 2.0 * u3) * self.distance + (u3 - 2.0 * u2 + u) * self.initial_slope
        };
        let step = next_pos - self.moved;
        self.moved = next_pos;
        if u >= 1.0 || self.remaining().abs() < DONE_EPS_PX {
            let tail = self.distance - self.moved;
            self.clear();
            step + tail
        } else {
            step
        }
    }
}

#[derive(Debug)]
struct AutoScroll {
    token: Rc<Cell<bool>>,
    origin: Point<Pixels>,
    started: Instant,
    last: Instant,
    moved: bool,
}

impl AutoScroll {
    fn start(at: Point<Pixels>) -> Self {
        let now = clock_now();
        Self {
            token: claim_auto_token(),
            origin: at,
            started: now,
            last: now,
            moved: false,
        }
    }

    fn is_live(&self) -> bool {
        self.token.get()
    }

    fn stop(&self) {
        self.token.set(false);
    }

    fn should_release(&self, at: Point<Pixels>) -> bool {
        self.moved
            || (at.y - self.origin.y).abs() > px(AUTO_RELEASE_MOVE_PX)
            || clock_now()
                .saturating_duration_since(self.started)
                .as_millis()
                > AUTO_RELEASE_HOLD_MS
    }

    fn step_down_px(&mut self, window: &Window) -> Option<f32> {
        if !self.is_live() {
            return None;
        }
        let now = clock_now();
        let dt = now
            .saturating_duration_since(self.last)
            .as_secs_f32()
            .min(MAX_DT_SECS as f32);
        self.last = now;
        let dy = f32::from(window.mouse_position().y - self.origin.y);
        let past = (dy.abs() - AUTO_DEADZONE_PX).max(0.0);
        if past > AUTO_MOVED_PX {
            self.moved = true;
        }
        let speed = past * AUTO_LINEAR_SPEED + past * past * AUTO_QUAD_SPEED;
        Some(speed * dt * dy.signum())
    }
}

impl Drop for AutoScroll {
    fn drop(&mut self) {
        self.token.set(false);
    }
}

#[derive(Debug)]
struct ScrollGlide {
    x: GlideAxis,
    y: GlideAxis,
    last: Instant,
    started: bool,
    expected: Point<PrecisePixels>,
}

/// Owned scroll physics state for `ScrollHandle` and anonymous scrollable `Div` elements.
#[derive(Debug, Default)]
pub(crate) struct ScrollMotion {
    glide: Option<ScrollGlide>,
    auto: Option<AutoScroll>,
    user_scroll_gen: u64,
}

impl ScrollMotion {
    pub(crate) fn user_scroll_gen(&self) -> u64 {
        self.user_scroll_gen
    }

    pub(crate) fn bump_user_scroll(&mut self) {
        self.user_scroll_gen = self.user_scroll_gen.wrapping_add(1);
    }

    pub(crate) fn stop_auto(&mut self) {
        if let Some(auto) = self.auto.take() {
            auto.stop();
        }
    }

    pub(crate) fn cancel(&mut self) {
        self.glide = None;
        self.stop_auto();
    }

    pub(crate) fn start_auto(&mut self, at: Point<Pixels>) {
        self.glide = None;
        self.auto = Some(AutoScroll::start(at));
        self.bump_user_scroll();
    }

    pub(crate) fn release_auto(&mut self, at: Point<Pixels>) -> bool {
        let Some(auto) = self.auto.as_ref() else {
            return false;
        };
        if !auto.is_live() {
            self.auto = None;
            return false;
        }
        if auto.should_release(at) {
            auto.stop();
            self.auto = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn push(
        &mut self,
        now_offset: Point<PrecisePixels>,
        scroll_max: Point<PrecisePixels>,
        delta: Point<Pixels>,
        cx: Option<&App>,
    ) -> bool {
        self.stop_auto();
        let delta = delta.map(PrecisePixels::from);
        let (rest_secs, again_secs) = glide_durations(cx);
        if let Some(glide) = self.glide.as_ref()
            && ((now_offset.x.0 - glide.expected.x.0).abs() > EXTERNAL_CHANGE_TOLERANCE_PX
                || (now_offset.y.0 - glide.expected.y.0).abs() > EXTERNAL_CHANGE_TOLERANCE_PX)
        {
            self.glide = None;
        }
        let (old_rem_x, old_rem_y) = self
            .glide
            .as_ref()
            .map_or((0.0, 0.0), |gl| (gl.x.remaining(), gl.y.remaining()));
        let new_rem_x = if delta.x.0 != 0.0 || old_rem_x.abs() >= DONE_EPS_PX {
            (now_offset.x.0 + old_rem_x + delta.x.0).clamp(-scroll_max.x.0, 0.0) - now_offset.x.0
        } else {
            0.0
        };
        let new_rem_y = if delta.y.0 != 0.0 || old_rem_y.abs() >= DONE_EPS_PX {
            (now_offset.y.0 + old_rem_y + delta.y.0).clamp(-scroll_max.y.0, 0.0) - now_offset.y.0
        } else {
            0.0
        };
        let changed = (new_rem_x - old_rem_x).abs() >= DONE_EPS_PX
            || (new_rem_y - old_rem_y).abs() >= DONE_EPS_PX;
        if new_rem_x.abs() < DONE_EPS_PX && new_rem_y.abs() < DONE_EPS_PX {
            self.glide = None;
            if changed {
                self.bump_user_scroll();
            }
            return changed;
        }
        let was_idle = old_rem_x.abs() < DONE_EPS_PX && old_rem_y.abs() < DONE_EPS_PX;
        let glide = self.glide.get_or_insert_with(|| ScrollGlide {
            x: GlideAxis::default(),
            y: GlideAxis::default(),
            last: clock_now(),
            started: false,
            expected: now_offset,
        });
        if was_idle {
            glide.last = clock_now();
            glide.started = false;
        }
        if (new_rem_x - old_rem_x).abs() >= DONE_EPS_PX {
            glide.x.retarget(new_rem_x, rest_secs, again_secs);
        }
        if (new_rem_y - old_rem_y).abs() >= DONE_EPS_PX {
            glide.y.retarget(new_rem_y, rest_secs, again_secs);
        }
        glide.expected = now_offset;
        if changed {
            self.bump_user_scroll();
        }
        changed
    }

    pub(crate) fn reconcile_clamp(
        &mut self,
        before: Point<PrecisePixels>,
        after: Point<PrecisePixels>,
    ) {
        let Some(glide) = self.glide.as_mut() else {
            return;
        };
        if (before.x.0 - glide.expected.x.0).abs() > EXTERNAL_CHANGE_TOLERANCE_PX
            || (before.y.0 - glide.expected.y.0).abs() > EXTERNAL_CHANGE_TOLERANCE_PX
        {
            self.glide = None;
            return;
        }
        glide.x.reconcile_shift(after.x.0 - before.x.0);
        glide.y.reconcile_shift(after.y.0 - before.y.0);
        glide.expected = after;
        if !glide.x.is_active() && !glide.y.is_active() {
            self.glide = None;
        }
    }

    pub(crate) fn step(
        &mut self,
        offset: &Rc<RefCell<Point<PrecisePixels>>>,
        scroll_max: Point<PrecisePixels>,
        window: &mut Window,
        cx: &App,
    ) {
        if let Some(auto) = self.auto.as_mut() {
            if let Some(down) = auto.step_down_px(window) {
                if let Ok(mut now) = offset.try_borrow_mut() {
                    now.y = (now.y - PrecisePixels::from(px(down)))
                        .clamp(-scroll_max.y, PrecisePixels::ZERO);
                }
                window.request_animation_frame();
                return;
            }
            self.auto = None;
        }
        let Some(glide) = self.glide.as_mut() else {
            return;
        };
        let Ok(mut now) = offset.try_borrow_mut() else {
            window.request_animation_frame();
            return;
        };
        if (now.x.0 - glide.expected.x.0).abs() > EXTERNAL_CHANGE_TOLERANCE_PX
            || (now.y.0 - glide.expected.y.0).abs() > EXTERNAL_CHANGE_TOLERANCE_PX
        {
            self.glide = None;
            return;
        }
        if !glide_enabled(cx) {
            now.x = (now.x + PrecisePixels(glide.x.remaining()))
                .clamp(-scroll_max.x, PrecisePixels::ZERO);
            now.y = (now.y + PrecisePixels(glide.y.remaining()))
                .clamp(-scroll_max.y, PrecisePixels::ZERO);
            self.glide = None;
            return;
        }
        let dt = next_step_dt(
            &mut glide.last,
            &mut glide.started,
            window.refresh_interval(cx),
        );
        let step_x = PrecisePixels(glide.x.advance(dt));
        let step_y = PrecisePixels(glide.y.advance(dt));
        let next_x = (now.x + step_x).clamp(-scroll_max.x, PrecisePixels::ZERO);
        let next_y = (now.y + step_y).clamp(-scroll_max.y, PrecisePixels::ZERO);
        if next_x != now.x + step_x {
            glide.x.clear();
        }
        if next_y != now.y + step_y {
            glide.y.clear();
        }
        now.x = next_x;
        now.y = next_y;
        glide.expected = *now;
        let done = !glide.x.is_active() && !glide.y.is_active();
        if done {
            self.glide = None;
        } else {
            window.request_animation_frame();
        }
    }
}

#[derive(Debug)]
struct ListGlide {
    axis: GlideAxis,
    last: Instant,
    started: bool,
    programmatic_gen: u64,
}

pub(crate) struct ListStep {
    pub(crate) distance: Pixels,
    pub(crate) programmatic_gen: u64,
    pub(crate) request_next_frame: bool,
    pub(crate) is_auto: bool,
}

/// Owned, measurement-invariant scroll physics state inside `ListState`.
#[derive(Debug, Default)]
pub(crate) struct ListMotion {
    glide: Option<ListGlide>,
    auto: Option<AutoScroll>,
    pending_delta: Pixels,
    programmatic_gen: u64,
    user_scroll_gen: u64,
}

impl ListMotion {
    pub(crate) fn user_scroll_gen(&self) -> u64 {
        self.user_scroll_gen
    }

    pub(crate) fn programmatic_gen(&self) -> u64 {
        self.programmatic_gen
    }

    pub(crate) fn bump_user_scroll(&mut self) {
        self.user_scroll_gen = self.user_scroll_gen.wrapping_add(1);
    }

    pub(crate) fn stop_auto(&mut self) {
        if let Some(auto) = self.auto.take() {
            auto.stop();
        }
    }

    pub(crate) fn mark_programmatic(&mut self) {
        self.programmatic_gen = self.programmatic_gen.wrapping_add(1);
        self.glide = None;
        self.pending_delta = px(0.);
        self.stop_auto();
    }

    pub(crate) fn clear_glide(&mut self) {
        self.glide = None;
    }

    pub(crate) fn queue_immediate(&mut self, distance: Pixels) {
        self.glide = None;
        self.stop_auto();
        self.pending_delta += distance;
    }

    pub(crate) fn take_pending_delta(&mut self) -> Pixels {
        std::mem::replace(&mut self.pending_delta, px(0.))
    }

    pub(crate) fn start_auto(&mut self, at: Point<Pixels>) {
        self.glide = None;
        self.pending_delta = px(0.);
        self.auto = Some(AutoScroll::start(at));
        self.bump_user_scroll();
    }

    pub(crate) fn release_auto(&mut self, at: Point<Pixels>) -> bool {
        let Some(auto) = self.auto.as_ref() else {
            return false;
        };
        if !auto.is_live() {
            self.auto = None;
            return false;
        }
        if auto.should_release(at) {
            auto.stop();
            self.auto = None;
            true
        } else {
            false
        }
    }

    /// Pushes a relative `distance` (+down / -up) into the list's Hermite glide.
    /// `min_rem` (negative) and `max_rem` (positive) are only provided when the boundary
    /// in that direction is 100% measured so unmeasured items never prematurely clamp travel.
    pub(crate) fn push(
        &mut self,
        distance: Pixels,
        min_rem: Option<f64>,
        max_rem: Option<f64>,
        cx: &App,
    ) -> bool {
        self.stop_auto();
        let (rest_secs, again_secs) = glide_durations(Some(cx));
        let old_rem = self
            .glide
            .as_ref()
            .filter(|g| g.programmatic_gen == self.programmatic_gen)
            .map_or(0.0, |g| g.axis.remaining());
        let mut new_rem = old_rem + f64::from(f32::from(distance));
        if let Some(min) = min_rem {
            new_rem = new_rem.max(min);
        }
        if let Some(max) = max_rem {
            new_rem = new_rem.min(max);
        }
        let changed = (new_rem - old_rem).abs() >= DONE_EPS_PX;
        if new_rem.abs() < DONE_EPS_PX {
            self.glide = None;
            if changed {
                self.bump_user_scroll();
            }
            return changed;
        }
        if !changed {
            return false;
        }
        let was_idle = old_rem.abs() < DONE_EPS_PX;
        let programmatic_gen = self.programmatic_gen;
        let glide = self.glide.get_or_insert_with(|| ListGlide {
            axis: GlideAxis::default(),
            last: clock_now(),
            started: false,
            programmatic_gen,
        });
        if was_idle || glide.programmatic_gen != programmatic_gen {
            glide.last = clock_now();
            glide.started = false;
            glide.programmatic_gen = programmatic_gen;
        }
        glide.axis.retarget(new_rem, rest_secs, again_secs);
        self.bump_user_scroll();
        true
    }

    pub(crate) fn take_step(&mut self, window: &Window, cx: &App) -> Option<ListStep> {
        if let Some(auto) = self.auto.as_mut() {
            if let Some(down) = auto.step_down_px(window) {
                return Some(ListStep {
                    distance: px(down),
                    programmatic_gen: self.programmatic_gen,
                    request_next_frame: true,
                    is_auto: true,
                });
            }
            self.auto = None;
        }
        if self.pending_delta != px(0.) {
            let distance = self.pending_delta;
            self.pending_delta = px(0.);
            return Some(ListStep {
                distance,
                programmatic_gen: self.programmatic_gen,
                request_next_frame: false,
                is_auto: false,
            });
        }
        let glide = self.glide.as_mut()?;
        if glide.programmatic_gen != self.programmatic_gen {
            self.glide = None;
            return None;
        }
        if !glide_enabled(cx) {
            let rem = glide.axis.remaining();
            self.glide = None;
            return Some(ListStep {
                distance: px(rem as f32),
                programmatic_gen: self.programmatic_gen,
                request_next_frame: false,
                is_auto: false,
            });
        }
        let dt = next_step_dt(
            &mut glide.last,
            &mut glide.started,
            window.refresh_interval(cx),
        );
        let step = glide.axis.advance(dt);
        let more = glide.axis.is_active();
        if !more {
            self.glide = None;
        }
        Some(ListStep {
            distance: px(step as f32),
            programmatic_gen: self.programmatic_gen,
            request_next_frame: more,
            is_auto: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hermite_glide_is_smooth_and_monotone_across_refresh_rates() {
        for hz in [60.0_f64, 120.0, 165.0, 240.0] {
            let dt = 1.0 / hz;
            let mut axis = GlideAxis::default();
            axis.retarget(100.0, 0.180, 0.120);
            let mut steps = Vec::new();
            let mut total = 0.0;
            while axis.is_active() {
                let step = axis.advance(dt);
                assert!(step > 0.0, "step must be strictly positive at {hz}Hz");
                total += step;
                steps.push(step);
                assert!(steps.len() <= 100, "glide failed to converge at {hz}Hz");
            }
            assert!((total - 100.0).abs() < 1e-6, "exact landing at {hz}Hz");
            let peak = steps.iter().copied().fold(0.0_f64, f64::max);
            assert!(
                steps[0] < peak * 0.6,
                "frame 1 ({:.2}px) should ease in smoothly below peak ({:.2}px) at {hz}Hz",
                steps[0],
                peak
            );
            let last = *steps.last().unwrap_or(&0.0);
            assert!(
                last < peak * 0.5,
                "tail frame ({:.2}px) should ease out smoothly below peak ({:.2}px) at {hz}Hz",
                last,
                peak
            );
        }
    }

    #[test]
    fn rapid_repeated_notches_blend_velocity_without_overshoot_or_jolt() {
        let dt = 1.0 / 165.0;
        let mut axis = GlideAxis::default();
        axis.retarget(100.0, 0.180, 0.120);
        let mut total = 0.0;
        let mut last_step = 0.0;
        for _ in 0..7 {
            last_step = axis.advance(dt);
            total += last_step;
        }
        axis.retarget(axis.remaining() + 100.0, 0.180, 0.120);
        let blended_step = axis.advance(dt);
        total += blended_step;
        assert!(
            blended_step >= last_step * 0.8 && blended_step <= last_step * 2.5,
            "velocity blend should stay smooth across rapid notch ({last_step:.2} -> {blended_step:.2})"
        );
        while axis.is_active() {
            let step = axis.advance(dt);
            assert!(step > 0.0, "no overshoot or backward step");
            total += step;
        }
        assert!((total - 200.0).abs() < 1e-6, "exact 200px landing");
    }

    #[test]
    fn direction_reversal_resets_velocity_cleanly() {
        let dt = 1.0 / 165.0;
        let mut axis = GlideAxis::default();
        axis.retarget(100.0, 0.180, 0.120);
        for _ in 0..6 {
            axis.advance(dt);
        }
        let rem = axis.remaining();
        axis.retarget(rem - 200.0, 0.180, 0.120);
        let first_rev = axis.advance(dt);
        assert!(first_rev < 0.0, "reversal must move immediately in new direction");
        let mut total = first_rev;
        while axis.is_active() {
            let step = axis.advance(dt);
            assert!(step < 0.0, "reversed glide must stay monotone");
            total += step;
        }
        assert!((total - (rem - 200.0)).abs() < 1e-6);
    }

    #[test]
    fn frame1_dt_uses_real_elapsed_time_and_refresh_fallback_only_when_instant() {
        let t0 = Instant::now();
        crate::clock::set_clock(Some(t0));
        let mut last = t0;
        let mut started = false;
        let refresh = Some(Duration::from_micros(6_061));

        // Same-tick frame (0ms elapsed): falls back to display refresh interval.
        let instant_dt = next_step_dt(&mut last, &mut started, refresh);
        assert!((instant_dt - 0.006_061).abs() < 1e-5, "got {instant_dt}");

        // Real elapsed frame 1 (11ms elapsed after push): honors actual 11ms instead of 6.06ms.
        let mut last2 = t0;
        let mut started2 = false;
        crate::clock::set_clock(Some(t0 + Duration::from_millis(11)));
        let real_dt = next_step_dt(&mut last2, &mut started2, refresh);
        assert!((real_dt - 0.011).abs() < 1e-5, "got {real_dt}");

        crate::clock::set_clock(None);
    }

    #[test]
    fn active_auto_cancels_across_containers_and_drops_cleanly() {
        let mut a = ScrollMotion::default();
        let mut b = ListMotion::default();
        a.start_auto(Point::default());
        assert!(a.auto.as_ref().is_some_and(AutoScroll::is_live));

        // Starting autoscroll on a List automatically cancels the Div's autoscroll.
        b.start_auto(Point::default());
        assert!(!a.auto.as_ref().is_some_and(AutoScroll::is_live));
        assert!(b.auto.as_ref().is_some_and(AutoScroll::is_live));

        // Dropping the ListMotion clears the weak token with zero leak.
        drop(b);
        assert!(!stop_any_auto());
    }

    #[test]
    fn push_does_not_clamp_stationary_axis_and_cancels_active_auto() {
        let mut motion = ScrollMotion::default();
        motion.start_auto(Point::default());
        assert!(motion.auto.as_ref().is_some_and(AutoScroll::is_live));

        // Programmatic offset on Y (-250) exceeds stale scroll_max.y (100); a horizontal push
        // must glide only X and leave stationary Y untouched, while stopping autoscroll.
        let pushed = motion.push(
            Point::new(PrecisePixels(0.0), PrecisePixels(-250.0)),
            Point::new(PrecisePixels(200.0), PrecisePixels(100.0)),
            Point::new(px(-40.), px(0.)),
            None,
        );
        assert!(pushed);
        assert!(motion.auto.is_none(), "wheel push must stop active autoscroll");
        let glide = motion.glide.as_ref().expect("active glide");
        assert!((glide.x.remaining() - (-40.0)).abs() < 1e-6);
        assert_eq!(glide.y.remaining(), 0.0, "stationary Y axis must not be clamped");
    }
}
