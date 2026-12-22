//! Pointer lock: the cursor is hidden and confined while Raw Input reports relative movement.

use std::cell::Cell;

use gpui_util::ResultExt;
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
    Graphics::Gdi::ClientToScreen,
    UI::{
        Input::{KeyboardAndMouse::*, *},
        WindowsAndMessaging::*,
    },
};

use crate::keyboard::current_modifiers;
use crate::util::HiLoWord;
use crate::window::{WindowsWindowInner, is_shown_and_not_minimized};
use gpui::*;

/// Set in the `lparam` of a `WM_KEYDOWN` that repeats a key already held.
const KEY_REPEAT_FLAG: isize = 1 << 30;

#[derive(Default)]
pub(super) struct PointerLockState {
    pub(super) locked: Cell<bool>,
    pub(super) options: Cell<PointerLockOptions>,
    /// Where the cursor was before the lock, in screen coordinates.
    restore_position: Cell<Option<POINT>>,
    /// The Escape press that released the lock is still held, so its repeats aren't for the app.
    escape_held: Cell<bool>,
    /// GPUI may have seen clicks where the cursor was confined, so it needs the next position even
    /// if that is the last one reported before the lock.
    pub(super) position_is_stale: Cell<bool>,
}

impl WindowsWindowInner {
    pub(super) fn is_pointer_locked(&self) -> bool {
        self.state.pointer_lock.locked.get()
    }

    pub(super) fn request_pointer_lock(&self, options: PointerLockOptions) -> bool {
        let lock = &self.state.pointer_lock;
        if self.is_pointer_locked() {
            lock.options.set(options);
            self.reapply_pointer_lock_clip();
            return true;
        }
        if !self.can_lock_pointer() {
            return false;
        }

        let mut position = POINT::default();
        // SAFETY: `position` is writable for the duration of the call.
        let position = unsafe { GetCursorPos(&mut position) }
            .log_err()
            .map(|()| position);
        let Some(clip) = self.pointer_lock_clip(options) else {
            return false;
        };
        let registered = set_raw_mouse(RAWINPUTDEVICE_FLAGS::default(), self.hwnd);
        if registered.log_err().is_none() {
            return false;
        }
        // SAFETY: `clip` outlives the call.
        if unsafe { ClipCursor(Some(&clip)) }.log_err().is_none() {
            unregister_raw_mouse();
            return false;
        }
        // SAFETY: These calls take no pointers and run on the window's UI thread.
        unsafe {
            SetCursorPos(
                clip.left + (clip.right - clip.left) / 2,
                clip.top + (clip.bottom - clip.top) / 2,
            )
            .log_err();
            SetCursor(None);
        }

        lock.options.set(options);
        lock.restore_position.set(position);
        lock.locked.set(true);
        self.notify_pointer_lock_change(true);
        true
    }

    /// Prepares this window to own the pointer, and returns whether it can.
    fn can_lock_pointer(&self) -> bool {
        if self.destroyed.get() || !is_shown_and_not_minimized(self.hwnd) {
            return false;
        }
        // SAFETY: These calls take no pointers and run on the window's UI thread.
        unsafe {
            if GetForegroundWindow() != self.hwnd {
                return false;
            }
            // With the focus in a child window, Escape would never get here to release the lock.
            if GetFocus() != self.hwnd && SetFocus(Some(self.hwnd)).log_err().is_none() {
                return false;
            }
            // The press that asked for the lock may hold the capture. Its release arrives while the
            // pointer is locked, when releases leave the capture alone.
            if GetCapture() == self.hwnd {
                ReleaseCapture().log_err();
            }
        }
        true
    }

    pub(super) fn release_pointer_lock(&self) {
        let lock = &self.state.pointer_lock;
        // Cleared first: the calls below can send messages that release the lock again.
        if !lock.locked.replace(false) {
            return;
        }
        // SAFETY: Clearing the clip takes no pointers.
        unsafe { ClipCursor(None) }.log_err();
        unregister_raw_mouse();
        lock.position_is_stale.set(true);
        if let Some(position) = lock.restore_position.take() {
            // SAFETY: The position is passed by value.
            unsafe { SetCursorPos(position.x, position.y) }.log_err();
        }
        if let Some(platform) = self.resources.platform.upgrade() {
            platform.restore_cursor_visibility();
            self.apply_cursor(platform.cursor_handle());
        }
        self.notify_pointer_lock_change(false);
    }

