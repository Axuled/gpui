//! Locking the pointer to a [`Window`] to read relative mouse movement, as games do.

use crate::{AnyWindowHandle, App, PlatformWindow, PointerLockOptions, Subscription, Window};

pub(crate) type PointerLockObserver = Box<dyn FnMut(bool, &mut Window, &mut App) -> bool + 'static>;

/// Forwards the platform window's pointer lock changes to the window's observers.
pub(super) fn observe_platform_window(
    handle: AnyWindowHandle,
    platform_window: &dyn PlatformWindow,
    cx: &App,
) {
    platform_window.on_pointer_lock_change(Box::new({
        let cx = cx.to_async();
        let foreground_executor = cx.foreground_executor().clone();
        move |locked| {
            let mut cx = cx.clone();
            // Defer the update, as the lock usually changes from inside one: a click handler
            // requests it, for example.
            foreground_executor
                .spawn(async move {
                    // Closing a window releases its lock, so the window can be gone by now.
                    handle
                        .update(&mut cx, |_, window, cx| {
                            window.pointer_lock_changed(locked, cx)
                        })
                        .ok();
                })
                .detach();
        }
    }));
}

impl Window {
    /// Hides the cursor, keeps it in place, and delivers mouse movement as
    /// [`crate::MouseDeltaEvent`]s instead of [`crate::MouseMoveEvent`]s. Returns whether the
    /// pointer is locked.
    ///
    /// Requesting it again while it is locked applies the new `options`. The window has to be in
    /// the foreground. Losing focus, minimizing, and closing the window all release the lock, as
    /// does Escape unless [`PointerLockOptions::release_on_escape`] is off, so follow it with
    /// [`Self::observe_pointer_lock_change`]. Only Windows supports it so far.
    pub fn request_pointer_lock(&self, options: PointerLockOptions) -> bool {
        self.platform_window.request_pointer_lock(options)
    }

    /// Releases the pointer and puts the cursor back where it was. Does nothing if the pointer
    /// isn't locked.
    pub fn release_pointer_lock(&self) {
        self.platform_window.release_pointer_lock();
    }

    /// Whether this window holds the pointer.
    pub fn is_pointer_locked(&self) -> bool {
        self.platform_window.is_pointer_locked()
    }

    /// Registers a callback invoked after the pointer was locked (`true`) or released (`false`),
    /// whether the app or the platform did it.
    pub fn observe_pointer_lock_change(
        &self,
        mut callback: impl FnMut(bool, &mut Window, &mut App) + 'static,
    ) -> Subscription {
        self.pointer_lock_observers
            .insert(Box::new(move |locked, window, cx| {
                callback(locked, window, cx);
                true
            }))
    }

    fn pointer_lock_changed(&mut self, locked: bool, cx: &mut App) {
        self.pointer_lock_observers
            .clone()
            .retain(|callback| callback(locked, self, cx));
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;
    use crate::{
        Bounds, Context, DispatchPhase, InteractiveElement, IntoElement, KeyDownEvent, Keystroke,
        Modifiers, MouseDeltaEvent, MouseMoveEvent, ParentElement, Render, Styled, TestAppContext,
        VisualTestContext, canvas, div, point, px, size,
    };

    #[derive(Default)]
    struct Viewport {
        renders: usize,
        lock_changes: Vec<bool>,
        window_deltas: Rc<RefCell<Vec<(DispatchPhase, MouseDeltaEvent)>>>,
        element_deltas: Vec<MouseDeltaEvent>,
        escapes: usize,
        subscriptions: Vec<Subscription>,
    }

    impl Render for Viewport {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            let window_deltas = self.window_deltas.clone();
            div()
                .size_full()
                .child(canvas(
                    |_, _, _| {},
                    move |_, _, window, _| {
                        window.on_mouse_event(move |event: &MouseDeltaEvent, phase, _, _| {
                            window_deltas.borrow_mut().push((phase, *event));
                        });
                    },
                ))
                .child(
                    // Away from the pointer, which stays wherever it was locked.
                    div()
                        .absolute()
                        .left(px(300.))
                        .size(px(20.))
                        .on_mouse_delta(cx.listener(|this, event, _, _| {
                            this.element_deltas.push(*event);
                        })),
                )
        }
    }

    fn mouse_move(x: f32, y: f32) -> MouseMoveEvent {
        MouseMoveEvent {
            position: point(px(x), px(y)),
            pressed_button: None,
            modifiers: Modifiers::none(),
        }
    }

