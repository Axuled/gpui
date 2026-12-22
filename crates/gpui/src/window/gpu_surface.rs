//! HDR presentation and textures shared with other GPU APIs, as seen by a [`Window`].

use anyhow::{Context as _, Result};
use gpui_util::ResultExt;

use crate::{
    AnyWindowHandle, App, Bounds, ContentMask, Corners, GpuSurfaceDesc, GpuSurfaceFrame,
    GpuSurfaceHandle, HdrDisplayInfo, PaintSurface, PaintSurfaceContent, Pixels, PlatformWindow,
    Subscription, SurfaceSource, Window, WindowColorMode,
};

pub(crate) type HdrDisplayObserver =
    Box<dyn FnMut(HdrDisplayInfo, &mut Window, &mut App) -> bool + 'static>;

/// Forwards the platform window's HDR and device-loss callbacks to the window's observers.
pub(super) fn observe_platform_window(
    handle: AnyWindowHandle,
    platform_window: &dyn PlatformWindow,
    cx: &App,
) {
    platform_window.on_hdr_display_change(Box::new({
        let mut cx = cx.to_async();
        move |info| {
            handle
                .update(&mut cx, |_, window, cx| {
                    window.hdr_display_changed(info, cx)
                })
                .with_context(|| {
                    format!(
                        "handling HDR display change for window {:?}",
                        handle.window_id()
                    )
                })
                .log_err();
        }
    }));
    platform_window.on_gpu_device_lost(Box::new({
        let mut cx = cx.to_async();
        move || {
            handle
                .update(&mut cx, |_, window, cx| window.gpu_device_lost(cx))
                .with_context(|| {
                    format!(
                        "handling GPU device loss for window {:?}",
                        handle.window_id()
                    )
                })
                .log_err();
        }
    }));
}

impl Window {
    /// How the window is actually presented. This is [`WindowColorMode::Sdr`] if HDR was asked
    /// for in [`crate::WindowOptions::color_mode`] but isn't available.
    pub fn color_mode(&self) -> WindowColorMode {
        self.platform_window.color_mode()
    }

    /// The HDR state of the display the window is on, whatever the window's own color mode.
    pub fn hdr_display_info(&self) -> HdrDisplayInfo {
        self.platform_window.hdr_display_info()
    }

    /// The LUID of the adapter that draws this window, laid out like Vulkan's `deviceLUID`.
    /// Textures for [`Self::register_gpu_surface`] have to be created on this adapter.
    ///
    /// The adapter can change when the GPU device is lost.
    pub fn gpu_adapter_luid(&self) -> Option<[u8; 8]> {
        self.platform_window.gpu_adapter_luid()
    }

    /// Opens textures that another GPU API shares with this window, without copying them. Show
    /// them with [`crate::surface`] once a frame was presented to them.
    ///
    /// The surface stays registered until [`Self::unregister_gpu_surface`], the window closes, or
    /// the GPU device is lost (see [`Self::observe_gpu_device_lost`]). Fails where GPU surfaces
    /// aren't supported, which is everywhere but Windows.
    pub fn register_gpu_surface(&self, desc: GpuSurfaceDesc) -> Result<GpuSurfaceHandle> {
        self.platform_window.register_gpu_surface(desc)
    }

    /// Replaces a surface's textures, for example to resize it, and returns its new handle.
    ///
    /// The old handle stops drawing, so render the new one in the same update. It shows nothing
    /// until a frame is presented to it. If this fails, the old handle stays valid.
    pub fn update_gpu_surface(
        &self,
        handle: GpuSurfaceHandle,
        desc: GpuSurfaceDesc,
    ) -> Result<GpuSurfaceHandle> {
        self.platform_window.update_gpu_surface(handle, desc)
    }

    /// Shows a new frame of a registered surface.
    ///
    /// This presents the window again without rendering any views.
    pub fn present_gpu_surface(
        &self,
        handle: GpuSurfaceHandle,
        frame: GpuSurfaceFrame,
    ) -> Result<()> {
        self.platform_window.present_gpu_surface(handle, frame)?;
        self.present_scene_again();
        Ok(())
    }

    /// Releases a registered surface. Does nothing if `handle` is stale.
    pub fn unregister_gpu_surface(&self, handle: GpuSurfaceHandle) {
        self.platform_window.unregister_gpu_surface(handle);
    }

