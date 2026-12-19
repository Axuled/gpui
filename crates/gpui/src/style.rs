use std::{
    hash::{Hash, Hasher},
    iter, mem,
    ops::Range,
};

use crate::{
    AbsoluteLength, Background, BorderStyle, Bounds, ContentMask, Corners, CornersRefinement,
    CursorStyle, DefiniteLength, DevicePixels, Edges, EdgesRefinement, Font, FontFallbacks,
    FontFeatures, FontStyle, FontWeight, GridLocation, Hsla, Length, Pixels, Point,
    PointRefinement, Rgba, SharedString, Size, SizeRefinement, StrikethroughStyle, TextAlign,
    TextRun, UnderlineStyle, black, phi, point, px, rems, size,
};
use gpui_util::{canonical_float_bits, collections::FxHashSet};
use refineable::Refineable;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How to fit the image into the bounds of the element.
pub enum ObjectFit {
    /// The image will be stretched to fill the bounds of the element.
    Fill,
    /// The image will be scaled to fit within the bounds of the element.
    Contain,
    /// The image will be scaled to cover the bounds of the element.
    Cover,
    /// The image will be scaled down to fit within the bounds of the element.
    ScaleDown,
    /// The image will maintain its original size.
    None,
}

impl ObjectFit {
    /// Get the bounds of the image within the given bounds.
    pub fn get_bounds(
        &self,
        bounds: Bounds<Pixels>,
        image_size: Size<DevicePixels>,
    ) -> Bounds<Pixels> {
        let image_size = image_size.map(|dimension| Pixels::from(u32::from(dimension)));
        let image_ratio = image_size.width / image_size.height;
        let bounds_ratio = bounds.size.width / bounds.size.height;

        match self {
            ObjectFit::Fill => bounds,
            ObjectFit::Contain => {
                let new_size = if bounds_ratio > image_ratio {
                    size(
                        image_size.width * (bounds.size.height / image_size.height),
                        bounds.size.height,
                    )
                } else {
                    size(
                        bounds.size.width,
                        image_size.height * (bounds.size.width / image_size.width),
                    )
                };

                Bounds {
                    origin: point(
                        bounds.origin.x + (bounds.size.width - new_size.width) / 2.0,
                        bounds.origin.y + (bounds.size.height - new_size.height) / 2.0,
                    ),
                    size: new_size,
                }
            }
            ObjectFit::ScaleDown => {
                // Check if the image is larger than the bounds in either dimension.
                if image_size.width > bounds.size.width || image_size.height > bounds.size.height {
                    // If the image is larger, use the same logic as Contain to scale it down.
                    let new_size = if bounds_ratio > image_ratio {
                        size(
                            image_size.width * (bounds.size.height / image_size.height),
                            bounds.size.height,
                        )
                    } else {
                        size(
                            bounds.size.width,
                            image_size.height * (bounds.size.width / image_size.width),
                        )
                    };

                    Bounds {
                        origin: point(
                            bounds.origin.x + (bounds.size.width - new_size.width) / 2.0,
                            bounds.origin.y + (bounds.size.height - new_size.height) / 2.0,
                        ),
                        size: new_size,
                    }
                } else {
                    // If the image is smaller than or equal to the container, display it at its original size,
                    // centered within the container.
                    let original_size = size(image_size.width, image_size.height);
                    Bounds {
                        origin: point(
                            bounds.origin.x + (bounds.size.width - original_size.width) / 2.0,
                            bounds.origin.y + (bounds.size.height - original_size.height) / 2.0,
                        ),
                        size: original_size,
                    }
                }
            }
            ObjectFit::Cover => {
                let new_size = if bounds_ratio > image_ratio {
                    size(
                        bounds.size.width,
                        image_size.height * (bounds.size.width / image_size.width),
                    )
                } else {
                    size(
                        image_size.width * (bounds.size.height / image_size.height),
                        bounds.size.height,
                    )
                };

                Bounds {
                    origin: point(
                        bounds.origin.x + (bounds.size.width - new_size.width) / 2.0,
                        bounds.origin.y + (bounds.size.height - new_size.height) / 2.0,
                    ),
                    size: new_size,
                }
            }
            ObjectFit::None => Bounds {
                origin: bounds.origin,
                size: image_size,
            },
        }
    }
}

/// The minimum size of a column or row in a grid layout
#[derive(
    Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Default, JsonSchema, Serialize, Deserialize,
)]
pub enum GridTemplateMinSize {
    /// The column or row size may be 0
    #[default]
    Zero,
    /// The column or row size can be determined by the min content
    MinContent,
    /// The column or row size can be determined by the max content
    MaxContent,
}

/// A simplified representation of the grid-template-* value
#[derive(
    Copy,
    Clone,
    Refineable,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Debug,
    Default,
    JsonSchema,
    Serialize,
    Deserialize,
)]
pub struct GridTemplate {
    /// How this template directive should be repeated
    pub repeat: u16,
    /// The minimum size in the repeat(<>, minmax(_, 1fr)) equation
    pub min_size: GridTemplateMinSize,
}

/// One CSS Grid track (`22px`, `1fr`, `minmax(0px, 1fr)`, `auto`, `min-content`, `max-content`).
#[derive(Copy, Clone, PartialEq, Debug, JsonSchema, Serialize, Deserialize)]
pub struct GridTrack {
    /// Minimum track breadth.
    pub min: TrackBreadth,
    /// Maximum track breadth (`Fr` takes a share of free space).
    pub max: TrackBreadth,
}

/// One bound of a CSS Grid track ([`GridTrack`]).
#[derive(Copy, Clone, PartialEq, Debug, JsonSchema, Serialize, Deserialize)]
pub enum TrackBreadth {
    /// Fixed length or percentage (`relative(0.5)` = 50%).
    Length(DefiniteLength),
    /// Flexible share of free space (`fr`). As a minimum, behaves as `Auto`.
    Fr(f32),
    /// Sized by the track's items (`auto`).
    Auto,
    /// Minimum content size (`min-content`).
    MinContent,
    /// Maximum content size (`max-content`).
    MaxContent,
}

/// CSS `fr` flexible grid track share unit.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct Fr(pub f32);

/// Constructs a flexible grid track share (`fr(1.0)` = CSS `1fr`).
pub fn fr(share: f32) -> Fr {
    Fr(share)
}

/// Constructs a `minmax(min, max)` CSS Grid track.
pub fn minmax(min: impl Into<TrackBreadth>, max: impl Into<TrackBreadth>) -> GridTrack {
    GridTrack {
        min: min.into(),
        max: max.into(),
    }
}

impl GridTrack {
    /// CSS `auto` track.
    pub fn auto() -> Self {
        Self {
            min: TrackBreadth::Auto,
            max: TrackBreadth::Auto,
        }
    }

    /// CSS `min-content` track.
    pub fn min_content() -> Self {
        Self {
            min: TrackBreadth::MinContent,
            max: TrackBreadth::MinContent,
        }
    }

    /// CSS `max-content` track.
    pub fn max_content() -> Self {
        Self {
            min: TrackBreadth::MaxContent,
            max: TrackBreadth::MaxContent,
        }
    }
}

impl From<Fr> for TrackBreadth {
    fn from(share: Fr) -> Self {
        TrackBreadth::Fr(share.0)
    }
}

impl From<DefiniteLength> for TrackBreadth {
    fn from(length: DefiniteLength) -> Self {
        TrackBreadth::Length(length)
    }
}

impl From<AbsoluteLength> for TrackBreadth {
    fn from(length: AbsoluteLength) -> Self {
        TrackBreadth::Length(length.into())
    }
}

impl From<Pixels> for TrackBreadth {
    fn from(length: Pixels) -> Self {
        TrackBreadth::Length(length.into())
    }
}

impl From<Length> for TrackBreadth {
    fn from(length: Length) -> Self {
        match length {
            Length::Definite(length) => TrackBreadth::Length(length),
            Length::Auto => TrackBreadth::Auto,
        }
    }
}

impl From<TrackBreadth> for GridTrack {
    fn from(breadth: TrackBreadth) -> Self {
        match breadth {
            TrackBreadth::Fr(_) => GridTrack {
                min: TrackBreadth::Auto,
                max: breadth,
            },
            _ => GridTrack {
                min: breadth,
                max: breadth,
            },
        }
    }
}

impl From<Fr> for GridTrack {
    fn from(share: Fr) -> Self {
        TrackBreadth::from(share).into()
    }
}

