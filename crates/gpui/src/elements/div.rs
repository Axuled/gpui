//! Div is the central, reusable element that most GPUI trees will be built from.
//! It functions as a container for other elements, and provides a number of
//! useful features for laying out and styling its children as well as binding
//! mouse events and action handlers. It is meant to be similar to the HTML `<div>`
//! element, but for GPUI.
//!
//! # Build your own div
//!
//! GPUI does not directly provide APIs for stateful, multi step events like `click`
//! and `drag`. We want GPUI users to be able to build their own abstractions for
//! their own needs. However, as a UI framework, we're also obliged to provide some
//! building blocks to make the process of building your own elements easier.
//! For this we have the [`Interactivity`] and the [`StyleRefinement`] structs, as well
//! as several associated traits. Together, these provide the full suite of Dom-like events
//! and Tailwind-like styling that you can use to build your own custom elements. Div is
//! constructed by combining these two systems into an all-in-one element.

use crate::{
    AnyElement, App, Bounds, Display, Element, ElementId, GlobalElementId, Hitbox,
    ImageCacheProvider, InspectorElementId, InteractiveElement, Interactivity, LayoutId,
    ParentElement, Pixels, Point, StyleRefinement, Styled, Window,
    element::{ElementBox, element_box},
    point,
};
use smallvec::SmallVec;

#[cfg(feature = "stacker")]
type StackSafe<T> = stacksafe::StackSafe<T>;
#[cfg(not(feature = "stacker"))]
type StackSafe<T> = T;

/// Construct a new [`Div`] element
#[track_caller]
pub fn div() -> Div {
    Div {
        interactivity: Interactivity::boxed(),
        children: SmallVec::default(),
        prepaint_listener: None,
        image_cache: None,
        prepaint_order_fn: None,
    }
}

type PrepaintListener = dyn Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App);
type PrepaintOrder = dyn Fn(&mut Window, &mut App) -> SmallVec<[usize; 8]>;

/// A [`Div`] element, the all-in-one element for building complex UIs in GPUI
pub struct Div {
    // Kept out of line because builder methods move the `Div` by value on every call,
    // and `Interactivity` is over a kilobyte.
    interactivity: ElementBox<Interactivity>,
    children: SmallVec<[StackSafe<AnyElement>; 2]>,
    prepaint_listener: Option<ElementBox<PrepaintListener>>,
    image_cache: Option<ElementBox<dyn ImageCacheProvider>>,
    prepaint_order_fn: Option<ElementBox<PrepaintOrder>>,
}

impl Div {
    /// Add a listener to be called when the children of this `Div` are prepainted.
    /// This allows you to store the [`Bounds`] of the children for later use.
    pub fn on_children_prepainted(
        mut self,
        listener: impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.prepaint_listener = Some(element_box!(listener, PrepaintListener));
        self
    }

    /// Add an image cache at the location of this div in the element tree.
    pub fn image_cache(mut self, cache: impl ImageCacheProvider) -> Self {
        self.image_cache = Some(element_box!(cache, dyn ImageCacheProvider));
        self
    }

    /// Specify a function that determines the order in which children are prepainted.
    ///
    /// The function is called at prepaint time and should return a vector of child indices
    /// in the desired prepaint order. Each index should appear exactly once.
    ///
    /// This is useful when the prepaint of one child affects state that another child reads.
    /// For example, in split editor views, the editor with an autoscroll request should
    /// be prepainted first so its scroll position update is visible to the other editor.
    pub fn with_dynamic_prepaint_order(
        mut self,
        order_fn: impl Fn(&mut Window, &mut App) -> SmallVec<[usize; 8]> + 'static,
    ) -> Self {
        self.prepaint_order_fn = Some(element_box!(order_fn, PrepaintOrder));
        self
    }
}

const SCROLL_CULL_OVERDRAW: Pixels = crate::px(250.0);

/// A frame state for a `Div` element, which contains layout IDs for its children.
///
/// This struct is used internally by the `Div` element to manage the layout state of its children
/// during the UI update cycle. It holds a small vector of `LayoutId` values, each corresponding to
/// a child element of the `Div`. These IDs are used to query the layout engine for the computed
/// bounds of the children after the layout phase is complete.
pub struct DivFrameState {
    child_layout_ids: SmallVec<[LayoutId; 2]>,
    paint_culled: Vec<bool>,
    culled_tab_stops: Vec<(usize, Vec<crate::window::tab_stop::TabStopOperation>)>,
}

impl Styled for Div {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for Div {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl ParentElement for Div {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        #[cfg(feature = "stacker")]
        self.children
            .extend(elements.into_iter().map(StackSafe::new));
        #[cfg(not(feature = "stacker"))]
        self.children.extend(elements);
    }
}

impl Element for Div {
    type RequestLayoutState = DivFrameState;
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        self.interactivity.source_location()
    }

