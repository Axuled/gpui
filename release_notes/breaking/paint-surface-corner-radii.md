gpui: `Window::paint_surface` now takes the element's bounds, the surface's
bounds, corner radii and an `impl Into<SurfaceSource>`. Replace
`paint_surface(bounds, image_buffer)` with
`paint_surface(bounds, bounds, Corners::default(), image_buffer)`. The surface
is cropped to the element's bounds, so `ObjectFit::Cover` no longer paints
outside the element. `PaintSurface::image_buffer` moved to
`PaintSurface::content`, a `PaintSurfaceContent`. `WindowParams` and
`WindowOptions` have a new `color_mode` field.
