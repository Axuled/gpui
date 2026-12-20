//! Unified placement and motion rules for floating parts (tooltips, menus, popovers).
//!
//! One rule for every floating part: its preferred side of the target, the opposite side
//! if it would be cut off and fits better there, then slid along that edge to stay whole
//! inside the visible window bounds with a margin.

use std::cell::Cell;
use std::time::Duration;

use crate::{App, Bounds, Global, Pixels, Point, Size, Window, point, px};

/// Which side of its target a floating part opens on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Side {
    /// Above the target.
    Above,
    /// Below the target (default for tooltips).
    #[default]
    Below,
    /// To the left of the target.
    Left,
    /// To the right of the target.
    Right,
}

impl Side {
    fn flipped(self) -> Side {
        match self {
            Side::Above => Side::Below,
            Side::Below => Side::Above,
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        }
    }
}

/// How a floating part aligns along the target edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    /// Aligned with the target's start edge.
    Start,
    /// Centered on the target.
    #[default]
    Center,
    /// Aligned with the target's end edge.
    End,
}

/// Global layout and motion configuration for floating parts.
#[derive(Clone, Copy, Debug)]
pub struct Floats {
    /// Distance between a tooltip and its target element.
    pub tooltip_gap: Pixels,
    /// Margin every floating part keeps from the visible window edge.
    pub margin: Pixels,
    /// Tooltip enter/leave motion (`None` shows/hides immediately).
    pub tooltip_motion: Option<TooltipMotion>,
    /// Menu/popover opening motion (`None` opens immediately).
    pub menu_motion: Option<MenuMotion>,
}

/// Opening fade and slide animation for menus and popovers.
#[derive(Clone, Copy, Debug)]
pub struct MenuMotion {
    /// Duration of the opening animation.
    pub over: Duration,
    /// Initial slide distance from the side the menu opened on.
    pub slide: Pixels,
}

/// Initial opacity on frame 0 so opening menus appear softly visible immediately
/// instead of wasting frame 0 on an invisible 0.0 opacity frame.
const MENU_INITIAL_OPACITY: f32 = 0.28;

impl MenuMotion {
    /// Returns `(opacity, offset, finished)` at `since` after opening on `side`.
    pub fn opening(&self, side: Side, since: Duration) -> (f32, Point<Pixels>, bool) {
        if self.over.is_zero() {
            return (1., Point::default(), true);
        }
        let t = (since.as_secs_f32() / self.over.as_secs_f32()).clamp(0., 1.);
        let eased = 1. - (1. - t).powi(3);
        let opacity = MENU_INITIAL_OPACITY + (1. - MENU_INITIAL_OPACITY) * eased;
        let left = self.slide * (1. - eased);
        let shift = match side {
            Side::Below => point(px(0.), -left),
            Side::Above => point(px(0.), left),
            Side::Right => point(-left, px(0.)),
            Side::Left => point(left, px(0.)),
        };
        (opacity, shift, t >= 1.)
    }
}

/// Enter and leave motion parameters for tooltips.
#[derive(Clone, Copy, Debug)]
pub struct TooltipMotion {
    /// Duration of the enter animation.
    pub enter: Duration,
    /// Duration of the leave animation.
    pub leave: Duration,
    /// Initial scale factor on enter.
    pub from: f32,
    /// Overshoot fraction past 1.0 before settling.
    pub overshoot: f32,
}

impl Default for Floats {
    fn default() -> Self {
        Floats {
            tooltip_gap: px(6.),
            margin: px(8.),
            tooltip_motion: None,
            menu_motion: None,
        }
    }
}

impl Global for Floats {}

impl Floats {
    /// Returns the app's configured `Floats` global, or defaults if unset.
    pub fn of(cx: &App) -> Floats {
        cx.try_global::<Floats>().copied().unwrap_or_default()
    }
}

impl TooltipMotion {
    /// Returns `(opacity, scale, finished)` at `since` after enter started.
    pub fn entering(&self, since: Duration) -> (f32, f32, bool) {
        let t = (since.as_secs_f32() / self.enter.as_secs_f32().max(0.001)).min(1.);
        let opacity = 1. - (1. - t) * (1. - t);
        let c1 = 1.70158 * (self.overshoot / 0.1).clamp(0., 1.);
        let c3 = c1 + 1.;
        let u = t - 1.;
        let back = 1. + c3 * u * u * u + c1 * u * u;
        let scale = self.from + (1. - self.from) * back;
        (opacity, scale, t >= 1.)
    }

    /// Returns `(opacity, finished)` at `since` after leave started.
    pub fn leaving(&self, since: Duration) -> (f32, bool) {
        let t = (since.as_secs_f32() / self.leave.as_secs_f32().max(0.001)).min(1.);
        (1. - t, t >= 1.)
    }
}

/// Visible window bounds in window coordinates, intersected with its display.
pub fn float_limits(window: &Window, cx: &App) -> Bounds<Pixels> {
    let view = Bounds {
        origin: point(px(0.), px(0.)),
        size: window.viewport_size(),
    };
    let Some(display) = window.display(cx) else {
        return view;
    };
    let visible = display.visible_bounds();
    let screen = if visible.size.width > px(0.) && visible.size.height > px(0.) {
        visible
    } else {
        display.bounds()
    };
    let at = window.bounds().origin;
    let monitor = Bounds {
        origin: point(screen.origin.x - at.x, screen.origin.y - at.y),
        size: screen.size,
    };
    let seen = view.intersect(&monitor);
    if seen.size.width > px(0.) && seen.size.height > px(0.) {
        seen
    } else {
        view
    }
}