    /// Confines the cursor again after the client area moved or changed size.
    pub(super) fn reapply_pointer_lock_clip(&self) {
        if !self.is_pointer_locked() {
            return;
        }
        if let Some(clip) = self.pointer_lock_clip(self.state.pointer_lock.options.get()) {
            // SAFETY: `clip` outlives the call.
            unsafe { ClipCursor(Some(&clip)) }.log_err();
        }
    }

    /// Where to confine the cursor, in screen coordinates.
    fn pointer_lock_clip(&self, options: PointerLockOptions) -> Option<RECT> {
        let client = confine_rect_for_client(
            self.state.client_size.get(),
            self.state.scale_factor.get(),
            options.confine_bounds,
        );
        let mut origin = POINT {
            x: client.left,
            y: client.top,
        };
        // SAFETY: The HWND is live on this thread and `origin` is writable.
        unsafe { ClientToScreen(self.hwnd, &mut origin) }
            .ok()
            .log_err()?;
        Some(RECT {
            left: origin.x,
            top: origin.y,
            right: origin.x + (client.right - client.left),
            bottom: origin.y + (client.bottom - client.top),
        })
    }

    fn notify_pointer_lock_change(&self, locked: bool) {
        let slot = &self.state.callbacks.on_pointer_lock_change;
        if let Some(mut callback) = slot.take() {
            callback(locked);
            // The callback may have registered its replacement.
            slot.set(Some(slot.take().unwrap_or(callback)));
        }
    }

    /// Releases the lock on Escape. Returns whether that uses up the key press, which includes the
    /// repeats of a press that is held on afterwards.
    pub(super) fn pointer_lock_consumes_key(&self, wparam: WPARAM, lparam: LPARAM) -> bool {
        if VIRTUAL_KEY(wparam.loword()) != VK_ESCAPE {
            return false;
        }
        let lock = &self.state.pointer_lock;
        if self.is_pointer_locked() && lock.options.get().release_on_escape {
            lock.escape_held.set(true);
            self.release_pointer_lock();
            return true;
        }
        if lparam.0 & KEY_REPEAT_FLAG == 0 {
            lock.escape_held.set(false);
        }
        lock.escape_held.get()
    }

    pub(super) fn handle_kill_focus_msg(&self) -> Option<isize> {
        self.release_pointer_lock();
        None
    }

    pub(super) fn handle_raw_input_msg(&self, lparam: LPARAM) -> Option<isize> {
        if !self.is_pointer_locked() {
            return None;
        }
        let delta = read_raw_mouse_delta(HRAWINPUT(lparam.0 as _));
        // SAFETY: This forwards the message being handled. DefWindowProcW frees the input data.
        // Input only comes here in the foreground, which `RIM_INPUT` stands for.
        unsafe { DefWindowProcW(self.hwnd, WM_INPUT, WPARAM(RIM_INPUT as usize), lparam) };
        if let Some(delta) = delta
            && let Some(mut func) = self.state.callbacks.input.take()
        {
            func(PlatformInput::MouseDelta(MouseDeltaEvent {
                delta,
                modifiers: current_modifiers(),
            }));
            self.state.callbacks.input.set(Some(func));
        }
        Some(0)
    }
}

fn unregister_raw_mouse() {
    // Windows requires a null target to remove a device.
    set_raw_mouse(RIDEV_REMOVE, HWND::default()).log_err();
}

fn set_raw_mouse(flags: RAWINPUTDEVICE_FLAGS, target: HWND) -> windows::core::Result<()> {
    let device = RAWINPUTDEVICE {
        // The HID usage page "generic desktop" and its usage "mouse".
        usUsagePage: 0x01,
        usUsage: 0x02,
        dwFlags: flags,
        hwndTarget: target,
    };
    // SAFETY: The slice is valid for the call and the size is that of its elements.
    unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) }
}