    fn a11y_role(&self) -> Option<accesskit::Role> {
        // Nodes with `GenericContainer` should never be reported to accesskit.
        // Equivalent to an HTML div with no role.
        self.interactivity
            .override_role
            .filter(|role| *role != accesskit::Role::GenericContainer)
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        self.interactivity.write_a11y_info(node);
    }

    fn a11y_synthetic_children(
        &mut self,
        _prepaint: &mut Self::PrepaintState,
        builder: &mut crate::A11ySubtreeBuilder,
    ) {
        if let Some(f) = self.interactivity.a11y_synthetic_children.take() {
            f(builder);
        }
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut child_layout_ids = SmallVec::new();
        let image_cache = self
            .image_cache
            .as_mut()
            .map(|provider| provider.provide(window, cx));

        let control = !self.interactivity.click_listeners.is_empty()
            || !self.interactivity.aux_click_listeners.is_empty();
        let layout_id = window.with_image_cache(image_cache, |window| {
            self.interactivity.request_layout(
                global_id,
                inspector_id,
                window,
                cx,
                |style, window, cx| {
                    window.with_text_style(style.text_style().cloned(), |window| {
                        let children = &mut self.children;
                        let mut lay_out = |window: &mut Window| {
                            children
                                .iter_mut()
                                .map(|child| child.request_layout(window, cx))
                                .collect::<SmallVec<_>>()
                        };
                        child_layout_ids = if control {
                            crate::text_selection::in_open(window, None, lay_out)
                        } else {
                            lay_out(window)
                        };
                        window.request_layout(style, child_layout_ids.iter().copied(), cx)
                    })
                },
            )
        });

        (
            layout_id,
            DivFrameState {
                child_layout_ids,
                paint_culled: Vec::new(),
                culled_tab_stops: Vec::new(),
            },
        )
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Hitbox> {
        let image_cache = self
            .image_cache
            .as_mut()
            .map(|provider| provider.provide(window, cx));

        let has_prepaint_listener = self.prepaint_listener.is_some();
        let mut children_bounds = Vec::with_capacity(if has_prepaint_listener {
            request_layout.child_layout_ids.len()
        } else {
            0
        });

        let mut child_min = point(Pixels::MAX, Pixels::MAX);
        let mut child_max = Point::default();
        self.interactivity
            .update_scroll_anchor(bounds.origin, window);
        let content_size = if request_layout.child_layout_ids.is_empty() {
            if let Some(handle) = &self.interactivity.tracked_scroll_handle {
                handle.set_children(Vec::new());
            }
            bounds.size
        } else if let Some(scroll_handle) = self.interactivity.tracked_scroll_handle.as_ref() {
            let mut children = Vec::with_capacity(request_layout.child_layout_ids.len());
            for child_layout_id in &request_layout.child_layout_ids {
                let child_bounds = window.layout_bounds(*child_layout_id);
                child_min = child_min.min(&child_bounds.origin);
                child_max = child_max.max(&child_bounds.bottom_right());
                children.push(child_bounds);
            }
            scroll_handle.set_children(children);
            (child_max - child_min).into()
        } else {
            for child_layout_id in &request_layout.child_layout_ids {
                let child_bounds = window.layout_bounds(*child_layout_id);
                child_min = child_min.min(&child_bounds.origin);
                child_max = child_max.max(&child_bounds.bottom_right());

                if has_prepaint_listener {
                    children_bounds.push(child_bounds);
                }
            }
            (child_max - child_min).into()
        };

        let has_scroll_offset = self.interactivity.scroll_offset.is_some();
        self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            window,
            cx,
            |style, scroll_offset, hitbox, window, cx| {
                // skip children
                if style.display == Display::None {
                    return hitbox;
                }

                let is_scroll = has_scroll_offset
                    && (style.overflow.x == crate::Overflow::Scroll
                        || style.overflow.y == crate::Overflow::Scroll)
                    && !window.has_element_transform();
                window.with_image_cache(image_cache, |window| {
                    window.with_element_offset(scroll_offset, |window| {
                        let mut prepaint_children = |window: &mut Window| {
                            if let Some(order_fn) = &self.prepaint_order_fn {
                                let order = order_fn(window, cx);
                                for idx in order {
                                    if let Some(child) = self.children.get_mut(idx) {
                                        child.prepaint(window, cx);
                                    }
                                }
                                return;
                            }
                            let cull_rect = if self.prepaint_listener.is_none()
                                && !window.is_a11y_active()
                                && !window.recording_lab()
                                && request_layout.child_layout_ids.len() == self.children.len()
                            {
                                window.scroll_cull_rect()
                            } else {
                                None
                            };
                            if let Some(cull_rect) = cull_rect {
                                let child_count = self.children.len();
                                for (ix, child) in self.children.iter_mut().enumerate() {
                                    let child_bounds =
                                        window.layout_bounds(request_layout.child_layout_ids[ix]);
                                    let prev_deferred =
                                        window.rendered_frame.active_deferred_draws.len();
                                    let prev_tooltips = window.rendered_frame.tooltip_request_count;
                                    let prev_focus = window.rendered_frame.focus;
                                    let prev_active_interactive =
                                        window.rendered_frame.active_interactive_count;
                                    let tab_start = window.prepaint_tab_stops.len();
                                    child.prepaint(window, cx);
                                    let has_area = child_bounds.size.width > Pixels::ZERO
                                        && child_bounds.size.height > Pixels::ZERO;
                                    let culled = has_area
                                        && !child_bounds.intersects(&cull_rect)
                                        && window.rendered_frame.active_deferred_draws.len()
                                            == prev_deferred
                                        && window.rendered_frame.tooltip_request_count
                                            == prev_tooltips
                                        && window.rendered_frame.focus == prev_focus
                                        && window.rendered_frame.active_interactive_count
                                            == prev_active_interactive;
                                    if culled {
                                        if request_layout.paint_culled.is_empty() {
                                            request_layout.paint_culled.resize(child_count, false);
                                        }
                                        request_layout.paint_culled[ix] = true;
                                        if window.prepaint_tab_stops.len() > tab_start {
                                            let ops = window
                                                .prepaint_tab_stops
                                                .drain(tab_start..)
                                                .collect();
                                            request_layout.culled_tab_stops.push((ix, ops));
                                        }
                                    } else {
                                        window.prepaint_tab_stops.truncate(tab_start);
                                    }
                                }
                            } else {
                                for child in &mut self.children {
                                    child.prepaint(window, cx);
                                }
                            }
                        };
                        if is_scroll {
                            window.with_scroll_cull_rect(
                                bounds.dilate(SCROLL_CULL_OVERDRAW),
                                prepaint_children,
                            );
                        } else {
                            prepaint_children(window);
                        }
                    });

                    if let Some(listener) = self.prepaint_listener.as_ref() {
                        listener(children_bounds, window, cx);
                    }
                });

                hitbox
            },
        )
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Option<Hitbox>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let image_cache = self
            .image_cache
            .as_mut()
            .map(|provider| provider.provide(window, cx));

        if window.text_selection.is_in_scope()
            && (!self.interactivity.click_listeners.is_empty()
                || !self.interactivity.aux_click_listeners.is_empty())
            && let Some(hitbox) = hitbox.clone()
        {
            window.on_mouse_event(move |_: &crate::MouseDownEvent, phase, window, _| {
                if phase == crate::DispatchPhase::Capture && hitbox.is_hovered(window) {
                    window.text_selection.press_on_control();
                }
            });
        }

        let has_scroll_offset = self.interactivity.scroll_offset.is_some();
        window.with_image_cache(image_cache, |window| {
            self.interactivity.paint(
                global_id,
                inspector_id,
                bounds,
                hitbox.as_ref(),
                window,
                cx,
                |style, window, cx| {
                    // skip children
                    if style.display == Display::None {
                        return;
                    }

                    let is_scroll = has_scroll_offset
                        && (style.overflow.x == crate::Overflow::Scroll
                            || style.overflow.y == crate::Overflow::Scroll)
                        && !window.has_element_transform();
                    let mut paint_children = |window: &mut Window| {
                        let allow_cull = !window.is_a11y_active()
                            && !window.recording_lab()
                            && !window.has_element_transform();
                        let mut tab_cursor = 0usize;
                        for (ix, child) in self.children.iter_mut().enumerate() {
                            if allow_cull
                                && request_layout.paint_culled.get(ix).copied().unwrap_or(false)
                            {
                                while tab_cursor < request_layout.culled_tab_stops.len()
                                    && request_layout.culled_tab_stops[tab_cursor].0 < ix
                                {
                                    tab_cursor += 1;
                                }
                                if let Some((_, ops)) = request_layout
                                    .culled_tab_stops
                                    .get(tab_cursor)
                                    .filter(|(child_ix, _)| *child_ix == ix)
                                {
                                    for op in ops {
                                        window.rendered_frame.records.push_tab_stop(op.clone());
                                    }
                                }
                                continue;
                            }
                            child.paint(window, cx);
                        }
                    };
                    if is_scroll {
                        window.with_scroll_cull_rect(
                            bounds.dilate(SCROLL_CULL_OVERDRAW),
                            paint_children,
                        );
                    } else {
                        paint_children(window);
                    }
                },
            )
        });
    }
}