impl From<DefiniteLength> for GridTrack {
    fn from(length: DefiniteLength) -> Self {
        TrackBreadth::from(length).into()
    }
}

impl From<AbsoluteLength> for GridTrack {
    fn from(length: AbsoluteLength) -> Self {
        TrackBreadth::from(length).into()
    }
}

impl From<Pixels> for GridTrack {
    fn from(length: Pixels) -> Self {
        TrackBreadth::from(length).into()
    }
}

impl From<Length> for GridTrack {
    fn from(length: Length) -> Self {
        TrackBreadth::from(length).into()
    }
}

/// The CSS styling that can be applied to an element via the `Styled` trait
#[derive(Clone, Refineable, Debug)]
#[refineable(Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Style {
    /// What layout strategy should be used?
    pub display: Display,

    /// Should the element be painted on screen?
    pub visibility: Visibility,

    // Overflow properties
    /// How children overflowing their container should affect layout
    #[refineable]
    pub overflow: Point<Overflow>,
    /// How much space (in points) should be reserved for the scrollbars of `Overflow::Scroll` and `Overflow::Auto` nodes.
    pub scrollbar_width: AbsoluteLength,
    /// Whether both x and y axis should be scrollable at the same time.
    pub allow_concurrent_scroll: bool,
    /// Whether scrolling should be restricted to the input gesture's axis.
    ///
    /// Pixel-based scroll gestures are locked to their initially dominant axis. The lock may be
    /// released when the gesture changes direction strongly. Touch phases delimit gestures when
    /// available, with a timeout fallback for platforms that only emit moved events.
    ///
    /// This also prevents input from being remapped to another axis. For example, horizontal input
    /// will not scroll a container that only has vertical overflow enabled. Mouse wheel platforms
    /// typically report ordinary wheel input on the Y axis and Shift-modified input on the X axis.
    ///
    /// ## Motivation
    ///
    /// On the web when scrolling with the mouse wheel, scrolling up and down will always scroll the Y axis, even when
    /// the mouse is over a horizontally-scrollable element.
    ///
    /// The only way to scroll horizontally is to hold down `Shift` while scrolling, which then changes the scroll axis
    /// to the X axis.
    ///
    /// Currently, GPUI operates differently from the web in that it will scroll an element in either the X or Y axis
    /// when scrolling with just the mouse wheel. This causes problems when scrolling in a vertical list that contains
    /// horizontally-scrollable elements, as when you get to the horizontally-scrollable elements the scroll will be
    /// hijacked.
    ///
    /// Ideally we would match the web's behavior and not have a need for this, but right now we're adding this opt-in
    /// style property to limit the potential blast radius.
    pub restrict_scroll_to_axis: bool,

    // Position properties
    /// What should the `position` value of this struct use as a base offset?
    pub position: Position,
    /// How should the position of this element be tweaked relative to the layout defined?
    #[refineable]
    pub inset: Edges<Length>,

    // Size properties
    /// Sets the initial size of the item
    #[refineable]
    pub size: Size<Length>,
    /// Controls the minimum size of the item
    #[refineable]
    pub min_size: Size<Length>,
    /// Controls the maximum size of the item
    #[refineable]
    pub max_size: Size<Length>,
    /// Sets the preferred aspect ratio for the item. The ratio is calculated as width divided by height.
    pub aspect_ratio: Option<f32>,

    // Spacing Properties
    /// How large should the margin be on each side?
    #[refineable]
    pub margin: Edges<Length>,
    /// How large should the padding be on each side?
    #[refineable]
    pub padding: Edges<DefiniteLength>,
    /// How large should the border be on each side?
    #[refineable]
    pub border_widths: Edges<AbsoluteLength>,

    // Alignment properties
    /// How this node's children aligned in the cross/block axis?
    pub align_items: Option<AlignItems>,
    /// How this node should be aligned in the cross/block axis. Falls back to the parents [`AlignItems`] if not set
    pub align_self: Option<AlignSelf>,
    /// How should content contained within this item be aligned in the cross/block axis
    pub align_content: Option<AlignContent>,
    /// How should contained within this item be aligned in the main/inline axis
    pub justify_content: Option<JustifyContent>,
    /// How large should the gaps between items in a flex container be?
    #[refineable]
    pub gap: Size<DefiniteLength>,

    // Flexbox properties
    /// Which direction does the main axis flow in?
    pub flex_direction: FlexDirection,
    /// Should elements wrap, or stay in a single line?
    pub flex_wrap: FlexWrap,
    /// Sets the initial main axis size of the item
    pub flex_basis: Length,
    /// The relative rate at which this item grows when it is expanding to fill space, 0.0 is the default value, and this value must be positive.
    pub flex_grow: f32,
    /// The relative rate at which this item shrinks when it is contracting to fit into space, 1.0 is the default value, and this value must be positive.
    pub flex_shrink: f32,

    /// The fill color of this element
    pub background: Option<Fill>,

    /// The border color of this element
    pub border_color: Option<Hsla>,

    /// The border style of this element
    pub border_style: BorderStyle,

    /// The radius of the corners of this element
    #[refineable]
    pub corner_radii: Corners<AbsoluteLength>,

    /// Box shadow of the element
    pub box_shadow: Vec<BoxShadow>,

    /// The text style of this element
    #[refineable]
    pub text: TextStyleRefinement,

    /// The mouse cursor style shown when the mouse pointer is over an element.
    pub mouse_cursor: Option<CursorStyle>,

    /// The opacity of this element
    pub opacity: Option<f32>,

    /// The grid columns of this element
    /// Roughly equivalent to the Tailwind `grid-cols-<number>`
    pub grid_cols: Option<GridTemplate>,

    /// Explicit CSS `grid-template-columns` track list (overrides `grid_cols` when set).
    pub grid_col_tracks: Option<Vec<GridTrack>>,

    /// The row span of this element
    /// Equivalent to the Tailwind `grid-rows-<number>`
    pub grid_rows: Option<GridTemplate>,

    /// Explicit CSS `grid-template-rows` track list (overrides `grid_rows` when set).
    pub grid_row_tracks: Option<Vec<GridTrack>>,

    /// Implicit CSS `grid-auto-rows` track list.
    pub grid_auto_rows: Option<Vec<GridTrack>>,

    /// Implicit CSS `grid-auto-columns` track list.
    pub grid_auto_cols: Option<Vec<GridTrack>>,

    /// Default inline-axis alignment for grid items (`justify-items`).
    pub justify_items: Option<JustifyItems>,

    /// Inline-axis self-alignment for a grid item (`justify-self`).
    pub justify_self: Option<JustifySelf>,

    /// The grid location of this element
    pub grid_location: Option<GridLocation>,

    /// Whether to draw a red debugging outline around this element
    #[cfg(debug_assertions)]
    pub debug: bool,

    /// Whether to draw a red debugging outline around this element and all of its conforming children
    #[cfg(debug_assertions)]
    pub debug_below: bool,
}

impl StyleRefinement {
    /// The grid location of this element
    pub fn grid_location_mut(&mut self) -> &mut GridLocation {
        self.grid_location.get_or_insert_default()
    }
}

/// The value of the visibility property, similar to the CSS property `visibility`
#[derive(Default, Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum Visibility {
    /// The element should be drawn as normal.
    #[default]
    Visible,
    /// The element should not be drawn, but should still take up space in the layout.
    Hidden,
}

/// The possible values of the box-shadow property
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BoxShadow {
    /// What color should the shadow have?
    pub color: Hsla,
    /// How should it be offset from its element?
    pub offset: Point<Pixels>,
    /// How much should the shadow be blurred?
    pub blur_radius: Pixels,
    /// How much should the shadow spread?
    pub spread_radius: Pixels,
    /// Whether this is an inset shadow (drawn inside the element's bounds).
    pub inset: bool,
}

impl BoxShadow {
    /// Creates a new [`BoxShadow`] with the given offset and color, matching the order
    /// of the CSS `box-shadow` property. Use the builder methods to set blur radius,
    /// spread radius, and inset.
    pub fn new(offset_x: Pixels, offset_y: Pixels, color: Hsla) -> Self {
        Self {
            color,
            offset: point(offset_x, offset_y),
            blur_radius: px(0.),
            spread_radius: px(0.),
            inset: false,
        }
    }

