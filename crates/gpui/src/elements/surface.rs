use crate::{
    App, Bounds, DevicePixels, Element, ElementId, GlobalElementId, GpuSurfaceHandle,
    InspectorElementId, LayoutId, ObjectFit, Pixels, Style, StyleRefinement, Styled, Window, size,
};
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2_core_foundation::CFRetained;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth};
use refineable::Refineable;

/// A source of a surface's content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceSource {
    /// A CoreVideo image buffer
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    Surface(CFRetained<CVPixelBuffer>),
    /// A texture registered with [`Window::register_gpu_surface`]
    Gpu(GpuSurfaceHandle),
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
impl From<CFRetained<CVPixelBuffer>> for SurfaceSource {
    fn from(value: CFRetained<CVPixelBuffer>) -> Self {
        SurfaceSource::Surface(value)
    }
}

impl From<GpuSurfaceHandle> for SurfaceSource {
    fn from(value: GpuSurfaceHandle) -> Self {
        SurfaceSource::Gpu(value)
    }
}

/// A surface element.
pub struct Surface {
    source: SurfaceSource,
    object_fit: ObjectFit,
    style: StyleRefinement,
}

/// Create a new surface element.
pub fn surface(source: impl Into<SurfaceSource>) -> Surface {
    Surface {
        source: source.into(),
        object_fit: ObjectFit::Contain,
        style: Default::default(),
    }
}

impl Surface {
    /// Set the object fit for the image.
    pub fn object_fit(mut self, object_fit: ObjectFit) -> Self {
        self.object_fit = object_fit;
        self
    }
}

impl Element for Surface {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.refine(&self.style);
        let layout_id = window.request_layout(style, [], cx);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        _: &mut App,
    ) {
        let source_size = match &self.source {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            SurfaceSource::Surface(surface) => size(
                CVPixelBufferGetWidth(surface).into(),
                CVPixelBufferGetHeight(surface).into(),
            ),
            SurfaceSource::Gpu(handle) => size(
                DevicePixels::from(handle.width),
                DevicePixels::from(handle.height),
            ),
        };
        let mut style = Style::default();
        style.refine(&self.style);
        window.paint_surface(
            bounds,
            self.object_fit.get_bounds(bounds, source_size),
            style.corner_radii.to_pixels(window.rem_size()),
            self.source.clone(),
        );
    }
}

impl Styled for Surface {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ContentMask, Corners, IntoElement as _, PaintSurface, PaintSurfaceContent,
        ParentElement as _, RoundedClip, ScaledPixels, TestAppContext, div, point, px,
    };

    const HANDLE: GpuSurfaceHandle = GpuSurfaceHandle {
        id: 7,
        width: 200,
        height: 100,
        generation: 3,
    };

    /// Paints `surface` in a 100x100 element at the window's origin.
    fn paint(cx: &mut TestAppContext, surface: Surface) -> (PaintSurface, Vec<RoundedClip>, f32) {
        let window = cx.add_empty_window();
        window.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            div()
                .size_full()
                .opacity(0.5)
                .child(surface.size_full().into_any_element())
                .into_any_element()
        });
        window.update(|window, _| {
            let scene = &window.rendered_frame.scene;
            assert_eq!(scene.surfaces.len(), 1);
            (
                scene.surfaces[0].clone(),
                scene.rounded_clips.clone(),
                window.scale_factor(),
            )
        })
    }

    fn scaled(x: f32, y: f32, width: f32, height: f32, scale: f32) -> Bounds<ScaledPixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height))).scale(scale)
    }

    #[test]
    fn gpu_handles_are_surface_sources() {
        assert_eq!(SurfaceSource::from(HANDLE), SurfaceSource::Gpu(HANDLE));
    }

    #[crate::test]
    fn contained_surface_rounds_its_own_corners(cx: &mut TestAppContext) {
        let (painted, clips, scale) = paint(cx, surface(HANDLE).rounded(px(10.)));

        // A 2:1 surface is letterboxed in the square element.
        let bounds = scaled(0., 25., 100., 50., scale);
        assert_eq!(painted.bounds, bounds);
        assert_eq!(painted.content_mask, ContentMask { bounds });
        assert_eq!(painted.corner_radii, Corners::all(px(10.)).scale(scale));
        assert_eq!(painted.rounded_clip, 0);
        assert!(clips.is_empty());
        assert_eq!(painted.opacity, 0.5);
        assert!(matches!(painted.content, PaintSurfaceContent::Gpu(HANDLE)));
    }

    #[crate::test]
    fn covering_surface_is_cropped_and_rounded_to_its_element(cx: &mut TestAppContext) {
        let covering = surface(HANDLE)
            .object_fit(ObjectFit::Cover)
            .rounded(px(10.));
        let (painted, clips, scale) = paint(cx, covering);

        // The surface keeps its full width so its texture isn't squeezed, but only the element shows.
        assert_eq!(painted.bounds, scaled(-50., 0., 200., 100., scale));
        let element = scaled(0., 0., 100., 100., scale);
        assert_eq!(painted.content_mask, ContentMask { bounds: element });
        assert_eq!(painted.corner_radii, Corners::default());
        assert_eq!(painted.rounded_clip, 1);
        assert_eq!(clips[0].bounds, element);
        assert_eq!(clips[0].corner_radii, Corners::all(px(10.)).scale(scale));
    }

    #[crate::test]
    fn empty_element_paints_no_surface(cx: &mut TestAppContext) {
        let window = cx.add_empty_window();
        window.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            surface(HANDLE).size(px(0.)).into_any_element()
        });
        window.update(|window, _| assert!(window.rendered_frame.scene.surfaces.is_empty()));
    }
}