    /// Registers a callback invoked when [`Self::hdr_display_info`] changes, because the window
    /// moved to another display or the display's settings changed.
    pub fn observe_hdr_display_change(
        &self,
        mut callback: impl FnMut(HdrDisplayInfo, &mut Window, &mut App) + 'static,
    ) -> Subscription {
        self.hdr_display_observers
            .insert(Box::new(move |info, window, cx| {
                callback(info, window, cx);
                true
            }))
    }

    /// Registers a callback invoked after the window recovered from losing its GPU device.
    ///
    /// Every registered surface is gone by then. Register them again, on the adapter that
    /// [`Self::gpu_adapter_luid`] now returns.
    pub fn observe_gpu_device_lost(
        &self,
        mut callback: impl FnMut(&mut Window, &mut App) + 'static,
    ) -> Subscription {
        self.gpu_device_lost_observers
            .insert(Box::new(move |window, cx| {
                callback(window, cx);
                true
            }))
    }

    fn hdr_display_changed(&mut self, info: HdrDisplayInfo, cx: &mut App) {
        // The renderer scales colors for the display, so the same scene now looks different.
        self.present_scene_again();
        self.hdr_display_observers
            .clone()
            .retain(|callback| callback(info, self, cx));
    }

    fn gpu_device_lost(&mut self, cx: &mut App) {
        self.gpu_device_lost_observers
            .clone()
            .retain(|callback| callback(self, cx));
    }

    fn present_scene_again(&self) {
        self.needs_present.set(true);
        self.invalidator.wake_platform();
    }