    /// Sets the shadow blur radius.
    pub fn blur_radius(mut self, blur_radius: Pixels) -> Self {
        self.blur_radius = blur_radius;
        self
    }

    /// Sets the shadow spread radius.
    pub fn spread_radius(mut self, spread_radius: Pixels) -> Self {
        self.spread_radius = spread_radius;
        self
    }

    /// Marks the shadow as inset (drawn inside the element's bounds).
    pub fn inset(mut self) -> Self {
        self.inset = true;
        self
    }
}

/// How to handle whitespace in text
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum WhiteSpace {
    /// Normal line wrapping when text overflows the width of the element
    #[default]
    Normal,
    /// No line wrapping, text will overflow the width of the element
    Nowrap,
}

/// How to truncate text that overflows the width of the element
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum TextOverflow {
    /// Truncate the text at the end when it doesn't fit, and represent this truncation by
    /// displaying the provided string (e.g., "very long te…").
    Truncate(SharedString),
    /// Truncate the text at the start when it doesn't fit, and represent this truncation by
    /// displaying the provided string at the beginning (e.g., "…ong text here").
    /// Typically more adequate for file paths where the end is more important than the beginning.
    TruncateStart(SharedString),
    /// Truncate the text in the middle when it doesn't fit, preserving both the start and end
    /// of the string (e.g., "long fi…name.rs"). Useful for filenames where both the prefix
    /// and the extension are important context.
    TruncateMiddle(SharedString),
}

/// Controls which ends of a text block are trimmed to font metrics, per CSS `text-box-trim`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum TextBoxTrim {
    /// Do not trim either edge (default CSS behavior).
    #[default]
    None,

    /// Trim above the first formatted line.
    TrimStart,

    /// Trim below the last formatted line.
    TrimEnd,

    /// Trim above the first line and below the last line.
    TrimBoth,
}

/// The over-edge metric targeted when trimming the start of a text block, per CSS `text-box-edge`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum TextBoxEdgeOver {
    /// Use the default text-over metric.
    #[default]
    Auto,

    /// Trim to the font's text-over (ascent) edge.
    Text,

    /// Trim to the font's cap-height edge.
    Cap,

    /// Trim to the font's x-height edge.
    Ex,
}

/// The under-edge metric targeted when trimming the end of a text block, per CSS `text-box-edge`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum TextBoxEdgeUnder {
    /// Use the default text-under metric.
    #[default]
    Auto,

    /// Trim to the font's text-under (descent) edge.
    Text,

    /// Trim to the alphabetic baseline.
    Alphabetic,
}

/// The over and under font metrics targeted by [`TextBoxTrim`], per CSS `text-box-edge`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct TextBoxEdge {
    /// Metric trimmed from the top of the first line.
    pub over: TextBoxEdgeOver,

    /// Metric trimmed from the bottom of the last line.
    pub under: TextBoxEdgeUnder,
}

impl TextBoxEdge {
    /// Default automatic text edges (`auto`).
    pub const AUTO: Self = Self {
        over: TextBoxEdgeOver::Auto,
        under: TextBoxEdgeUnder::Auto,
    };

    /// Trim over-edge to cap height and under-edge to alphabetic baseline (`cap alphabetic`).
    pub const CAP_ALPHABETIC: Self = Self {
        over: TextBoxEdgeOver::Cap,
        under: TextBoxEdgeUnder::Alphabetic,
    };

    /// Trim over-edge to x-height and under-edge to alphabetic baseline (`ex alphabetic`).
    pub const EX_ALPHABETIC: Self = Self {
        over: TextBoxEdgeOver::Ex,
        under: TextBoxEdgeUnder::Alphabetic,
    };

    /// Trim both edges to the font's text ascent and descent (`text`).
    pub const TEXT: Self = Self {
        over: TextBoxEdgeOver::Text,
        under: TextBoxEdgeUnder::Text,
    };
}

/// The properties that can be used to style text in GPUI
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    /// The color of the text
    pub color: Hsla,

    /// The font family to use
    pub font_family: SharedString,

    /// The font features to use
    pub font_features: FontFeatures,

    /// The fallback fonts to use
    pub font_fallbacks: Option<FontFallbacks>,

    /// The font size to use, in pixels or rems.
    pub font_size: AbsoluteLength,

    /// Line height in pixels, rems, or a multiplier of each element's font size.
    pub line_height: DefiniteLength,

    /// When true, resolve CSS `line-height: normal` from the active font's device-pixel metrics.
    pub line_height_normal: bool,

    /// The font weight, e.g. bold
    pub font_weight: FontWeight,

    /// The font style, e.g. italic
    pub font_style: FontStyle,

    /// The background color of the text
    pub background_color: Option<Hsla>,

    /// The underline style of the text
    pub underline: Option<UnderlineStyle>,

    /// The strikethrough style of the text
    pub strikethrough: Option<StrikethroughStyle>,

    /// How to handle whitespace in the text
    pub white_space: WhiteSpace,

    /// The text should be truncated if it overflows the width of the element
    pub text_overflow: Option<TextOverflow>,

    /// How the text should be aligned within the element
    pub text_align: TextAlign,

    /// The number of lines to display before truncating the text
    pub line_clamp: Option<usize>,

    /// Extra horizontal space inserted after each grapheme cluster (CSS `letter-spacing`).
    pub letter_spacing: Pixels,

    /// CSS `text-box-trim` controlling whether half-leading/metrics are trimmed off text edges.
    pub text_box_trim: TextBoxTrim,

    /// CSS `text-box-edge` selecting the font metrics targeted by `text_box_trim`.
    pub text_box_edge: TextBoxEdge,
}

/// A refinement that can be applied to a [`TextStyle`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TextStyleRefinement {
    /// The color of the text
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<Hsla>,

    /// The font family to use
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_family: Option<SharedString>,

    /// The font features to use
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_features: Option<FontFeatures>,

    /// The fallback fonts to use
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_fallbacks: Option<FontFallbacks>,

    /// The font size to use, in pixels or rems.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_size: Option<AbsoluteLength>,

    /// The line height to use, in pixels or fractions
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_height: Option<DefiniteLength>,

    /// CSS `line-height: normal` override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_height_normal: Option<bool>,

    /// The font weight, e.g. bold
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_weight: Option<FontWeight>,

    /// The font style, e.g. italic
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_style: Option<FontStyle>,

    /// The background color of the text
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_color: Option<Hsla>,

    /// The underline style of the text
    #[serde(skip_serializing_if = "Option::is_none")]
    pub underline: Option<UnderlineStyle>,

    /// The strikethrough style of the text
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strikethrough: Option<StrikethroughStyle>,

    /// How to handle whitespace in the text
    #[serde(skip_serializing_if = "Option::is_none")]
    pub white_space: Option<WhiteSpace>,

    /// The text should be truncated if it overflows the width of the element
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_overflow: Option<TextOverflow>,

    /// How the text should be aligned within the element
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_align: Option<TextAlign>,

    /// The number of lines to display before truncating the text
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_clamp: Option<usize>,

    /// Extra horizontal space inserted after each grapheme cluster (CSS `letter-spacing`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub letter_spacing: Option<Pixels>,

    /// CSS `text-box-trim` override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_box_trim: Option<TextBoxTrim>,

    /// CSS `text-box-edge` override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_box_edge: Option<TextBoxEdge>,
}

impl TextStyleRefinement {
    /// Returns `true` if any field is `Some`.
    pub fn is_some(&self) -> bool {
        !::refineable::IsEmpty::is_empty(self)
    }
}

impl ::refineable::IsEmpty for TextStyleRefinement {
    fn is_empty(&self) -> bool {
        self.color.is_none()
            && self.font_family.is_none()
            && self.font_features.is_none()
            && self.font_fallbacks.is_none()
            && self.font_size.is_none()
            && self.line_height.is_none()
            && self.line_height_normal.is_none()
            && self.font_weight.is_none()
            && self.font_style.is_none()
            && self.background_color.is_none()
            && self.underline.is_none()
            && self.strikethrough.is_none()
            && self.white_space.is_none()
            && self.text_overflow.is_none()
            && self.text_align.is_none()
            && self.line_clamp.is_none()
            && self.letter_spacing.is_none()
            && self.text_box_trim.is_none()
            && self.text_box_edge.is_none()
    }
}

impl Refineable for TextStyle {
    type Refinement = TextStyleRefinement;

