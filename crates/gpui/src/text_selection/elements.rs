use std::cell::RefCell;
use std::rc::Rc;

use crate::{
    AnyElement, App, Bounds, DispatchPhase, Element, ElementId, GlobalElementId, Hsla,
    InspectorElementId, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Window, px,
};

use super::in_open;
use super::scope::Scope;

/// See [`super::select_scope`].
pub struct SelectScope {
    pub(super) id: ElementId,
    pub(super) color: Hsla,
    pub(super) child: AnyElement,
}

impl Element for SelectScope {
    type RequestLayoutState = Rc<RefCell<Scope>>;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let scope = window.with_element_state(
            id.expect("a select scope has an id"),
            |state: Option<Rc<RefCell<Scope>>>, _| {
                let state = state.unwrap_or_default();
                (state.clone(), state)
            },
        );
        {
            let mut s = scope.borrow_mut();
            s.color = self.color;
            s.next = 0;
            s.placed.clear();
            s.groups.clear();
        }
        let layout = in_open(window, Some(scope.clone()), |window| {
            self.child.request_layout(window, cx)
        });
        (layout, scope)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        scope: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        in_open(window, Some(scope.clone()), |window| {
            self.child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        scope: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // Each scope under the pointer writes itself as `top` during capture
        // before its children paint, so the last writer is the topmost scope
        // (Patch 107: floats over page, nested scopes).
        let shown = bounds.intersect(&window.content_mask().bounds);
        let capture_scope = scope.clone();
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, _| {
            if phase == DispatchPhase::Capture && shown.contains(&e.position) {
                window.text_selection.top = Rc::downgrade(&capture_scope);
            }
        });
        in_open(window, Some(scope.clone()), |window| {
            self.child.paint(window, cx)
        });
        register_scope_listeners(scope, window);
    }
}

fn register_scope_listeners(scope: &Rc<RefCell<Scope>>, window: &mut Window) {
    let down_scope = scope.clone();
    window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || e.button != MouseButton::Left {
            return;
        }
        let top = window
            .text_selection
            .top
            .upgrade()
            .is_some_and(|t| Rc::ptr_eq(&t, &down_scope));
        let mut sc = down_scope.borrow_mut();
        if !top || window.text_selection.on_control {
            if sc.anchor.take().is_some() {
                sc.head = None;
                window.refresh();
            }
            return;
        }
        let pos = if e.click_count >= 2 {
            sc.hit_exact(e.position)
        } else {
            sc.hit(e.position)
        };
        let Some(pos) = pos else {
            return;
        };
        let (a, h) = match e.click_count {
            2 => sc.word(pos),
            n if n >= 3 => sc.paragraph(pos),
            _ => (pos, pos),
        };
        let had = sc.range().is_some();
        sc.whole = None;
        sc.anchor = Some(a);
        sc.head = Some(h);
        sc.dragging = e.click_count < 2;
        sc.moved = false;
        sc.down_at = e.position;
        window.text_selection.active = Rc::downgrade(&down_scope);
        cx.active_text_selection = Rc::downgrade(&down_scope);
        if had || a != h {
            window.refresh();
        }
    });

    let move_scope = scope.clone();
    window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, _| {
        if phase != DispatchPhase::Bubble {
            return;
        }
        let mut sc = move_scope.borrow_mut();
        if !sc.dragging || e.pressed_button != Some(MouseButton::Left) {
            return;
        }
        if (e.position.x - sc.down_at.x).abs() > px(4.)
            || (e.position.y - sc.down_at.y).abs() > px(4.)
        {
            sc.moved = true;
        }
        if sc.moved {
            let head = sc.hit(e.position);
            if head != sc.head {
                sc.head = head;
                window.refresh();
            }
        }
    });

    let up_scope = scope.clone();
    window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
        if phase != DispatchPhase::Capture || e.button != MouseButton::Left {
            return;
        }
        let mut sc = up_scope.borrow_mut();
        if sc.dragging {
            sc.dragging = false;
            if sc.moved {
                cx.stop_propagation();
            }
        }
    });
}

/// See [`super::group`].
pub struct Group {
    pub(super) child: AnyElement,
    pub(super) id: Option<u64>,
}

impl Element for Group {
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
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let scope = window.text_selection.open.last().cloned().flatten();
        window.text_selection.spans.push((u64::MAX, 0));
        let layout = self.child.request_layout(window, cx);
        let (first, last) = window.text_selection.spans.pop().unwrap_or((u64::MAX, 0));
        if let Some(scope) = scope
            && first <= last
        {
            scope.borrow_mut().groups.push((first..last + 1, self.id));
        }
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

/// See [`super::row`].
pub struct Row {
    pub(super) row: u64,
    pub(super) child: AnyElement,
}

impl Element for Row {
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
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        window.text_selection.rows.push((self.row, 0));
        let layout = self.child.request_layout(window, cx);
        window.text_selection.rows.pop();
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

/// See [`super::unselectable`].
pub struct Unselectable {
    pub(super) child: AnyElement,
}

impl Element for Unselectable {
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
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let layout = in_open(window, None, |window| {
            self.child.request_layout(window, cx)
        });
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        in_open(window, None, |window| {
            self.child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        in_open(window, None, |window| {
            self.child.paint(window, cx);
        });
    }
}