fn read_raw_mouse_delta(input: HRAWINPUT) -> Option<Point<f32>> {
    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: `raw` is writable for `size` bytes. A stale handle makes the call fail.
    let read = unsafe {
        GetRawInputData(
            input,
            RID_INPUT,
            Some((&raw mut raw).cast()),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if read == 0 || read == u32::MAX {
        return None;
    }
    // SAFETY: Every bit pattern is a valid `RAWMOUSE`, and `raw` was zeroed before the call.
    // `extract_relative_mouse_delta` drops what isn't from a mouse.
    let (flags, x, y) = unsafe {
        let mouse = raw.data.mouse;
        (mouse.usFlags.0, mouse.lLastX, mouse.lLastY)
    };
    extract_relative_mouse_delta(raw.header.dwType, flags, x, y)
}

/// The movement in a raw input packet, if it is relative mouse movement at all. Tablets and
/// remote desktops report absolute positions, and clicks report no movement.
fn extract_relative_mouse_delta(
    dw_type: u32,
    us_flags: u16,
    last_x: i32,
    last_y: i32,
) -> Option<Point<f32>> {
    let is_relative_mouse = dw_type == RIM_TYPEMOUSE.0 && us_flags & MOUSE_MOVE_ABSOLUTE.0 == 0;
    (is_relative_mouse && (last_x != 0 || last_y != 0)).then(|| point(last_x as f32, last_y as f32))
}

/// The client area to confine the cursor to, in physical pixels. It is never empty and, unless
/// the client area is, never leaves it.
fn confine_rect_for_client(
    client_size: Size<DevicePixels>,
    scale_factor: f32,
    confine_bounds: Option<Bounds<Pixels>>,
) -> RECT {
    let width = client_size.width.0.max(1);
    let height = client_size.height.0.max(1);
    let Some(bounds) = confine_bounds else {
        let (x, y) = (width / 2, height / 2);
        return RECT {
            left: x,
            top: y,
            right: x + 1,
            bottom: y + 1,
        };
    };
    let physical = |value: Pixels| (value.as_f32() * scale_factor).round() as i32;
    let left = physical(bounds.left()).clamp(0, width - 1);
    let top = physical(bounds.top()).clamp(0, height - 1);
    RECT {
        left,
        top,
        right: physical(bounds.right()).clamp(left + 1, width),
        bottom: physical(bounds.bottom()).clamp(top + 1, height),
    }
}

#[cfg(test)]
mod tests {
    use super::{confine_rect_for_client, extract_relative_mouse_delta};
    use gpui::{Bounds, DevicePixels, Size, point, px, size};
    use windows::Win32::{
        Foundation::RECT,
        UI::Input::{MOUSE_MOVE_ABSOLUTE, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE},
    };

    const CLIENT: Size<DevicePixels> = Size {
        width: DevicePixels(800),
        height: DevicePixels(600),
    };

    fn confine(scale: f32, x: f32, y: f32, width: f32, height: f32) -> RECT {
        let bounds = Bounds::new(point(px(x), px(y)), size(px(width), px(height)));
        confine_rect_for_client(CLIENT, scale, Some(bounds))
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn without_bounds_the_cursor_stays_on_the_center_pixel() {
        let center = rect(400, 300, 401, 301);
        assert_eq!(confine_rect_for_client(CLIENT, 1., None), center);
        assert_eq!(confine_rect_for_client(CLIENT, 2., None), center);
        let empty = Size::default();
        assert_eq!(confine_rect_for_client(empty, 1., None), rect(0, 0, 1, 1));
    }

    #[test]
    fn bounds_are_scaled_and_kept_inside_the_client_area() {
        assert_eq!(confine(1., 10., 20., 100., 50.), rect(10, 20, 110, 70));
        assert_eq!(confine(1.5, 10., 20., 100., 50.), rect(15, 30, 165, 105));
        assert_eq!(confine(2., -10., 250., 1000., 100.), rect(0, 500, 800, 600));
        // Outside the client area on either side, or without a size.
        assert_eq!(confine(1., 900., 700., 50., 50.), rect(799, 599, 800, 600));
        assert_eq!(confine(1., -90., -70., 50., 50.), rect(0, 0, 1, 1));
        assert_eq!(confine(1., 10., 20., 0., 0.), rect(10, 20, 11, 21));
        assert_eq!(confine(1., 10., 20., -5., -5.), rect(10, 20, 11, 21));
        assert_eq!(
            confine(1., f32::NAN, 0., f32::INFINITY, 10.),
            rect(0, 0, 1, 10)
        );
    }

    #[test]
    fn only_relative_mouse_movement_is_a_delta() {
        let mouse = RIM_TYPEMOUSE.0;
        let delta = |dw_type, flags, x, y| extract_relative_mouse_delta(dw_type, flags, x, y);
        assert_eq!(delta(mouse, 0, 3, -4), Some(point(3., -4.)));
        assert_eq!(delta(mouse, 0, 0, 7), Some(point(0., 7.)));
        assert_eq!(delta(mouse, 0, 0, 0), None);
        assert_eq!(delta(mouse, MOUSE_MOVE_ABSOLUTE.0, 3, -4), None);
        assert_eq!(delta(RIM_TYPEKEYBOARD.0, 0, 3, -4), None);
    }
}