    fn refine(&mut self, refinement: &Self::Refinement) {
        if let Some(color) = refinement.color {
            self.color = color;
        }
        if let Some(font_family) = &refinement.font_family {
            self.font_family = font_family.clone();
        }
        if let Some(font_features) = &refinement.font_features {
            self.font_features = font_features.clone();
        }
        if let Some(font_fallbacks) = &refinement.font_fallbacks {
            self.font_fallbacks = Some(font_fallbacks.clone());
        }
        if let Some(font_size) = refinement.font_size {
            self.font_size = font_size;
        }
        // Grove: CSS `line-height: normal` and explicit `line-height` override each other.
        if refinement.line_height_normal == Some(true) {
            self.line_height_normal = true;
        } else if let Some(line_height) = refinement.line_height {
            self.line_height = line_height;
            self.line_height_normal = false;
        } else if let Some(normal) = refinement.line_height_normal {
            self.line_height_normal = normal;
        }
        if let Some(font_weight) = refinement.font_weight {
            self.font_weight = font_weight;
        }
        if let Some(font_style) = refinement.font_style {
            self.font_style = font_style;
        }
        if let Some(background_color) = refinement.background_color {
            self.background_color = Some(background_color);
        }
        if let Some(underline) = refinement.underline {
            self.underline = Some(underline);
        }
        if let Some(strikethrough) = refinement.strikethrough {
            self.strikethrough = Some(strikethrough);
        }
        if let Some(white_space) = refinement.white_space {
            self.white_space = white_space;
        }
        if let Some(text_overflow) = &refinement.text_overflow {
            self.text_overflow = Some(text_overflow.clone());
        }
        if let Some(text_align) = refinement.text_align {
            self.text_align = text_align;
        }
        if let Some(line_clamp) = refinement.line_clamp {
            self.line_clamp = Some(line_clamp);
        }
        if let Some(letter_spacing) = refinement.letter_spacing {
            self.letter_spacing = letter_spacing;
        }
        if let Some(text_box_trim) = refinement.text_box_trim {
            self.text_box_trim = text_box_trim;
        }
        if let Some(text_box_edge) = refinement.text_box_edge {
            self.text_box_edge = text_box_edge;
        }
    }

    fn refined(mut self, refinement: Self::Refinement) -> Self {
        self.refine(&refinement);
        self
    }

    fn is_superset_of(&self, refinement: &Self::Refinement) -> bool {
        refinement.color.is_none_or(|v| self.color == v)
            && refinement
                .font_family
                .as_ref()
                .is_none_or(|v| self.font_family == *v)
            && refinement
                .font_features
                .as_ref()
                .is_none_or(|v| self.font_features == *v)
            && refinement
                .font_fallbacks
                .as_ref()
                .is_none_or(|v| self.font_fallbacks.as_ref() == Some(v))
            && refinement.font_size.is_none_or(|v| self.font_size == v)
            && refinement.line_height.is_none_or(|v| self.line_height == v)
            && refinement
                .line_height_normal
                .is_none_or(|v| self.line_height_normal == v)
            && refinement.font_weight.is_none_or(|v| self.font_weight == v)
            && refinement.font_style.is_none_or(|v| self.font_style == v)
            && refinement
                .background_color
                .is_none_or(|v| self.background_color == Some(v))
            && refinement
                .underline
                .is_none_or(|v| self.underline == Some(v))
            && refinement
                .strikethrough
                .is_none_or(|v| self.strikethrough == Some(v))
            && refinement.white_space.is_none_or(|v| self.white_space == v)
            && refinement
                .text_overflow
                .as_ref()
                .is_none_or(|v| self.text_overflow.as_ref() == Some(v))
            && refinement.text_align.is_none_or(|v| self.text_align == v)
            && refinement
                .line_clamp
                .is_none_or(|v| self.line_clamp == Some(v))
            && refinement
                .letter_spacing
                .is_none_or(|v| self.letter_spacing == v)
            && refinement
                .text_box_trim
                .is_none_or(|v| self.text_box_trim == v)
            && refinement
                .text_box_edge
                .is_none_or(|v| self.text_box_edge == v)
    }

    fn subtract(&self, refinement: &Self::Refinement) -> Self::Refinement {
        TextStyleRefinement {
            color: (refinement.color != Some(self.color)).then_some(self.color),
            font_family: (refinement.font_family.as_ref() != Some(&self.font_family))
                .then(|| self.font_family.clone()),
            font_features: (refinement.font_features.as_ref() != Some(&self.font_features))
                .then(|| self.font_features.clone()),
            font_fallbacks: (refinement.font_fallbacks != self.font_fallbacks)
                .then(|| self.font_fallbacks.clone())
                .flatten(),
            font_size: (refinement.font_size != Some(self.font_size)).then_some(self.font_size),
            line_height: (!self.line_height_normal
                && refinement.line_height != Some(self.line_height))
            .then_some(self.line_height),
            line_height_normal: (refinement.line_height_normal != Some(self.line_height_normal))
                .then_some(self.line_height_normal),
            font_weight: (refinement.font_weight != Some(self.font_weight))
                .then_some(self.font_weight),
            font_style: (refinement.font_style != Some(self.font_style)).then_some(self.font_style),
            background_color: (refinement.background_color != self.background_color)
                .then_some(self.background_color)
                .flatten(),
            underline: (refinement.underline != self.underline)
                .then_some(self.underline)
                .flatten(),
            strikethrough: (refinement.strikethrough != self.strikethrough)
                .then_some(self.strikethrough)
                .flatten(),
            white_space: (refinement.white_space != Some(self.white_space))
                .then_some(self.white_space),
            text_overflow: (refinement.text_overflow != self.text_overflow)
                .then(|| self.text_overflow.clone())
                .flatten(),
            text_align: (refinement.text_align != Some(self.text_align)).then_some(self.text_align),
            line_clamp: (refinement.line_clamp != self.line_clamp)
                .then_some(self.line_clamp)
                .flatten(),
            letter_spacing: (refinement.letter_spacing != Some(self.letter_spacing))
                .then_some(self.letter_spacing),
            text_box_trim: (refinement.text_box_trim != Some(self.text_box_trim))
                .then_some(self.text_box_trim),
            text_box_edge: (refinement.text_box_edge != Some(self.text_box_edge))
                .then_some(self.text_box_edge),
        }
    }
}

impl Refineable for TextStyleRefinement {
    type Refinement = TextStyleRefinement;

    fn refine(&mut self, refinement: &Self::Refinement) {
        if let Some(color) = refinement.color {
            self.color = Some(color);
        }
        if let Some(font_family) = &refinement.font_family {
            self.font_family = Some(font_family.clone());
        }
        if let Some(font_features) = &refinement.font_features {
            self.font_features = Some(font_features.clone());
        }
        if let Some(font_fallbacks) = &refinement.font_fallbacks {
            self.font_fallbacks = Some(font_fallbacks.clone());
        }
        if let Some(font_size) = refinement.font_size {
            self.font_size = Some(font_size);
        }
        // Grove: CSS `line-height: normal` clears an explicit `line-height`, and vice versa.
        if refinement.line_height_normal == Some(true) {
            self.line_height_normal = Some(true);
            self.line_height = None;
        } else if let Some(line_height) = refinement.line_height {
            self.line_height = Some(line_height);
            self.line_height_normal = Some(false);
        } else if let Some(normal) = refinement.line_height_normal {
            self.line_height_normal = Some(normal);
        }
        if let Some(font_weight) = refinement.font_weight {
            self.font_weight = Some(font_weight);
        }
        if let Some(font_style) = refinement.font_style {
            self.font_style = Some(font_style);
        }
        if let Some(background_color) = refinement.background_color {
            self.background_color = Some(background_color);
        }
        if let Some(underline) = refinement.underline {
            self.underline = Some(underline);
        }
        if let Some(strikethrough) = refinement.strikethrough {
            self.strikethrough = Some(strikethrough);
        }
        if let Some(white_space) = refinement.white_space {
            self.white_space = Some(white_space);
        }
        if let Some(text_overflow) = &refinement.text_overflow {
            self.text_overflow = Some(text_overflow.clone());
        }
        if let Some(text_align) = refinement.text_align {
            self.text_align = Some(text_align);
        }
        if let Some(line_clamp) = refinement.line_clamp {
            self.line_clamp = Some(line_clamp);
        }
        if let Some(letter_spacing) = refinement.letter_spacing {
            self.letter_spacing = Some(letter_spacing);
        }
        if let Some(text_box_trim) = refinement.text_box_trim {
            self.text_box_trim = Some(text_box_trim);
        }
        if let Some(text_box_edge) = refinement.text_box_edge {
            self.text_box_edge = Some(text_box_edge);
        }
    }

