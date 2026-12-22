use super::{private_desktop, with_custom_title_bar};
use gpui::{DispatchEventResult, PlatformInput, PointerLockOptions};
use std::{cell::RefCell, rc::Rc};
use windows::Win32::{
    Foundation::{HWND, LPARAM, RECT, WPARAM},
    UI::{
        Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture, VK_ESCAPE},
        WindowsAndMessaging::*,
    },
};

const REPEAT: LPARAM = LPARAM(1 | 1 << 30);
const POSITION: LPARAM = LPARAM(0x0040_0040);

/// Runs `inspect` on a window that is shown on a desktop the user never sees. Such a window can't
/// come to the foreground, so tests mark it as locked themselves.
fn with_window<T: 'static>(
    inspect: impl FnOnce(&crate::window::WindowsWindowInner, HWND, &Log) -> T + 'static,
) -> anyhow::Result<T> {
    let _desktop = private_desktop()?;
    with_custom_title_bar(|_, hwnd, _, platform| {
        // SAFETY: The HWND belongs to this thread and its private desktop.
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNA) };
        let inner = platform.window_for_test(hwnd).unwrap();
        let log = Log::default();
        inner.state.callbacks.input.set(Some(Box::new({
            let inputs = log.inputs.clone();
            move |event| {
                inputs.borrow_mut().push(event);
                DispatchEventResult {
                    propagate: false,
                    default_prevented: false,
                }
            }
        })));
        inner
            .state
            .callbacks
            .on_pointer_lock_change
            .set(Some(Box::new({
                let changes = log.changes.clone();
                move |locked| changes.borrow_mut().push(locked)
            })));
        inspect(&inner, hwnd, &log)
    })
}

#[derive(Default)]
struct Log {
    inputs: Rc<RefCell<Vec<PlatformInput>>>,
    changes: Rc<RefCell<Vec<bool>>>,
}

impl Log {
    fn kinds(&self) -> Vec<&'static str> {
        self.inputs.take().iter().map(|e| e.kind_name()).collect()
    }
}

fn send(hwnd: HWND, message: u32, wparam: usize, lparam: LPARAM) -> isize {
    // SAFETY: The messages target a live HWND on this thread and carry only scalar values.
    unsafe { SendMessageW(hwnd, message, Some(WPARAM(wparam)), Some(lparam)) }.0
}

fn clip_rect() -> RECT {
    let mut clip = RECT::default();
    // SAFETY: `clip` is writable.
    unsafe { GetClipCursor(&mut clip) }.unwrap();
    clip
}

#[test]
fn a_background_window_cannot_lock_the_pointer() -> anyhow::Result<()> {
    with_window(|window, hwnd, log| {
        let clip = clip_rect();
        // SAFETY: These queries take no pointers.
        unsafe {
            assert!(IsWindowVisible(hwnd).as_bool());
            assert_ne!(GetForegroundWindow(), hwnd);
        }
        assert!(!window.request_pointer_lock(PointerLockOptions::default()));
        assert!(!window.is_pointer_locked());

        window.release_pointer_lock();
        window.release_pointer_lock();
        assert_eq!(clip_rect(), clip);
        assert!(log.changes.borrow().is_empty());

        assert_eq!(window.handle_raw_input_msg(LPARAM(0)), None);
        send(hwnd, WM_INPUT, RIM_INPUT as usize, LPARAM(0));
        assert!(log.kinds().is_empty());
    })
}