    fn escape() -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke::parse("escape").unwrap(),
            is_held: false,
            prefer_character_input: false,
        }
    }

    fn open(cx: &mut TestAppContext) -> (crate::Entity<Viewport>, &mut VisualTestContext) {
        let (view, cx) = cx.add_window_view(|_, _| Viewport::default());
        view.update_in(cx, |view, window, cx| {
            let changes = cx.observe_pointer_lock_change(window, |view, locked, window, _| {
                assert_eq!(window.is_pointer_locked(), locked);
                view.lock_changes.push(locked);
            });
            let this = cx.weak_entity();
            let escapes = cx.intercept_keystrokes(move |event, _, cx| {
                if event.keystroke.key == "escape" {
                    this.update(cx, |view, _| view.escapes += 1).unwrap();
                }
            });
            view.subscriptions = vec![changes, escapes];
        });
        cx.run_until_parked();
        (view, cx)
    }

    #[test]
    fn options_release_on_escape_and_confine_to_the_center_by_default() {
        let options = PointerLockOptions::default();
        assert!(options.release_on_escape);
        assert_eq!(options.confine_bounds, None);
    }

    #[crate::test]
    fn a_locked_pointer_reports_deltas_until_escape(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        cx.simulate_event(mouse_move(10., 20.));
        let position = cx.update(|window, _| window.mouse_position());
        assert_eq!(position, point(px(10.), px(20.)));

        // Requested during a window update, as from a click handler.
        assert!(cx.update(|window, _| window.request_pointer_lock(Default::default())));
        cx.run_until_parked();
        assert!(cx.update(|window, _| window.is_pointer_locked()));
        view.read_with(cx, |view, _| assert_eq!(view.lock_changes, [true]));

        let renders = view.read_with(cx, |view, _| view.renders);
        let event = MouseDeltaEvent {
            delta: point(3., -4.),
            modifiers: Modifiers::shift(),
        };
        cx.simulate_event(event);
        cx.simulate_event(mouse_move(200., 100.));
        cx.update(|window, _| {
            assert_eq!(window.mouse_position(), position);
            assert_eq!(window.modifiers(), Modifiers::shift());
        });
        view.read_with(cx, |view, _| {
            let expected = [
                (DispatchPhase::Capture, event),
                (DispatchPhase::Bubble, event),
            ];
            assert_eq!(*view.window_deltas.borrow(), expected);
            assert_eq!(view.element_deltas, [event]);
            assert_eq!(view.renders, renders, "a delta changed what is hovered");
        });

        cx.simulate_event(escape());
        assert!(!cx.update(|window, _| window.is_pointer_locked()));
        view.read_with(cx, |view, _| {
            assert_eq!(view.lock_changes, [true, false]);
            assert_eq!(view.escapes, 0, "the releasing Escape reached the app");
        });

        cx.update(|window, _| {
            window.release_pointer_lock();
            window.release_pointer_lock();
        });
        cx.simulate_event(escape());
        view.read_with(cx, |view, _| {
            assert_eq!(view.lock_changes, [true, false]);
            assert_eq!(view.escapes, 1);
        });
    }

    #[crate::test]
    fn requesting_again_updates_the_options(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        cx.update(|window, _| {
            assert!(window.request_pointer_lock(Default::default()));
            assert!(window.request_pointer_lock(PointerLockOptions {
                release_on_escape: false,
                confine_bounds: Some(Bounds::new(point(px(300.), px(0.)), size(px(20.), px(20.)),)),
            }));
        });
        cx.simulate_event(escape());
        assert!(cx.update(|window, _| window.is_pointer_locked()));
        view.read_with(cx, |view, _| {
            assert_eq!(view.lock_changes, [true]);
            assert_eq!(view.escapes, 1);
        });
    }

    #[crate::test]
    fn deactivation_releases_and_dropped_observers_stay_silent(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        let changes = Rc::new(RefCell::new(Vec::new()));
        let subscription = cx.update(|window, _| {
            let changes = changes.clone();
            window.observe_pointer_lock_change(move |locked, _, _| {
                changes.borrow_mut().push(locked);
            })
        });
        assert!(cx.update(|window, _| window.request_pointer_lock(Default::default())));
        cx.run_until_parked();
        let handle = cx.update(|window, _| window.window_handle());
        cx.test_window(handle).simulate_active_status_change(false);
        cx.run_until_parked();
        assert!(!cx.update(|window, _| window.is_pointer_locked()));
        assert_eq!(*changes.borrow(), [true, false]);

        drop(subscription);
        assert!(cx.update(|window, _| window.request_pointer_lock(Default::default())));
        cx.run_until_parked();
        assert_eq!(changes.borrow().len(), 2);
        view.read_with(cx, |view, _| {
            assert_eq!(view.lock_changes, [true, false, true]);
        });
    }
}