    fn refined(mut self, refinement: Self::Refinement) -> Self {
        self.refine(&refinement);
        self
    }

    fn is_superset_of(&self, refinement: &Self::Refinement) -> bool {
        refinement.color.is_none_or(|v| self.color == Some(v))
            && refinement
                .font_family
                .as_ref()
                .is_none_or(|v| self.font_family.as_ref() == Some(v))
            && refinement
                .font_features
                .as_ref()
                .is_none_or(|v| self.font_features.as_ref() == Some(v))
            && refinement
                .font_fallbacks
                .as_ref()
                .is_none_or(|v| self.font_fallbacks.as_ref() == Some(v))
            && refinement
                .font_size
                .is_none_or(|v| self.font_size == Some(v))
            && refinement
                .line_height
                .is_none_or(|v| self.line_height == Some(v))
            && refinement
                .line_height_normal
                .is_none_or(|v| self.line_height_normal == Some(v))
            && refinement
                .font_weight
                .is_none_or(|v| self.font_weight == Some(v))
            && refinement
                .font_style
                .is_none_or(|v| self.font_style == Some(v))
            && refinement
                .background_color
                .is_none_or(|v| self.background_color == Some(v))
            && refinement
                .underline
                .is_none_or(|v| self.underline == Some(v))
            && refinement
                .strikethrough
                .is_none_or(|v| self.strikethrough == Some(v))
            && refinement
                .white_space
                .is_none_or(|v| self.white_space == Some(v))
            && refinement
                .text_overflow
                .as_ref()
                .is_none_or(|v| self.text_overflow.as_ref() == Some(v))
            && refinement
                .text_align
                .is_none_or(|v| self.text_align == Some(v))
            && refinement
                .line_clamp
                .is_none_or(|v| self.line_clamp == Some(v))
            && refinement
                .letter_spacing
                .is_none_or(|v| self.letter_spacing == Some(v))
            && refinement
                .text_box_trim
                .is_none_or(|v| self.text_box_trim == Some(v))
            && refinement
                .text_box_edge
                .is_none_or(|v| self.text_box_edge == Some(v))
    }

    fn subtract(&self, refinement: &Self::Refinement) -> Self::Refinement {
        TextStyleRefinement {
            color: (refinement.color != self.color)
                .then_some(self.color)
                .flatten(),
            font_family: (refinement.font_family != self.font_family)
                .then(|| self.font_family.clone())
                .flatten(),
            font_features: (refinement.font_features != self.font_features)
                .then(|| self.font_features.clone())
                .flatten(),
            font_fallbacks: (refinement.font_fallbacks != self.font_fallbacks)
                .then(|| self.font_fallbacks.clone())
                .flatten(),
            font_size: (refinement.font_size != self.font_size)
                .then_some(self.font_size)
                .flatten(),
            line_height: (refinement.line_height != self.line_height)
                .then_some(self.line_height)
                .flatten(),
            line_height_normal: (refinement.line_height_normal != self.line_height_normal)
                .then_some(self.line_height_normal)
                .flatten(),
            font_weight: (refinement.font_weight != self.font_weight)
                .then_some(self.font_weight)
                .flatten(),
            font_style: (refinement.font_style != self.font_style)
                .then_some(self.font_style)
                .flatten(),
            background_color: (refinement.background_color != self.background_color)
                .then_some(self.background_color)
                .flatten(),
            underline: (refinement.underline != self.underline)
                .then_some(self.underline)
                .flatten(),
            strikethrough: (refinement.strikethrough != self.strikethrough)
                .then_some(self.strikethrough)
                .flatten(),
            white_space: (refinement.white_space != self.white_space)
                .then_some(self.white_space)
                .flatten(),
            text_overflow: (refinement.text_overflow != self.text_overflow)
                .then(|| self.text_overflow.clone())
                .flatten(),
            text_align: (refinement.text_align != self.text_align)
                .then_some(self.text_align)
                .flatten(),
            line_clamp: (refinement.line_clamp != self.line_clamp)
                .then_some(self.line_clamp)
                .flatten(),
            letter_spacing: (refinement.letter_spacing != self.letter_spacing)
                .then_some(self.letter_spacing)
                .flatten(),
            text_box_trim: (refinement.text_box_trim != self.text_box_trim)
                .then_some(self.text_box_trim)
                .flatten(),
            text_box_edge: (refinement.text_box_edge != self.text_box_edge)
                .then_some(self.text_box_edge)
                .flatten(),
        }
    }
}

impl From<TextStyleRefinement> for TextStyle {
    fn from(value: TextStyleRefinement) -> Self {
        let mut style = TextStyle::default();
        style.refine(&value);
        style
    }
}

impl Default for TextStyle {
    fn default() -> Self {
        TextStyle {
            color: black(),
            // todo(linux) make this configurable or choose better default
            font_family: ".SystemUIFont".into(),
            font_features: FontFeatures::default(),
            font_fallbacks: None,
            font_size: rems(1.).into(),
            line_height: phi(),
            line_height_normal: false,
            font_weight: FontWeight::default(),
            font_style: FontStyle::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
            white_space: WhiteSpace::Normal,
            text_overflow: None,
            text_align: TextAlign::default(),
            line_clamp: None,
            letter_spacing: Pixels::ZERO,
            text_box_trim: TextBoxTrim::None,
            text_box_edge: TextBoxEdge::AUTO,
        }
    }
}

impl TextStyle {
    /// Create a new text style with the given highlighting applied.
    pub fn highlight(mut self, style: impl Into<HighlightStyle>) -> Self {
        let style = style.into();
        if let Some(weight) = style.font_weight {
            self.font_weight = weight;
        }
        if let Some(style) = style.font_style {
            self.font_style = style;
        }

        if let Some(color) = style.color {
            self.color = self.color.blend(color);
        }

        if let Some(factor) = style.fade_out {
            self.color.fade_out(factor);
        }

        if let Some(background_color) = style.background_color {
            self.background_color = Some(background_color);
        }

        if let Some(underline) = style.underline {
            self.underline = Some(underline);
        }

        if let Some(strikethrough) = style.strikethrough {
            self.strikethrough = Some(strikethrough);
        }

        if let Some(letter_spacing) = style.letter_spacing {
            self.letter_spacing = letter_spacing;
        }

        self
    }

    /// Get the font configured for this text style.
    pub fn font(&self) -> Font {
        Font {
            family: self.font_family.clone(),
            features: self.font_features.clone(),
            fallbacks: self.font_fallbacks.clone(),
            weight: self.font_weight,
            style: self.font_style,
        }
    }

    /// Returns the rounded line height in pixels.
    pub fn line_height_in_pixels(&self, rem_size: Pixels) -> Pixels {
        self.line_height.to_pixels(self.font_size, rem_size).round()
    }

    /// Convert this text style into a [`TextRun`], for the given length of the text.
    pub fn to_run(&self, len: usize) -> TextRun {
        TextRun {
            len,
            font: Font {
                family: self.font_family.clone(),
                features: self.font_features.clone(),
                fallbacks: self.font_fallbacks.clone(),
                weight: self.font_weight,
                style: self.font_style,
            },
            color: self.color,
            background_color: self.background_color,
            underline: self.underline,
            strikethrough: self.strikethrough,
            letter_spacing: self.letter_spacing,
            keep_whole: false,
        }
    }
}

/// A highlight style to apply, similar to a `TextStyle` except
/// for a single font, uniformly sized and spaced text.
#[derive(Copy, Clone, Debug, Default)]
pub struct HighlightStyle {
    /// The color of the text
    pub color: Option<Hsla>,

    /// The font weight, e.g. bold
    pub font_weight: Option<FontWeight>,

    /// The font style, e.g. italic
    pub font_style: Option<FontStyle>,

    /// The background color of the text
    pub background_color: Option<Hsla>,

    /// The underline style of the text
    pub underline: Option<UnderlineStyle>,

    /// The underline style of the text
    pub strikethrough: Option<StrikethroughStyle>,

    /// Similar to the CSS `opacity` property, this will cause the text to be less vibrant.
    pub fade_out: Option<f32>,

    /// Extra horizontal space inserted after each grapheme cluster (CSS `letter-spacing`).
    pub letter_spacing: Option<Pixels>,
}

