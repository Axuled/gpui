//! Smooth mouse-wheel notch glide and middle-button autoscroll shared by
//! scrollable `Div` / `ScrollHandle` containers and `List` (Patches 11, 65, 94).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::{
    App, ListState, Pixels, Point, WheelGlide, Window, clock_now, geometry::PrecisePixels, px,
};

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
            (velocity * duration).abs().clamp(min_mag, max_mag).copysign(new_remaining)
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

struct Glide {
    x: GlideAxis,
    y: GlideAxis,
    last: Instant,
    started: bool,
    expected: Point<PrecisePixels>,
}

struct ListGlide {
    axis: GlideAxis,
    last: Instant,
    started: bool,
    expected_y: Pixels,
}

struct Auto {
    key: usize,
    origin: Point<Pixels>,
    started: Instant,
    last: Instant,
    moved: bool,
}

thread_local! {
    static GLIDES: RefCell<HashMap<usize, Glide>> = RefCell::new(HashMap::new());
    static AUTO: RefCell<Option<Auto>> = const { RefCell::new(None) };
    static LIST_GLIDES: RefCell<HashMap<usize, ListGlide>> = RefCell::new(HashMap::new());
    static LIST_GENS: RefCell<HashMap<usize, u64>> = RefCell::new(HashMap::new());
    static LIST_AUTO: RefCell<Option<Auto>> = const { RefCell::new(None) };
}

fn offset_key(offset: &Rc<RefCell<Point<PrecisePixels>>>) -> usize {
    Rc::as_ptr(offset) as usize
}

fn list_key(state: &ListState) -> usize {
    state.identity_key()
}

fn bump_list_gen(k: usize) -> u64 {
    LIST_GENS.with(|gens| {
        let mut gens = gens.borrow_mut();
        let next = gens.get(&k).copied().unwrap_or(0).wrapping_add(1);
        gens.insert(k, next);
        next
    })
}

fn current_list_gen(k: usize) -> u64 {
    LIST_GENS.with(|gens| gens.borrow().get(&k).copied().unwrap_or(0))
}

fn next_step_dt(last: &mut Instant, started: &mut bool, refresh: Option<Duration>) -> f64 {
    let now = clock_now();
    let dt = if !*started {
        *started = true;
        if crate::clock::clock_override().is_some() && now > *last {
            (now - *last).as_secs_f64()
        } else {
            refresh.map_or(DEFAULT_FRAME_DT_SECS, |d| d.as_secs_f64())
        }
    } else {
        now.saturating_duration_since(*last).as_secs_f64()
    };
    *last = now;
    dt.clamp(MIN_DT_SECS, MAX_DT_SECS)
}

pub(crate) fn auto_active() -> bool {
    AUTO.with(|a| a.borrow().is_some())
}

pub(crate) fn start_auto(offset: &Rc<RefCell<Point<PrecisePixels>>>, at: Point<Pixels>) {
    cancel(offset);
    let now = clock_now();
    AUTO.with(|a| {
        *a.borrow_mut() = Some(Auto {
            key: offset_key(offset),
            origin: at,
            started: now,
            last: now,
            moved: false,
        });
    });
}

pub(crate) fn stop_auto() {
    AUTO.with(|a| *a.borrow_mut() = None);
}

pub(crate) fn release_auto(offset: &Rc<RefCell<Point<PrecisePixels>>>, at: Point<Pixels>) -> bool {
    AUTO.with(|a| {
        let mut a = a.borrow_mut();
        let Some(auto) = a.as_ref().filter(|x| x.key == offset_key(offset)) else {
            return false;
        };
        let held = auto.moved
            || (at.y - auto.origin.y).abs() > px(12.)
            || clock_now().saturating_duration_since(auto.started).as_millis() > 350;
        if held {
            *a = None;
        }
        held
    })
}

fn auto_step(offset: &Rc<RefCell<Point<PrecisePixels>>>, window: &Window) -> bool {
    AUTO.with(|a| {
        let mut a = a.borrow_mut();
        let Some(auto) = a.as_mut().filter(|x| x.key == offset_key(offset)) else {
            return false;
        };
        let now = clock_now();
        let dt = now.saturating_duration_since(auto.last).as_secs_f32().min(0.05);
        auto.last = now;
        let dy = f32::from(window.mouse_position().y - auto.origin.y);
        let past = (dy.abs() - 10.).max(0.);
        if past > 2. {
            auto.moved = true;
        }
        let speed = past * 6. + past * past * 0.06;
        if let Ok(mut o) = offset.try_borrow_mut() {
            o.y = o.y - PrecisePixels::from(px(speed * dt * dy.signum()));
        }
        true
    })
}