/// Places a floating box of `size` on `side` of `target`, flipping to the opposite side if
/// cut off and clamping inside `limits` with `margin`.
pub fn place_float(
    target: Bounds<Pixels>,
    size: Size<Pixels>,
    side: Side,
    align: Align,
    gap: Pixels,
    limits: Bounds<Pixels>,
    margin: Pixels,
) -> Bounds<Pixels> {
    place_float_on(target, size, side, align, gap, limits, margin).0
}

/// Like [`place_float`], also returning the final resolved [`Side`].
pub fn place_float_on(
    target: Bounds<Pixels>,
    size: Size<Pixels>,
    side: Side,
    align: Align,
    gap: Pixels,
    limits: Bounds<Pixels>,
    margin: Pixels,
) -> (Bounds<Pixels>, Side) {
    let inner = Bounds {
        origin: point(limits.left() + margin, limits.top() + margin),
        size: crate::size(
            (limits.size.width - margin * 2.).max(px(0.)),
            (limits.size.height - margin * 2.).max(px(0.)),
        ),
    };
    let room = |s: Side| match s {
        Side::Above => target.top() - gap - inner.top(),
        Side::Below => inner.bottom() - (target.bottom() + gap),
        Side::Left => target.left() - gap - inner.left(),
        Side::Right => inner.right() - (target.right() + gap),
    };
    let need = |s: Side| match s {
        Side::Above | Side::Below => size.height,
        Side::Left | Side::Right => size.width,
    };
    let side = if room(side) >= need(side) || room(side) >= room(side.flipped()) {
        side
    } else {
        side.flipped()
    };
    let along = |start: Pixels, len: Pixels, own: Pixels| match align {
        Align::Start => start,
        Align::Center => start + (len - own) / 2.,
        Align::End => start + len - own,
    };
    let (x, y) = match side {
        Side::Above => (
            along(target.left(), target.size.width, size.width),
            target.top() - gap - size.height,
        ),
        Side::Below => (
            along(target.left(), target.size.width, size.width),
            target.bottom() + gap,
        ),
        Side::Left => (
            target.left() - gap - size.width,
            along(target.top(), target.size.height, size.height),
        ),
        Side::Right => (
            target.right() + gap,
            along(target.top(), target.size.height, size.height),
        ),
    };
    let slide = |at: Pixels, own: Pixels, lo: Pixels, hi: Pixels| {
        if at + own > hi {
            (hi - own).max(lo)
        } else {
            at.max(lo)
        }
    };
    let x = slide(x, size.width, inner.left(), inner.right());
    let y = slide(y, size.height, inner.top(), inner.bottom());
    (Bounds { origin: point(x, y), size }, side)
}

thread_local! {
    static TRIGGER: Cell<Option<Bounds<Pixels>>> = const { Cell::new(None) };
}

/// Bounds of the trigger element for the floating part currently being laid out or painted.
pub fn float_trigger() -> Option<Bounds<Pixels>> {
    TRIGGER.with(|t| t.get())
}

/// Runs `f` with `trigger` as the active float trigger, restoring the previous trigger on exit.
#[allow(dead_code)]
pub(crate) fn with_float_trigger<R>(trigger: Option<Bounds<Pixels>>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Bounds<Pixels>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TRIGGER.with(|t| t.set(self.0));
        }
    }
    let before = TRIGGER.with(|t| t.replace(trigger));
    let _guard = Restore(before);
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_float_flips_when_clipped_and_clamps_to_margin() {
        let limits = Bounds::new(point(px(0.), px(0.)), crate::size(px(300.), px(200.)));
        let target = Bounds::new(point(px(260.), px(170.)), crate::size(px(30.), px(20.)));
        let (placed, side) = place_float_on(
            target,
            crate::size(px(120.), px(60.)),
            Side::Below,
            Align::Center,
            px(6.),
            limits,
            px(8.),
        );
        assert_eq!(side, Side::Above);
        assert_eq!(placed.origin.y, px(170. - 6. - 60.));
        assert_eq!(placed.right(), px(300. - 8.));
    }

    #[test]
    fn menu_motion_starts_visibly_on_frame_zero_and_settles_smoothly() {
        let motion = MenuMotion {
            over: Duration::from_millis(120),
            slide: px(3.),
        };
        let (op0, shift0, done0) = motion.opening(Side::Below, Duration::ZERO);
        assert!((0.25..=0.35).contains(&op0), "frame 0 must be softly visible, got {op0}");
        assert_eq!(shift0, point(px(0.), px(-3.)));
        assert!(!done0);

        let (op_mid, shift_mid, done_mid) =
            motion.opening(Side::Above, Duration::from_millis(60));
        assert!(op_mid > op0 && op_mid < 1.0, "midpoint opacity={op_mid}");
        assert!(shift_mid.y > px(0.) && shift_mid.y < px(3.));
        assert!(!done_mid);

        let (op_end, shift_end, done_end) =
            motion.opening(Side::Left, Duration::from_millis(120));
        assert_eq!(op_end, 1.0);
        assert_eq!(shift_end, point(px(0.), px(0.)));
        assert!(done_end);

        let (_, shift_right, _) = motion.opening(Side::Right, Duration::ZERO);
        assert_eq!(shift_right, point(px(-3.), px(0.)));

        let zero = MenuMotion {
            over: Duration::ZERO,
            slide: px(3.),
        };
        assert_eq!(
            zero.opening(Side::Below, Duration::ZERO),
            (1.0, point(px(0.), px(0.)), true)
        );
    }
}
