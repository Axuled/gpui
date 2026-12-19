use crate::text_system::LineLayoutIndex;
use crate::window::frame_records::FrameRecordId;
use crate::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, EntityId, GlobalElementId, Pixels, Size,
    TextRenderingMode, TextStyle, Window,
};
use gpui_util::collections::FxHashSet;
use std::ops::Range;

struct ViewRecording {
    record: FrameRecordId,
    prepaint_layouts: (u64, Range<LineLayoutIndex>),
    paint_layouts: (u64, Range<LineLayoutIndex>),
    cache_key: ViewCacheKey,
    /// Reads from both phases, restored during prepaint replay so the window stays subscribed.
    accessed_entities: FxHashSet<EntityId>,
}

#[derive(PartialEq)]
struct ViewCacheKey {
    bounds: Bounds<Pixels>,
    content_mask: ContentMask<Pixels>,
    text_style: TextStyle,
    rem_size: Pixels,
    /// Stored as bits so that a NaN opacity still matches itself.
    opacity_bits: u32,
    text_rendering_mode: TextRenderingMode,
    text_stroke_firmness_bits: u32,
}

impl Window {
    #[inline(never)]
    pub(crate) fn prepaint_view(
        &mut self,
        entity_id: EntityId,
        global_id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        element: &mut Option<AnyElement>,
        cx: &mut App,
        render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
    ) -> Option<AnyElement> {
        self.set_view_id(entity_id);
        self.with_rendered_view(entity_id, |window| {
            if let Some(mut element) = element.take() {
                element.prepaint(window, cx);
                return Some(element);
            }

            window.with_element_state_mut::<ViewRecording, _>(global_id.unwrap(), |slot, window| {
                let content_mask = window.content_mask();
                let cache_key = ViewCacheKey {
                    bounds,
                    content_mask,
                    text_style: window.text_style(),
                    rem_size: window.rem_size(),
                    opacity_bits: window.element_opacity().to_bits(),
                    text_rendering_mode: cx.text_rendering_mode(),
                    text_stroke_firmness_bits: cx.text_stroke_firmness().to_bits(),
                };
                let offscreen_culled = !window.is_a11y_active()
                    && !window.recording_lab()
                    && bounds.size.width > Pixels::ZERO
                    && bounds.size.height > Pixels::ZERO
                    && window
                        .scroll_cull_rect()
                        .is_some_and(|cull_rect| !bounds.intersects(&cull_rect));

                if let Some(recording) = slot.as_ref()
                    && !window.dirty_views.contains(&entity_id)
                    && !window.refreshing
                    && !window.is_a11y_active()
                    && !window.recording_lab()
                    && recording.cache_key.content_mask == cache_key.content_mask
                    && recording.cache_key.text_style == cache_key.text_style
                    && recording.cache_key.rem_size == cache_key.rem_size
                    && recording.cache_key.opacity_bits == cache_key.opacity_bits
                    && recording.cache_key.text_rendering_mode == cache_key.text_rendering_mode
                    && recording.cache_key.text_stroke_firmness_bits
                        == cache_key.text_stroke_firmness_bits
                {
                    if window.rendered_frame.records.is_reusable(recording.record)
                        && recording.cache_key.bounds == bounds
                        && window.outer_groups_match(recording.record)
                    {
                        window.reuse_prepaint_record(recording.record);
                        cx.replay_accessed_entities(&recording.accessed_entities);
                        return None;
                    }

                    if offscreen_culled
                        && !window.rendered_frame.records.is_reusable(recording.record)
                        && window.rendered_frame.records.get(recording.record).is_some()
                        && !recording
                            .cache_key
                            .bounds
                            .intersects(&content_mask.bounds)
                        && recording.cache_key.bounds.size == bounds.size
                        && !window
                            .rendered_frame
                            .records
                            .has_deferred_or_tooltips(recording.record)
                    {
                        let record = recording.record;
                        let reused = window.transact(|window| {
                            let prev_focus = window.rendered_frame.focus;
                            let prev_active = window.rendered_frame.active_interactive_count;
                            window.reuse_prepaint_record(record);
                            if window.rendered_frame.focus != prev_focus
                                || window.rendered_frame.active_interactive_count != prev_active
                            {
                                return Err(());
                            }
                            Ok(())
                        });
                        if reused.is_ok() {
                            cx.replay_accessed_entities(&recording.accessed_entities);
                            return None;
                        }
                    }
                }

                let layout_start = window.text_system.layout_index();
                let (record, (element, accessed_entities)) = window.record_prepaint(|window| {
                    cx.detect_accessed_entities(|cx| {
                        let mut element = render(window, cx);
                        element.layout_as_root(
                            Size::<AvailableSpace>::from(bounds.size),
                            window,
                            cx,
                        );
                        element.prepaint_at(bounds.origin, window, cx);
                        element
                    })
                });
                let prepaint_layouts = (
                    window.rendered_frame.records.generation(),
                    layout_start..window.text_system.layout_index(),
                );

                *slot = Some(ViewRecording {
                    record,
                    prepaint_layouts,
                    paint_layouts: (0, LineLayoutIndex::default()..LineLayoutIndex::default()),
                    cache_key,
                    accessed_entities,
                });
                Some(element)
            })
        })
    }

    #[inline(never)]
    pub(crate) fn paint_view(
        &mut self,
        entity_id: EntityId,
        cached: bool,
        global_id: Option<&GlobalElementId>,
        element: &mut Option<AnyElement>,
        cx: &mut App,
    ) {
        self.with_rendered_view(entity_id, |window| {
            if window.is_inspector_picking(cx) || !cached {
                element.as_mut().unwrap().paint(window, cx);
                return;
            }

            window.with_element_state_mut::<ViewRecording, _>(
                global_id.unwrap(),
                |recording, window| {
                    let recording = recording.as_mut().unwrap();
                    let opacity_bits = window.element_opacity().to_bits();

                    // Hover and drag-over styles use the current frame's hit test, which isn't
                    // known until prepaint finishes. Keep the opacity that actually produced the
                    // output and schedule a correction if replay used a different opacity.
                    if let Some(element) = element {
                        let layout_start = window.text_system.layout_index();
                        let accessed_entities = window.record_paint(recording.record, |window| {
                            let ((), accessed_entities) =
                                cx.detect_accessed_entities(|cx| element.paint(window, cx));
                            accessed_entities
                        });
                        recording.accessed_entities.extend(accessed_entities);
                        recording.paint_layouts = (
                            window.rendered_frame.records.generation(),
                            layout_start..window.text_system.layout_index(),
                        );
                        recording.cache_key.opacity_bits = opacity_bits;
                    } else {
                        window.reuse_paint_record(
                            recording.record,
                            &mut recording.prepaint_layouts,
                            &mut recording.paint_layouts,
                        );
                        window.rebind_reused_outer_groups(recording.record, cx);
                        if recording.cache_key.opacity_bits != opacity_bits {
                            window.request_animation_frame();
                        }
                    }
                },
            );
        });
    }
}