#[test]
fn a_locked_pointer_reaches_neither_hover_nor_the_frame() -> anyhow::Result<()> {
    with_window(|window, hwnd, log| {
        let hit = |hwnd| {
            let mut frame = RECT::default();
            // SAFETY: The HWND is live and `frame` is writable.
            unsafe { GetWindowRect(hwnd, &mut frame) }.unwrap();
            // The top left corner of the window resizes it.
            let corner = (frame.left as u16 as u32) | (frame.top as u16 as u32) << 16;
            send(hwnd, WM_NCHITTEST, 0, LPARAM(corner as i32 as isize))
        };
        send(hwnd, WM_MOUSEMOVE, 0, POSITION);
        assert_eq!(log.kinds(), ["mouse_move"]);
        assert_ne!(hit(hwnd), HTCLIENT as isize);

        window.state.pointer_lock.locked.set(true);
        assert_eq!(hit(hwnd), HTCLIENT as isize);
        send(hwnd, WM_MOUSEMOVE, 0, LPARAM(0x0050_0050));
        assert!(log.kinds().is_empty());
        assert_eq!(
            send(
                hwnd,
                WM_SETCURSOR,
                hwnd.0 as usize,
                LPARAM(HTCLIENT as isize)
            ),
            1
        );
        // SAFETY: Setting no cursor takes no pointers and returns the previous one.
        assert!(unsafe { SetCursor(None) }.is_invalid());

        // A click arrives without touching the capture, whoever holds it.
        send(hwnd, WM_LBUTTONDOWN, 1, POSITION);
        // SAFETY: Both calls act on this thread's capture.
        unsafe {
            assert!(GetCapture().is_invalid());
            SetCapture(hwnd);
        }
        send(hwnd, WM_LBUTTONUP, 0, POSITION);
        // SAFETY: As above.
        unsafe {
            assert_eq!(GetCapture(), hwnd);
            ReleaseCapture().unwrap();
        }
        assert_eq!(log.kinds(), ["mouse_down", "mouse_up"]);

        // Clicks moved GPUI's pointer, so the position it had before the lock is news again, once.
        window.release_pointer_lock();
        send(hwnd, WM_MOUSEMOVE, 0, POSITION);
        send(hwnd, WM_MOUSEMOVE, 0, POSITION);
        assert_eq!(log.kinds(), ["mouse_move"]);
    })
}

#[test]
fn escape_releases_the_pointer_without_reaching_the_app() -> anyhow::Result<()> {
    with_window(|window, _, log| {
        let escape = WPARAM(VK_ESCAPE.0.into());
        let press = LPARAM(1);
        let lock = &window.state.pointer_lock;

        lock.locked.set(true);
        assert_eq!(window.handle_keydown_msg(escape, press), Some(0));
        assert!(!window.is_pointer_locked());
        assert_eq!(window.handle_keydown_msg(escape, REPEAT), Some(0));
        assert!(log.kinds().is_empty());
        assert_eq!(*log.changes.borrow(), [false]);

        window.handle_keydown_msg(escape, press);
        window.handle_keydown_msg(escape, REPEAT);
        assert_eq!(log.kinds(), ["key_down", "key_down"]);

        lock.options.set(PointerLockOptions {
            release_on_escape: false,
            confine_bounds: None,
        });
        lock.locked.set(true);
        window.handle_keydown_msg(escape, press);
        assert!(window.is_pointer_locked());
        assert_eq!(log.kinds(), ["key_down"]);
        window.release_pointer_lock();
    })
}

#[test]
fn losing_the_window_releases_the_pointer() -> anyhow::Result<()> {
    with_window(|window, hwnd, log| {
        let clip = clip_rect();
        for (message, wparam) in [
            (WM_ACTIVATE, WA_INACTIVE as usize),
            (WM_KILLFOCUS, 0),
            (WM_ENTERSIZEMOVE, 0),
            (WM_ENTERMENULOOP, 0),
            (WM_SIZE, SIZE_MINIMIZED as usize),
            (WM_CLOSE, 0),
        ] {
            window
                .state
                .callbacks
                .should_close
                .set(Some(Box::new(|| false)));
            window.state.pointer_lock.locked.set(true);
            send(hwnd, message, wparam, LPARAM(0));
            assert!(!window.is_pointer_locked(), "message {message:#x}");
            assert_eq!(log.changes.take(), [false], "message {message:#x}");
        }
        send(hwnd, WM_EXITSIZEMOVE, 0, LPARAM(0));

        window.state.pointer_lock.locked.set(true);
        // SAFETY: The HWND belongs to this thread.
        unsafe { DestroyWindow(hwnd) }.unwrap();
        assert!(!window.is_pointer_locked());
        assert_eq!(log.changes.take(), [false]);
        assert!(!window.request_pointer_lock(PointerLockOptions::default()));
        assert_eq!(clip_rect(), clip);
    })
}
