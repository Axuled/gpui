#[cfg(debug_assertions)]
use crate::BorderStyle;
use crate::{App, Bounds, Edges, Fill, Hsla, Pixels, Style, Window, color::BackgroundTag, quad};

/// Use this struct for interfacing with the 'debug_below' styling from your own elements.
/// If a parent element has this style set on it, then this struct will be set as a global in
/// GPUI.
#[cfg(debug_assertions)]
pub struct DebugBelow;

#[cfg(debug_assertions)]
impl crate::Global for DebugBelow {}

impl Style {
    /// Paints the background of an element styled with this style.
    pub fn paint(
        &self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
        continuation: impl FnOnce(&mut Window, &mut App),
    ) {
        #[cfg(debug_assertions)]
        if self.debug_below {
            cx.set_global(DebugBelow)
        }

        #[cfg(debug_assertions)]
        if self.debug || cx.has_global::<DebugBelow>() {
            window.paint_quad(crate::outline(bounds, crate::red(), BorderStyle::default()));
        }

        let rem_size = window.rem_size();
        let corner_radii = self
            .corner_radii
            .to_pixels(rem_size)
            .clamp_radii_for_quad_size(bounds.size);

        window.paint_drop_shadows(bounds, corner_radii, &self.box_shadow);

        let background_color = self.background.as_ref().and_then(Fill::color);
        if background_color.is_some_and(|color| !color.is_transparent()) {
            let mut border_color = match background_color {
                Some(color) => match color.tag {
                    BackgroundTag::Solid
                    | BackgroundTag::PatternSlash
                    | BackgroundTag::Checkerboard => color.solid,

                    BackgroundTag::LinearGradient | BackgroundTag::RadialGradient => color
                        .colors
                        .first()
                        .map(|stop| stop.color)
                        .unwrap_or_default(),
                },
                None => Hsla::default(),
            };
            border_color.a = 0.;
            window.paint_quad(quad(
                bounds,
                corner_radii,
                background_color.unwrap_or_default(),
                Edges::default(),
                border_color,
                self.border_style,
            ));
        }

        window.paint_inset_shadows(bounds, corner_radii, &self.box_shadow);

        continuation(window, cx);

        if self.is_border_visible() {
            let border_widths = self.border_widths.to_pixels(rem_size);
            let mut background = self.border_color.unwrap_or_default();
            background.a = 0.;
            window.paint_quad(quad(
                bounds,
                corner_radii,
                background,
                border_widths,
                self.border_color.unwrap_or_default(),
                self.border_style,
            ));
        }

        #[cfg(debug_assertions)]
        if self.debug_below {
            cx.remove_global::<DebugBelow>();
        }
    }

    /// Returns the inner padding-box bounds and corner radii (in device pixels) for an
    /// overflow-clipped container with non-zero corner radii, matching `paint_quad`'s snapping
    /// so children never bleed square corners past rounded borders.
    pub(crate) fn rounded_clip(
        &self,
        bounds: Bounds<Pixels>,
        window: &Window,
    ) -> Option<(Bounds<crate::ScaledPixels>, crate::Corners<crate::ScaledPixels>)> {
        use crate::{Corners, Overflow, ScaledPixels, point, px, size};
        if self.overflow.x == Overflow::Visible && self.overflow.y == Overflow::Visible {
            return None;
        }
        let rem_size = window.rem_size();
        let outer_radii = self
            .corner_radii
            .to_pixels(rem_size)
            .clamp_radii_for_quad_size(bounds.size);
        let has_radius = outer_radii.top_left > px(0.)
            || outer_radii.top_right > px(0.)
            || outer_radii.bottom_right > px(0.)
            || outer_radii.bottom_left > px(0.);
        if !has_radius {
            return None;
        }
        let border_widths = if self.is_border_visible() {
            self.border_widths.to_pixels(rem_size)
        } else {
            Edges::default()
        };
        let (snapped_bounds, snapped_borders, scaled_outer) =
            window.snapped_quad_geometry(bounds, border_widths, outer_radii);
        let inner_w = (snapped_bounds.size.width.0
            - snapped_borders.left.0
            - snapped_borders.right.0)
            .max(0.0);
        let inner_h = (snapped_bounds.size.height.0
            - snapped_borders.top.0
            - snapped_borders.bottom.0)
            .max(0.0);
        if inner_w <= 0.0 || inner_h <= 0.0 {
            return None;
        }
        let inner_bounds = Bounds {
            origin: point(
                ScaledPixels(snapped_bounds.origin.x.0 + snapped_borders.left.0),
                ScaledPixels(snapped_bounds.origin.y.0 + snapped_borders.top.0),
            ),
            size: size(ScaledPixels(inner_w), ScaledPixels(inner_h)),
        };
        let inner_radii = Corners {
            top_left: ScaledPixels(
                (scaled_outer.top_left.0 - snapped_borders.left.0.max(snapped_borders.top.0))
                    .max(0.0),
            ),
            top_right: ScaledPixels(
                (scaled_outer.top_right.0 - snapped_borders.right.0.max(snapped_borders.top.0))
                    .max(0.0),
            ),
            bottom_right: ScaledPixels(
                (scaled_outer.bottom_right.0
                    - snapped_borders.right.0.max(snapped_borders.bottom.0))
                .max(0.0),
            ),
            bottom_left: ScaledPixels(
                (scaled_outer.bottom_left.0
                    - snapped_borders.left.0.max(snapped_borders.bottom.0))
                .max(0.0),
            ),
        }
        .clamp_radii_for_quad_size(inner_bounds.size);
        let has_inner_radius = inner_radii.top_left.0 > 0.0
            || inner_radii.top_right.0 > 0.0
            || inner_radii.bottom_right.0 > 0.0
            || inner_radii.bottom_left.0 > 0.0;
        has_inner_radius.then_some((inner_bounds, inner_radii))
    }

    fn is_border_visible(&self) -> bool {
        self.border_color
            .is_some_and(|color| !color.is_transparent())
            && self.border_widths.any(|length| !length.is_zero())
    }
}