impl HighlightStyle {
    fn key(&self) -> impl Eq + Hash {
        let Self {
            color,
            font_weight,
            font_style,
            background_color,
            underline,
            strikethrough,
            fade_out,
            letter_spacing,
        } = self;
        (
            color,
            font_weight,
            font_style,
            background_color,
            underline,
            strikethrough,
            fade_out.map(canonical_float_bits),
            letter_spacing,
        )
    }
}

impl PartialEq for HighlightStyle {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for HighlightStyle {}

impl Hash for HighlightStyle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl Style {
    /// Returns true if the style is visible and the background is opaque.
    pub fn has_opaque_background(&self) -> bool {
        self.background
            .as_ref()
            .is_some_and(|fill| fill.color().is_some_and(|color| !color.is_transparent()))
    }

    /// Get the text style in this element style.
    pub fn text_style(&self) -> Option<&TextStyleRefinement> {
        if self.text.is_some() {
            Some(&self.text)
        } else {
            None
        }
    }

    /// Get the content mask for this element style, based on the given bounds.
    /// If the element does not hide its overflow, this will return `None`.
    pub fn overflow_mask(
        &self,
        bounds: Bounds<Pixels>,
        rem_size: Pixels,
    ) -> Option<ContentMask<Pixels>> {
        match self.overflow {
            Point {
                x: Overflow::Visible,
                y: Overflow::Visible,
            } => None,
            _ => {
                let mut min = bounds.origin;
                let mut max = bounds.bottom_right();

                if self
                    .border_color
                    .is_some_and(|color| !color.is_transparent())
                {
                    min.x += self.border_widths.left.to_pixels(rem_size);
                    max.x -= self.border_widths.right.to_pixels(rem_size);
                    min.y += self.border_widths.top.to_pixels(rem_size);
                    max.y -= self.border_widths.bottom.to_pixels(rem_size);
                }

                let bounds = match (
                    self.overflow.x == Overflow::Visible,
                    self.overflow.y == Overflow::Visible,
                ) {
                    // x and y both visible
                    (true, true) => return None,
                    // x visible, y hidden
                    (true, false) => Bounds::from_corners(
                        point(min.x, bounds.origin.y),
                        point(max.x, bounds.bottom_right().y),
                    ),
                    // x hidden, y visible
                    (false, true) => Bounds::from_corners(
                        point(bounds.origin.x, min.y),
                        point(bounds.bottom_right().x, max.y),
                    ),
                    // both hidden
                    (false, false) => Bounds::from_corners(min, max),
                };

                Some(ContentMask { bounds })
            }
        }
    }
}

impl Default for Style {
    fn default() -> Self {
        Style {
            display: Display::Block,
            visibility: Visibility::Visible,
            overflow: Point {
                x: Overflow::Visible,
                y: Overflow::Visible,
            },
            allow_concurrent_scroll: false,
            restrict_scroll_to_axis: false,
            scrollbar_width: AbsoluteLength::default(),
            position: Position::Relative,
            inset: Edges::auto(),
            margin: Edges::<Length>::zero(),
            padding: Edges::<DefiniteLength>::zero(),
            border_widths: Edges::<AbsoluteLength>::zero(),
            size: Size::auto(),
            min_size: Size::auto(),
            max_size: Size::auto(),
            aspect_ratio: None,
            gap: Size::default(),
            // Alignment
            align_items: None,
            align_self: None,
            align_content: None,
            justify_content: None,
            // Flexbox
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::NoWrap,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: Length::Auto,
            background: None,
            border_color: None,
            border_style: BorderStyle::default(),
            corner_radii: Corners::default(),
            box_shadow: Default::default(),
            text: TextStyleRefinement::default(),
            mouse_cursor: None,
            opacity: None,
            grid_rows: None,
            grid_row_tracks: None,
            grid_cols: None,
            grid_col_tracks: None,
            grid_auto_rows: None,
            grid_auto_cols: None,
            justify_items: None,
            justify_self: None,
            grid_location: None,

            #[cfg(debug_assertions)]
            debug: false,
            #[cfg(debug_assertions)]
            debug_below: false,
        }
    }
}

/// The kinds of fill that can be applied to a shape.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum Fill {
    /// A solid color fill.
    Color(Background),
}

impl Fill {
    /// Unwrap this fill into a solid color, if it is one.
    ///
    /// If the fill is not a solid color, this method returns `None`.
    pub fn color(&self) -> Option<Background> {
        match self {
            Fill::Color(color) => Some(*color),
        }
    }
}

impl Default for Fill {
    fn default() -> Self {
        Self::Color(Background::default())
    }
}

impl From<Hsla> for Fill {
    fn from(color: Hsla) -> Self {
        Self::Color(color.into())
    }
}

impl From<Rgba> for Fill {
    fn from(color: Rgba) -> Self {
        Self::Color(color.into())
    }
}

impl From<Background> for Fill {
    fn from(background: Background) -> Self {
        Self::Color(background)
    }
}

impl From<TextStyle> for HighlightStyle {
    fn from(other: TextStyle) -> Self {
        Self::from(&other)
    }
}

impl From<&TextStyle> for HighlightStyle {
    fn from(other: &TextStyle) -> Self {
        Self {
            color: Some(other.color),
            font_weight: Some(other.font_weight),
            font_style: Some(other.font_style),
            background_color: other.background_color,
            underline: other.underline,
            strikethrough: other.strikethrough,
            fade_out: None,
            letter_spacing: Some(other.letter_spacing),
        }
    }
}

impl HighlightStyle {
    /// Create a highlight style with just a color
    pub fn color(color: Hsla) -> Self {
        Self {
            color: Some(color),
            ..Default::default()
        }
    }
    /// Blend this highlight style with another.
    /// Non-continuous properties, like font_weight and font_style, are overwritten.
    #[must_use]
    pub fn highlight(self, other: HighlightStyle) -> Self {
        Self {
            color: other
                .color
                .map(|other_color| {
                    if let Some(color) = self.color {
                        color.blend(other_color)
                    } else {
                        other_color
                    }
                })
                .or(self.color),
            font_weight: other.font_weight.or(self.font_weight),
            font_style: other.font_style.or(self.font_style),
            background_color: other.background_color.or(self.background_color),
            underline: other.underline.or(self.underline),
            strikethrough: other.strikethrough.or(self.strikethrough),
            fade_out: other
                .fade_out
                .map(|source_fade| {
                    self.fade_out
                        .map(|dest_fade| (dest_fade * (1. + source_fade)).clamp(0., 1.))
                        .unwrap_or(source_fade)
                })
                .or(self.fade_out),
            letter_spacing: other.letter_spacing.or(self.letter_spacing),
        }
    }
}

impl From<Hsla> for HighlightStyle {
    fn from(color: Hsla) -> Self {
        Self {
            color: Some(color),
            ..Default::default()
        }
    }
}

impl From<FontWeight> for HighlightStyle {
    fn from(font_weight: FontWeight) -> Self {
        Self {
            font_weight: Some(font_weight),
            ..Default::default()
        }
    }
}

impl From<FontStyle> for HighlightStyle {
    fn from(font_style: FontStyle) -> Self {
        Self {
            font_style: Some(font_style),
            ..Default::default()
        }
    }
}

impl From<Rgba> for HighlightStyle {
    fn from(color: Rgba) -> Self {
        Self {
            color: Some(color.into()),
            ..Default::default()
        }
    }
}

/// Combine and merge the highlights and ranges in the two iterators.
pub fn combine_highlights(
    a: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    b: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
) -> impl Iterator<Item = (Range<usize>, HighlightStyle)> {
    let mut endpoints = Vec::new();
    let mut highlights = Vec::new();
    for (range, highlight) in a.into_iter().chain(b) {
        if !range.is_empty() {
            let highlight_id = highlights.len();
            endpoints.push((range.start, highlight_id, true));
            endpoints.push((range.end, highlight_id, false));
            highlights.push(highlight);
        }
    }
    endpoints.sort_unstable_by_key(|(position, _, _)| *position);
    let mut endpoints = endpoints.into_iter().peekable();

    let mut active_styles = FxHashSet::default();
    let mut ix = 0;
    iter::from_fn(move || {
        while let Some((endpoint_ix, highlight_id, is_start)) = endpoints.peek() {
            let prev_index = mem::replace(&mut ix, *endpoint_ix);
            if ix > prev_index && !active_styles.is_empty() {
                let current_style = active_styles
                    .iter()
                    .fold(HighlightStyle::default(), |acc, highlight_id| {
                        acc.highlight(highlights[*highlight_id])
                    });
                return Some((prev_index..ix, current_style));
            }

            if *is_start {
                active_styles.insert(*highlight_id);
            } else {
                active_styles.remove(highlight_id);
            }
            endpoints.next();
        }
        None
    })
}

