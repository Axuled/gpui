//! Smooth mouse-wheel notch glide and middle-button autoscroll shared by
//! scrollable `Div` / `ScrollHandle` containers and `List` (Patches 11, 65, 94).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use crate::{
    App, ListState, Pixels, Point, WheelGlide, Window, geometry::PrecisePixels, point, px,
};

/// Whether smooth wheel notch gliding is enabled in `cx` (opt-in via `WheelGlide` global
/// and disabled automatically when `reduce_motion` is active).
pub(crate) fn glide_enabled(cx: &App) -> bool {
    !cx.reduce_motion() && cx.try_global::<WheelGlide>().is_some_and(|g| g.rest.is_some())
}

struct Glide {
    left: Point<PrecisePixels>,
    last: Instant,
    expected: Point<PrecisePixels>,
}

struct ListGlide {
    left: Pixels,
    last: Instant,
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

pub(crate) fn auto_active() -> bool {
    AUTO.with(|a| a.borrow().is_some())
}

pub(crate) fn start_auto(offset: &Rc<RefCell<Point<PrecisePixels>>>, at: Point<Pixels>) {
    cancel(offset);
    let now = Instant::now();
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
            || auto.started.elapsed().as_millis() > 350;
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
        let now = Instant::now();
        let dt = (now - auto.last).as_secs_f32().min(0.05);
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

pub(crate) fn push(offset: &Rc<RefCell<Point<PrecisePixels>>>, delta: Point<Pixels>) {
    let now = *offset.borrow();
    let delta = delta.map(PrecisePixels::from);
    GLIDES.with(|g| {
        let mut g = g.borrow_mut();
        let k = offset_key(offset);
        let glide = g.entry(k).or_insert(Glide {
            left: point(PrecisePixels::ZERO, PrecisePixels::ZERO),
            last: Instant::now(),
            expected: now,
        });
        if glide.left.x == PrecisePixels::ZERO && glide.left.y == PrecisePixels::ZERO {
            glide.last = Instant::now();
        }
        glide.left.x += delta.x;
        glide.left.y += delta.y;
        glide.expected = now;
        if glide.left.x.0.abs() < 0.01 && glide.left.y.0.abs() < 0.01 {
            g.remove(&k);
        }
    });
}

pub(crate) fn is_gliding(offset: &Rc<RefCell<Point<PrecisePixels>>>) -> bool {
    GLIDES.with(|g| {
        g.borrow()
            .get(&offset_key(offset))
            .is_some_and(|gl| gl.left.x.0.abs() >= 0.01 || gl.left.y.0.abs() >= 0.01)
    })
}

pub(crate) fn cancel(offset: &Rc<RefCell<Point<PrecisePixels>>>) {
    GLIDES.with(|g| g.borrow_mut().remove(&offset_key(offset)));
}

pub(crate) fn step(
    offset: &Rc<RefCell<Point<PrecisePixels>>>,
    scroll_max: Point<PrecisePixels>,
    window: &mut Window,
) {
    if auto_step(offset, window) {
        window.request_animation_frame();
        return;
    }
    let more = GLIDES.with(|g| {
        let mut g = g.borrow_mut();
        let k = offset_key(offset);
        let Some(glide) = g.get_mut(&k) else {
            return false;
        };
        let Ok(mut now) = offset.try_borrow_mut() else {
            return true;
        };
        if *now != glide.expected {
            g.remove(&k);
            return false;
        }
        let t = Instant::now();
        let dt = (t - glide.last).as_secs_f64().min(0.05);
        glide.last = t;
        let f = 1. - (-dt / 0.045).exp();
        let step = if glide.left.x.0.abs() < 0.5 && glide.left.y.0.abs() < 0.5 {
            glide.left
        } else {
            point(
                PrecisePixels(glide.left.x.0 * f),
                PrecisePixels(glide.left.y.0 * f),
            )
        };
        let next_x = (now.x + step.x).clamp(-scroll_max.x, PrecisePixels::ZERO);
        let next_y = (now.y + step.y).clamp(-scroll_max.y, PrecisePixels::ZERO);
        let hit_x = next_x != now.x + step.x;
        let hit_y = next_y != now.y + step.y;
        now.x = next_x;
        now.y = next_y;
        glide.left.x = if hit_x {
            PrecisePixels::ZERO
        } else {
            glide.left.x - step.x
        };
        glide.left.y = if hit_y {
            PrecisePixels::ZERO
        } else {
            glide.left.y - step.y
        };
        glide.expected = *now;
        let done = glide.left.x.0.abs() < 0.01 && glide.left.y.0.abs() < 0.01;
        if done {
            g.remove(&k);
        }
        !done
    });
    if more {
        window.request_animation_frame();
    }
}

pub(crate) fn list_push(state: &ListState, distance: Pixels) {
    let k = list_key(state);
    bump_list_gen(k);
    let now_y = state.scroll_top_px();
    LIST_GLIDES.with(|g| {
        let mut g = g.borrow_mut();
        let glide = g.entry(k).or_insert(ListGlide {
            left: px(0.),
            last: Instant::now(),
            expected_y: now_y,
        });
        if glide.left == px(0.) {
            glide.last = Instant::now();
        }
        glide.left += distance;
        glide.expected_y = now_y;
    });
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
    let now = Instant::now();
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
            || auto.started.elapsed().as_millis() > 350;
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
        let now = Instant::now();
        let dt = (now - auto.last).as_secs_f32().min(0.05);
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
    if (now_y - glide.expected_y).abs() > px(0.5) {
        return;
    }
    if !glide_enabled(cx) {
        state.step_scroll_by(glide.left, window, cx);
        return;
    }
    let t = Instant::now();
    let dt = (t - glide.last).as_secs_f32().clamp(0.001, 0.05);
    glide.last = t;
    let f = 1. - (-dt / 0.045).exp();
    let step = if glide.left.abs() < px(0.5) {
        glide.left
    } else {
        glide.left * f
    };
    let moved = state.step_scroll_by(step, window, cx);
    if current_list_gen(k) != gen_before {
        return;
    }
    glide.left -= step;
    glide.expected_y = state.scroll_top_px();
    if moved && glide.left.abs() >= px(0.01) {
        LIST_GLIDES.with(|g| g.borrow_mut().insert(k, glide));
        window.request_animation_frame();
    }
}