pub(crate) fn push(
    offset: &Rc<RefCell<Point<PrecisePixels>>>,
    scroll_max: Point<PrecisePixels>,
    delta: Point<Pixels>,
    cx: Option<&App>,
) -> bool {
    let now_offset = *offset.borrow();
    let delta = delta.map(PrecisePixels::from);
    let (rest_secs, again_secs) = glide_durations(cx);
    GLIDES.with(|g| {
        let mut g = g.borrow_mut();
        let k = offset_key(offset);
        let (old_rem_x, old_rem_y) = g
            .get(&k)
            .map_or((0.0, 0.0), |gl| (gl.x.remaining(), gl.y.remaining()));
        let target_x =
            (now_offset.x.0 + old_rem_x + delta.x.0).clamp(-scroll_max.x.0, 0.0);
        let target_y =
            (now_offset.y.0 + old_rem_y + delta.y.0).clamp(-scroll_max.y.0, 0.0);
        let new_rem_x = target_x - now_offset.x.0;
        let new_rem_y = target_y - now_offset.y.0;
        let changed = (new_rem_x - old_rem_x).abs() >= DONE_EPS_PX
            || (new_rem_y - old_rem_y).abs() >= DONE_EPS_PX;
        if new_rem_x.abs() < DONE_EPS_PX && new_rem_y.abs() < DONE_EPS_PX {
            g.remove(&k);
            return changed;
        }
        let was_idle = old_rem_x.abs() < DONE_EPS_PX && old_rem_y.abs() < DONE_EPS_PX;
        let glide = g.entry(k).or_insert(Glide {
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
        changed
    })
}

/// Reconciles an active glide when `prepaint` clamps `scroll_offset` due to a layout or `scroll_max`
/// change, preserving queued notches and reverse-direction glides without overshooting the target.
pub(crate) fn reconcile_clamp(
    offset: &Rc<RefCell<Point<PrecisePixels>>>,
    before: Point<PrecisePixels>,
    after: Point<PrecisePixels>,
) {
    GLIDES.with(|g| {
        let mut g = g.borrow_mut();
        let k = offset_key(offset);
        let Some(glide) = g.get_mut(&k) else {
            return;
        };
        if (before.x.0 - glide.expected.x.0).abs() > EXTERNAL_CHANGE_TOLERANCE_PX
            || (before.y.0 - glide.expected.y.0).abs() > EXTERNAL_CHANGE_TOLERANCE_PX
        {
            g.remove(&k);
            return;
        }
        glide.x.reconcile_shift(after.x.0 - before.x.0);
        glide.y.reconcile_shift(after.y.0 - before.y.0);
        glide.expected = after;
        if !glide.x.is_active() && !glide.y.is_active() {
            g.remove(&k);
        }
    });
}

pub(crate) fn cancel(offset: &Rc<RefCell<Point<PrecisePixels>>>) {
    GLIDES.with(|g| g.borrow_mut().remove(&offset_key(offset)));
}

pub(crate) fn step(
    offset: &Rc<RefCell<Point<PrecisePixels>>>,
    scroll_max: Point<PrecisePixels>,
    window: &mut Window,
    cx: &App,
) {
    if auto_step(offset, window) {
        window.request_animation_frame();
        return;
    }
    let refresh = window.refresh_interval(cx);
    let more = GLIDES.with(|g| {
        let mut g = g.borrow_mut();
        let k = offset_key(offset);
        let Some(glide) = g.get_mut(&k) else {
            return false;
        };
        let Ok(mut now) = offset.try_borrow_mut() else {
            return true;
        };
        if (now.x.0 - glide.expected.x.0).abs() > EXTERNAL_CHANGE_TOLERANCE_PX
            || (now.y.0 - glide.expected.y.0).abs() > EXTERNAL_CHANGE_TOLERANCE_PX
        {
            g.remove(&k);
            return false;
        }
        if cx.reduce_motion() {
            now.x = (now.x + PrecisePixels(glide.x.remaining()))
                .clamp(-scroll_max.x, PrecisePixels::ZERO);
            now.y = (now.y + PrecisePixels(glide.y.remaining()))
                .clamp(-scroll_max.y, PrecisePixels::ZERO);
            g.remove(&k);
            return false;
        }
        let dt = next_step_dt(&mut glide.last, &mut glide.started, refresh);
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
            g.remove(&k);
        }
        !done
    });
    if more {
        window.request_animation_frame();
    }
}

pub(crate) fn list_push(state: &ListState, distance: Pixels, cx: &App) -> bool {
    let Some((scroll_max, exact_max)) = state.scroll_max_px() else {
        return false;
    };
    let k = list_key(state);
    let now_y = state.scroll_top_px();
    let now_y_f = f64::from(f32::from(now_y));
    let max_y_f = f64::from(f32::from(scroll_max));
    let (rest_secs, again_secs) = glide_durations(Some(cx));
    let changed = LIST_GLIDES.with(|g| {
        let mut g = g.borrow_mut();
        let old_rem = g.get(&k).map_or(0.0, |gl| gl.axis.remaining());
        let raw_target = now_y_f + old_rem + f64::from(f32::from(distance));
        let target_y = if exact_max || now_y_f >= max_y_f - DONE_EPS_PX {
            raw_target.clamp(0.0, max_y_f)
        } else {
            raw_target.max(0.0)
        };
        let new_rem = target_y - now_y_f;
        let changed = (new_rem - old_rem).abs() >= DONE_EPS_PX;
        if new_rem.abs() < DONE_EPS_PX {
            g.remove(&k);
            return changed;
        }
        if !changed {
            return false;
        }
        let was_idle = old_rem.abs() < DONE_EPS_PX;
        let glide = g.entry(k).or_insert(ListGlide {
            axis: GlideAxis::default(),
            last: clock_now(),
            started: false,
            expected_y: now_y,
        });
        if was_idle {
            glide.last = clock_now();
            glide.started = false;
        }
        glide.axis.retarget(new_rem, rest_secs, again_secs);
        glide.expected_y = now_y;
        true
    });
    if changed {
        bump_list_gen(k);
    }
    changed
}

pub(crate) fn list_cancel(state: &ListState) {
    let k = list_key(state);
    bump_list_gen(k);
    LIST_GLIDES.with(|g| g.borrow_mut().remove(&k));
}

pub(crate) fn list_auto_active() -> bool {
    LIST_AUTO.with(|a| a.borrow().is_some())
}

pub(crate) fn list_start_auto(state: &ListState, at: Point<Pixels>) {
    list_cancel(state);
    let now = clock_now();
    LIST_AUTO.with(|a| {
        *a.borrow_mut() = Some(Auto {
            key: list_key(state),
            origin: at,
            started: now,
            last: now,
            moved: false,
        });
    });
}

pub(crate) fn list_stop_auto() {
    LIST_AUTO.with(|a| *a.borrow_mut() = None);
}

pub(crate) fn list_release_auto(state: &ListState, at: Point<Pixels>) -> bool {
    LIST_AUTO.with(|a| {
        let mut a = a.borrow_mut();
        let Some(auto) = a.as_ref().filter(|x| x.key == list_key(state)) else {
            return false;
        };
        let held = auto.moved
            || (at.y - auto.origin.y).abs() > px(12.)
            || clock_now().saturating_duration_since(auto.started).as_millis() > 350;
        if held {
            *a = None;
        }
        held
    })
}

pub(crate) fn list_step(state: &ListState, window: &mut Window, cx: &mut App) {
    let k = list_key(state);
    let auto = LIST_AUTO.with(|a| {
        let mut a = a.borrow_mut();
        let auto = a.as_mut().filter(|x| x.key == k)?;
        let now = clock_now();
        let dt = now.saturating_duration_since(auto.last).as_secs_f32().min(0.05);
        auto.last = now;
        let dy = f32::from(window.mouse_position().y - auto.origin.y);
        let past = (dy.abs() - 10.).max(0.);
        if past > 2. {
            auto.moved = true;
        }
        Some((past * 6. + past * past * 0.06) * dt * dy.signum())
    });
    if let Some(down) = auto {
        state.step_scroll_by(px(down), window, cx);
        window.request_animation_frame();
        return;
    }
    let gen_before = current_list_gen(k);
    let Some(mut glide) = LIST_GLIDES.with(|g| g.borrow_mut().remove(&k)) else {
        return;
    };
    let now_y = state.scroll_top_px();
    if (now_y - glide.expected_y).abs() > px(EXTERNAL_CHANGE_TOLERANCE_PX as f32) {
        return;
    }
    if !glide_enabled(cx) {
        state.step_scroll_by(px(glide.axis.remaining() as f32), window, cx);
        return;
    }
    let dt = next_step_dt(
        &mut glide.last,
        &mut glide.started,
        window.refresh_interval(cx),
    );
    let step = px(glide.axis.advance(dt) as f32);
    let moved = state.step_scroll_by(step, window, cx);
    if current_list_gen(k) != gen_before {
        return;
    }
    let after_y = state.scroll_top_px();
    let clamped = (after_y - now_y - step).abs() > px(EXTERNAL_CHANGE_TOLERANCE_PX as f32);
    glide.expected_y = after_y;
    if moved && !clamped && glide.axis.is_active() {
        LIST_GLIDES.with(|g| g.borrow_mut().insert(k, glide));
        window.request_animation_frame();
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
        // Second notch arrives mid-glide: duration switches to again (120ms) and velocity carries over.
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
}