/// Used to control how child nodes are aligned.
/// For Flexbox it controls alignment in the cross axis
/// For Grid it controls alignment in the block axis
///
/// [MDN](https://developer.mozilla.org/en-US/docs/Web/CSS/align-items)
#[derive(Copy, Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
// Copy of taffy::style type of the same name, to derive JsonSchema.
pub enum AlignItems {
    /// Items are packed toward the start of the axis
    Start,
    /// Items are packed toward the end of the axis
    End,
    /// Items are packed towards the flex-relative start of the axis.
    ///
    /// For flex containers with flex_direction RowReverse or ColumnReverse this is equivalent
    /// to End. In all other cases it is equivalent to Start.
    FlexStart,
    /// Items are packed towards the flex-relative end of the axis.
    ///
    /// For flex containers with flex_direction RowReverse or ColumnReverse this is equivalent
    /// to Start. In all other cases it is equivalent to End.
    FlexEnd,
    /// Items are packed along the center of the cross axis
    Center,
    /// Items are aligned such as their baselines align
    Baseline,
    /// Stretch to fill the container
    Stretch,
}
/// Used to control how child nodes are aligned.
/// Does not apply to Flexbox, and will be ignored if specified on a flex container
/// For Grid it controls alignment in the inline axis
///
/// [MDN](https://developer.mozilla.org/en-US/docs/Web/CSS/justify-items)
pub type JustifyItems = AlignItems;
/// Used to control how the specified nodes is aligned.
/// Overrides the parent Node's `AlignItems` property.
/// For Flexbox it controls alignment in the cross axis
/// For Grid it controls alignment in the block axis
///
/// [MDN](https://developer.mozilla.org/en-US/docs/Web/CSS/align-self)
pub type AlignSelf = AlignItems;
/// Used to control how the specified nodes is aligned.
/// Overrides the parent Node's `JustifyItems` property.
/// Does not apply to Flexbox, and will be ignored if specified on a flex child
/// For Grid it controls alignment in the inline axis
///
/// [MDN](https://developer.mozilla.org/en-US/docs/Web/CSS/justify-self)
pub type JustifySelf = AlignItems;

/// Sets the distribution of space between and around content items
/// For Flexbox it controls alignment in the cross axis
/// For Grid it controls alignment in the block axis
///
/// [MDN](https://developer.mozilla.org/en-US/docs/Web/CSS/align-content)
#[derive(Copy, Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
// Copy of taffy::style type of the same name, to derive JsonSchema.
pub enum AlignContent {
    /// Items are packed toward the start of the axis
    Start,
    /// Items are packed toward the end of the axis
    End,
    /// Items are packed towards the flex-relative start of the axis.
    ///
    /// For flex containers with flex_direction RowReverse or ColumnReverse this is equivalent
    /// to End. In all other cases it is equivalent to Start.
    FlexStart,
    /// Items are packed towards the flex-relative end of the axis.
    ///
    /// For flex containers with flex_direction RowReverse or ColumnReverse this is equivalent
    /// to Start. In all other cases it is equivalent to End.
    FlexEnd,
    /// Items are centered around the middle of the axis
    Center,
    /// Items are stretched to fill the container
    Stretch,
    /// The first and last items are aligned flush with the edges of the container (no gap)
    /// The gap between items is distributed evenly.
    SpaceBetween,
    /// The gap between the first and last items is exactly THE SAME as the gap between items.
    /// The gaps are distributed evenly
    SpaceEvenly,
    /// The gap between the first and last items is exactly HALF the gap between items.
    /// The gaps are distributed evenly in proportion to these ratios.
    SpaceAround,
}

/// Sets the distribution of space between and around content items
/// For Flexbox it controls alignment in the main axis
/// For Grid it controls alignment in the inline axis
///
/// [MDN](https://developer.mozilla.org/en-US/docs/Web/CSS/justify-content)
pub type JustifyContent = AlignContent;

/// Sets the layout used for the children of this node
///
/// The default values depends on on which feature flags are enabled. The order of precedence is: Flex, Grid, Block, None.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
// Copy of taffy::style type of the same name, to derive JsonSchema.
pub enum Display {
    /// The children will follow the block layout algorithm
    Block,
    /// The children will follow the flexbox layout algorithm
    #[default]
    Flex,
    /// The children will follow the CSS Grid layout algorithm
    Grid,
    /// The children will not be laid out, and will follow absolute positioning
    None,
}

/// Controls whether flex items are forced onto one line or can wrap onto multiple lines.
///
/// Defaults to [`FlexWrap::NoWrap`]
///
/// [Specification](https://www.w3.org/TR/css-flexbox-1/#flex-wrap-property)
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
// Copy of taffy::style type of the same name, to derive JsonSchema.
pub enum FlexWrap {
    /// Items will not wrap and stay on a single line
    #[default]
    NoWrap,
    /// Items will wrap according to this item's [`FlexDirection`]
    Wrap,
    /// Items will wrap in the opposite direction to this item's [`FlexDirection`]
    WrapReverse,
}

/// The direction of the flexbox layout main axis.
///
/// There are always two perpendicular layout axes: main (or primary) and cross (or secondary).
/// Adding items will cause them to be positioned adjacent to each other along the main axis.
/// By varying this value throughout your tree, you can create complex axis-aligned layouts.
///
/// Items are always aligned relative to the cross axis, and justified relative to the main axis.
///
/// The default behavior is [`FlexDirection::Row`].
///
/// [Specification](https://www.w3.org/TR/css-flexbox-1/#flex-direction-property)
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
// Copy of taffy::style type of the same name, to derive JsonSchema.
pub enum FlexDirection {
    /// Defines +x as the main axis
    ///
    /// Items will be added from left to right in a row.
    #[default]
    Row,
    /// Defines +y as the main axis
    ///
    /// Items will be added from top to bottom in a column.
    Column,
    /// Defines -x as the main axis
    ///
    /// Items will be added from right to left in a row.
    RowReverse,
    /// Defines -y as the main axis
    ///
    /// Items will be added from bottom to top in a column.
    ColumnReverse,
}

/// How children overflowing their container should affect layout
///
/// In CSS the primary effect of this property is to control whether contents of a parent container that overflow that container should
/// be displayed anyway, be clipped, or trigger the container to become a scroll container. However it also has secondary effects on layout,
/// the main ones being:
///
///   - The automatic minimum size Flexbox/CSS Grid items with non-`Visible` overflow is `0` rather than being content based
///   - `Overflow::Scroll` nodes have space in the layout reserved for a scrollbar (width controlled by the `scrollbar_width` property)
///
/// In Taffy, we only implement the layout related secondary effects as we are not concerned with drawing/painting. The amount of space reserved for
/// a scrollbar is controlled by the `scrollbar_width` property. If this is `0` then `Scroll` behaves identically to `Hidden`.
///
/// <https://developer.mozilla.org/en-US/docs/Web/CSS/overflow>
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
// Copy of taffy::style type of the same name, to derive JsonSchema.
pub enum Overflow {
    /// The automatic minimum size of this node as a flexbox/grid item should be based on the size of its content.
    /// Content that overflows this node *should* contribute to the scroll region of its parent.
    #[default]
    Visible,
    /// The automatic minimum size of this node as a flexbox/grid item should be based on the size of its content.
    /// Content that overflows this node should *not* contribute to the scroll region of its parent.
    Clip,
    /// The automatic minimum size of this node as a flexbox/grid item should be `0`.
    /// Content that overflows this node should *not* contribute to the scroll region of its parent.
    Hidden,
    /// The automatic minimum size of this node as a flexbox/grid item should be `0`. Additionally, space should be reserved
    /// for a scrollbar. The amount of space reserved is controlled by the `scrollbar_width` property.
    /// Content that overflows this node should *not* contribute to the scroll region of its parent.
    Scroll,
}