    /// Paint a surface into the scene for the next frame at the current z-index.
    ///
    /// The surface is stretched over `surface_bounds`. Only the part inside `bounds` is visible,
    /// with `corner_radii` applied to that part. macOS and iOS ignore the radii.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_surface(
        &mut self,
        bounds: Bounds<Pixels>,
        surface_bounds: Bounds<Pixels>,
        corner_radii: Corners<Pixels>,
        source: impl Into<SurfaceSource>,
    ) {
        self.invalidator.debug_assert_paint();

        let visible_bounds = bounds.intersect(&surface_bounds);
        if bounds.is_empty() || visible_bounds.is_empty() {
            return;
        }
        let content = match source.into() {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            SurfaceSource::Surface(image_buffer) => PaintSurfaceContent::ImageBuffer(image_buffer),
            SurfaceSource::Gpu(handle) => PaintSurfaceContent::Gpu(handle),
        };

        let visible_bounds = self.xf_device(self.snap_bounds(visible_bounds));
        let surface_bounds = self.xf_device(self.snap_bounds(surface_bounds));
        let corner_radii = corner_radii
            .scale(self.scale_factor() * self.xf_scale())
            .clamp_radii_for_quad_size(visible_bounds.size);
        // The surface's own corners are cropped away, so round the visible part instead.
        let (corner_radii, clip) = if visible_bounds == surface_bounds {
            (corner_radii, None)
        } else {
            let clip =
                (corner_radii != Corners::default()).then_some((visible_bounds, corner_radii));
            (Corners::default(), clip)
        };
        let content_mask = ContentMask {
            bounds: self
                .snapped_content_mask()
                .bounds
                .intersect(&visible_bounds),
        };
        let surface = PaintSurface {
            order: 0,
            bounds: surface_bounds,
            content_mask,
            corner_radii,
            rounded_clip: 0,
            opacity: self.element_opacity(),
            content,
        };
        self.with_rounded_clip(clip, |window| {
            window.rendered_frame.insert_primitive(surface);
        });
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;
    use crate::{
        AppContext, Context, GpuSurfaceFormat, GpuSurfaceSlotDesc, IntoElement, Render,
        RequestFrameOptions, SurfaceAlphaMode, SurfaceColorSpace, TestAppContext, div,
    };

    #[derive(Default)]
    struct CountedView {
        renders: usize,
        changes: Vec<HdrDisplayInfo>,
        device_losses: usize,
        subscriptions: Vec<Subscription>,
    }

    impl Render for CountedView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            div()
        }
    }

    const HDR: HdrDisplayInfo = HdrDisplayInfo {
        is_hdr: true,
        sdr_white_nits: 200.0,
        max_luminance_nits: 1000.0,
    };

    const FRAME: GpuSurfaceFrame = GpuSurfaceFrame {
        slot_index: 0,
        wait_fence_value: 1,
        signal_fence_value: 1,
    };

    fn desc() -> GpuSurfaceDesc {
        GpuSurfaceDesc {
            width: 16,
            height: 16,
            format: GpuSurfaceFormat::B8G8R8A8Unorm,
            color_space: SurfaceColorSpace::Srgb,
            alpha_mode: SurfaceAlphaMode::Opaque,
            slots: vec![GpuSurfaceSlotDesc {
                shared_nt_handle: 0x40,
            }],
            producer_fence_nt_handle: None,
            consumer_fence_nt_handle: None,
        }
    }

    #[crate::test]
    fn surfaces_are_refused_where_they_are_unsupported(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| CountedView::default());
        window
            .update(cx, |_, window, _| {
                assert_eq!(window.color_mode(), WindowColorMode::Sdr);
                assert_eq!(window.hdr_display_info(), HdrDisplayInfo::default());
                assert_eq!(window.gpu_adapter_luid(), None);
                assert!(window.register_gpu_surface(desc()).is_err());
            })
            .unwrap();
    }

    #[crate::test]
    fn presenting_a_surface_redraws_the_window_without_rendering_views(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| CountedView::default());
        let test_window = cx.test_window(window.into());
        test_window.accept_gpu_surfaces();
        let handle = window
            .update(cx, |_, window, _| window.register_gpu_surface(desc()))
            .unwrap()
            .unwrap();
        cx.run_until_parked();
        // Let the frames owed since opening go by.
        while test_window.simulate_scheduled_frame() {}
        let renders = window.update(cx, |view, _, _| view.renders).unwrap();
        let (draws, wakes) = (test_window.draw_count(), test_window.frame_wake_count());

        cx.update_window(window.into(), |_, window, _| {
            window.present_gpu_surface(handle, FRAME).unwrap();
        })
        .unwrap();
        assert_eq!(test_window.presented_gpu_frames(), [(handle, FRAME)]);
        assert!(test_window.frame_wake_count() > wakes);

        test_window.simulate_frame_request(RequestFrameOptions::default());
        assert_eq!(test_window.draw_count(), draws + 1);
        assert_eq!(
            window.read_with(cx, |view, _| view.renders).unwrap(),
            renders
        );
    }

    #[crate::test]
    fn observers_hear_about_hdr_changes_and_device_loss(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| CountedView::default());
        let from_window = Rc::new(RefCell::new(Vec::new()));
        window
            .update(cx, |view, window, cx| {
                let hdr = cx.observe_hdr_display_change(window, |view, info, _, _| {
                    view.changes.push(info);
                });
                let lost = cx.observe_gpu_device_lost(window, |view, _, _| {
                    view.device_losses += 1;
                });
                let hdr_log = from_window.clone();
                let window_hdr = window.observe_hdr_display_change(move |info, window, _| {
                    assert_eq!(window.hdr_display_info(), info);
                    hdr_log.borrow_mut().push("hdr");
                });
                let lost_log = from_window.clone();
                let window_lost = window.observe_gpu_device_lost(move |_, _| {
                    lost_log.borrow_mut().push("lost");
                });
                view.subscriptions = vec![hdr, lost, window_hdr, window_lost];
            })
            .unwrap();

        let test_window = cx.test_window(window.into());
        test_window.simulate_hdr_display_change(HDR);
        test_window.simulate_gpu_device_lost();
        window
            .update(cx, |view, window, _| {
                assert_eq!(view.changes, [HDR]);
                assert_eq!(view.device_losses, 1);
                assert!(
                    window.needs_present.get(),
                    "the new white level isn't shown until the window presents again"
                );
                view.subscriptions.clear();
            })
            .unwrap();
        assert_eq!(*from_window.borrow(), ["hdr", "lost"]);

        test_window.simulate_hdr_display_change(HdrDisplayInfo::default());
        test_window.simulate_gpu_device_lost();
        assert_eq!(from_window.borrow().len(), 2, "dropped observers still ran");
    }
}