/// The positioning strategy for this item.
///
/// This controls both how the origin is determined for the [`Style::position`] field,
/// and whether or not the item will be controlled by flexbox's layout algorithm.
///
/// WARNING: this enum follows the behavior of [CSS's `position` property](https://developer.mozilla.org/en-US/docs/Web/CSS/position),
/// which can be unintuitive.
///
/// [`Position::Relative`] is the default value, in contrast to the default behavior in CSS.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
// Copy of taffy::style type of the same name, to derive JsonSchema.
pub enum Position {
    /// The offset is computed relative to the final position given by the layout algorithm.
    /// Offsets do not affect the position of any other items; they are effectively a correction factor applied at the end.
    #[default]
    Relative,
    /// The offset is computed relative to this item's closest positioned ancestor, if any.
    /// Otherwise, it is placed relative to the origin.
    /// No space is created for the item in the page layout, and its size will not be altered.
    ///
    /// WARNING: to opt-out of layouting entirely, you must use [`Display::None`] instead on your [`Style`] object.
    Absolute,
}

impl From<AlignItems> for taffy::style::AlignItems {
    fn from(value: AlignItems) -> Self {
        match value {
            AlignItems::Start => Self::START,
            AlignItems::End => Self::END,
            AlignItems::FlexStart => Self::FLEX_START,
            AlignItems::FlexEnd => Self::FLEX_END,
            AlignItems::Center => Self::CENTER,
            AlignItems::Baseline => Self::BASELINE,
            AlignItems::Stretch => Self::STRETCH,
        }
    }
}

impl From<AlignContent> for taffy::style::AlignContent {
    fn from(value: AlignContent) -> Self {
        match value {
            AlignContent::Start => Self::START,
            AlignContent::End => Self::END,
            AlignContent::FlexStart => Self::FLEX_START,
            AlignContent::FlexEnd => Self::FLEX_END,
            AlignContent::Center => Self::CENTER,
            AlignContent::Stretch => Self::STRETCH,
            AlignContent::SpaceBetween => Self::SPACE_BETWEEN,
            AlignContent::SpaceEvenly => Self::SPACE_EVENLY,
            AlignContent::SpaceAround => Self::SPACE_AROUND,
        }
    }
}

impl From<Display> for taffy::style::Display {
    fn from(value: Display) -> Self {
        match value {
            Display::Block => Self::Block,
            Display::Flex => Self::Flex,
            Display::Grid => Self::Grid,
            Display::None => Self::None,
        }
    }
}

impl From<FlexWrap> for taffy::style::FlexWrap {
    fn from(value: FlexWrap) -> Self {
        match value {
            FlexWrap::NoWrap => Self::NoWrap,
            FlexWrap::Wrap => Self::Wrap,
            FlexWrap::WrapReverse => Self::WrapReverse,
        }
    }
}

impl From<FlexDirection> for taffy::style::FlexDirection {
    fn from(value: FlexDirection) -> Self {
        match value {
            FlexDirection::Row => Self::Row,
            FlexDirection::Column => Self::Column,
            FlexDirection::RowReverse => Self::RowReverse,
            FlexDirection::ColumnReverse => Self::ColumnReverse,
        }
    }
}

impl From<Overflow> for taffy::style::Overflow {
    fn from(value: Overflow) -> Self {
        match value {
            Overflow::Visible => Self::Visible,
            Overflow::Clip => Self::Clip,
            Overflow::Hidden => Self::Hidden,
            Overflow::Scroll => Self::Scroll,
        }
    }
}

impl From<Position> for taffy::style::Position {
    fn from(value: Position) -> Self {
        match value {
            Position::Relative => Self::Relative,
            Position::Absolute => Self::Absolute,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{Styled, blue, green, px, red, yellow};

    use super::*;

    #[test]
    fn test_basic_highlight_style_combination() {
        let style_a = HighlightStyle::default();
        let style_b = HighlightStyle::default();
        let style_a = style_a.highlight(style_b);
        assert_eq!(
            style_a,
            HighlightStyle::default(),
            "Combining empty styles should not produce a non-empty style."
        );

        let style_b = HighlightStyle {
            color: Some(red()),
            strikethrough: Some(StrikethroughStyle {
                thickness: px(2.),
                color: Some(blue()),
            }),
            fade_out: Some(0.),
            font_style: Some(FontStyle::Italic),
            font_weight: Some(FontWeight(300.)),
            background_color: Some(yellow()),
            underline: Some(UnderlineStyle {
                thickness: px(2.),
                color: Some(red()),
                wavy: true,
            }),
            letter_spacing: None,
        };
        let expected_style = style_b;

        let style_a = style_a.highlight(style_b);
        assert_eq!(
            style_a, expected_style,
            "Blending an empty style with another style should return the other style"
        );

        let style_b = style_b.highlight(Default::default());
        assert_eq!(
            style_b, expected_style,
            "Blending a style with an empty style should not change the style."
        );

        let style_c = expected_style;

        let style_d = HighlightStyle {
            color: Some(blue().alpha(0.7)),
            strikethrough: Some(StrikethroughStyle {
                thickness: px(4.),
                color: Some(crate::red()),
            }),
            fade_out: Some(0.),
            font_style: Some(FontStyle::Oblique),
            font_weight: Some(FontWeight(800.)),
            background_color: Some(green()),
            underline: Some(UnderlineStyle {
                thickness: px(4.),
                color: None,
                wavy: false,
            }),
            letter_spacing: None,
        };

        let expected_style = HighlightStyle {
            color: Some(red().blend(blue().alpha(0.7))),
            strikethrough: Some(StrikethroughStyle {
                thickness: px(4.),
                color: Some(red()),
            }),
            // TODO this does not seem right
            fade_out: Some(0.),
            font_style: Some(FontStyle::Oblique),
            font_weight: Some(FontWeight(800.)),
            background_color: Some(green()),
            underline: Some(UnderlineStyle {
                thickness: px(4.),
                color: None,
                wavy: false,
            }),
            letter_spacing: None,
        };

        let style_c = style_c.highlight(style_d);
        assert_eq!(
            style_c, expected_style,
            "Blending styles should blend properties where possible and override all others"
        );
    }

    #[test]
    fn test_combine_highlights() {
        assert_eq!(
            combine_highlights(
                [
                    (0..5, green().into()),
                    (4..10, FontWeight::BOLD.into()),
                    (15..20, yellow().into()),
                ],
                [
                    (2..6, FontStyle::Italic.into()),
                    (1..3, blue().into()),
                    (21..23, red().into()),
                ]
            )
            .collect::<Vec<_>>(),
            [
                (
                    0..1,
                    HighlightStyle {
                        color: Some(green()),
                        ..Default::default()
                    }
                ),
                (
                    1..2,
                    HighlightStyle {
                        color: Some(blue()),
                        ..Default::default()
                    }
                ),
                (
                    2..3,
                    HighlightStyle {
                        color: Some(blue()),
                        font_style: Some(FontStyle::Italic),
                        ..Default::default()
                    }
                ),
                (
                    3..4,
                    HighlightStyle {
                        color: Some(green()),
                        font_style: Some(FontStyle::Italic),
                        ..Default::default()
                    }
                ),
                (
                    4..5,
                    HighlightStyle {
                        color: Some(green()),
                        font_weight: Some(FontWeight::BOLD),
                        font_style: Some(FontStyle::Italic),
                        ..Default::default()
                    }
                ),
                (
                    5..6,
                    HighlightStyle {
                        font_weight: Some(FontWeight::BOLD),
                        font_style: Some(FontStyle::Italic),
                        ..Default::default()
                    }
                ),
                (
                    6..10,
                    HighlightStyle {
                        font_weight: Some(FontWeight::BOLD),
                        ..Default::default()
                    }
                ),
                (
                    15..20,
                    HighlightStyle {
                        color: Some(yellow()),
                        ..Default::default()
                    }
                ),
                (
                    21..23,
                    HighlightStyle {
                        color: Some(red()),
                        ..Default::default()
                    }
                )
            ]
        );
    }

    #[test]
    fn test_text_style_refinement() {
        let mut style = Style::default();
        style.refine(&StyleRefinement::default().text_size(px(20.0)));
        style.refine(&StyleRefinement::default().font_weight(FontWeight::SEMIBOLD));

        assert_eq!(
            Some(AbsoluteLength::from(px(20.0))),
            style.text_style().unwrap().font_size
        );

        assert_eq!(
            Some(FontWeight::SEMIBOLD),
            style.text_style().unwrap().font_weight
        );
    }
}
