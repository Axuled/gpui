//! Browser-style text selection and copy across document elements.
//!
//! A [`select_scope`] defines a selectable region where plain strings and
//! `StyledText` elements join in document order. Dragging selects across
//! pieces; double-click selects a word; triple-click selects a paragraph;
//! [`copy_selection`] copies to the clipboard; [`select_group`] selects an
//! entire [`group`] or multi-row [`group_id`].
//!
//! All scope tracking lives on `Window` and `App` (zero thread-local state).

mod elements;
mod scope;

use std::cell::RefCell;
use std::ops::Range;
use std::rc::{Rc, Weak};

use crate::{
    App, Bounds, ClipboardItem, ElementId, Hsla, IntoElement, Pixels, SharedString, TextLayout,
    TextRun, Window,
};

pub use elements::{Group, Row, SelectScope, Unselectable};
pub use scope::Scope;
use scope::{KEYED, Placed, Pos, ROW_SPAN};

/// How a piece joins the one before it in copied text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Join {
    /// A space if it sits on the same line as the one before, else a new line.
    Auto,
    /// Always a new line.
    Line,
    /// Always a space: the next word of a sentence.
    Space,
    /// Straight on.
    Nothing,
}

/// Ranges of a piece's text and what each copies as instead of what it shows.
pub type Copies = Rc<[(Range<usize>, SharedString)]>;

/// Per-window text-selection layout and pointer-arbitration state.
#[derive(Default)]
pub(crate) struct TextSelectionWindowState {
    pub(crate) open: Vec<Option<Rc<RefCell<Scope>>>>,
    pub(crate) rows: Vec<(u64, u64)>,
    pub(crate) spans: Vec<(u64, u64)>,
    pub(crate) on_control: bool,
    pub(crate) top: Weak<RefCell<Scope>>,
    pub(crate) active: Weak<RefCell<Scope>>,
}

impl TextSelectionWindowState {
    /// Resets per-press arbitration before mouse capture listeners run (Patch 107).
    pub(crate) fn press_begins(&mut self) {
        self.on_control = false;
        self.top = Weak::new();
    }

    /// Marks the active press as targeting a clickable control.
    pub(crate) fn press_on_control(&mut self) {
        self.on_control = true;
    }

    /// Whether the element currently being painted is inside an active `SelectScope`.
    pub(crate) fn is_in_scope(&self) -> bool {
        self.open.last().and_then(|s| s.as_ref()).is_some()
    }
}

pub(crate) fn in_open<R>(
    window: &mut Window,
    scope: Option<Rc<RefCell<Scope>>>,
    f: impl FnOnce(&mut Window) -> R,
) -> R {
    window.text_selection.open.push(scope);
    let out = f(window);
    window.text_selection.open.pop();
    out
}

/// Copies the active selection to the clipboard, if there is one.
pub fn copy_selection(cx: &mut App) -> bool {
    let text = cx
        .active_text_selection
        .upgrade()
        .and_then(|s| s.borrow().selected_text());
    match text.filter(|t| !t.is_empty()) {
        Some(text) => {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            true
        }
        None => false,
    }
}

/// Selects all of the innermost [`group`] the selection starts in; false if none.
pub fn select_group(window: &mut Window) -> bool {
    let Some(scope) = window.text_selection.active.upgrade() else {
        return false;
    };
    let mut s = scope.borrow_mut();
    let Some(at) = s.anchor else {
        return false;
    };
    let Some((group, id)) = s
        .groups
        .iter()
        .filter(|(g, _)| g.contains(&at.key))
        .min_by_key(|(g, _)| g.end - g.start)
        .cloned()
    else {
        return false;
    };
    let group = match id {
        Some(id) => {
            let mut min_start = group.start;
            let mut max_end = group.end;
            for (g, i) in &s.groups {
                if *i == Some(id) {
                    min_start = min_start.min(g.start);
                    max_end = max_end.max(g.end);
                }
            }
            min_start..max_end
        }
        None => group,
    };
    let Some(first) = s.placed.range(group.clone()).next().map(|(k, _)| *k) else {
        return false;
    };
    let Some(last) = s
        .placed
        .range(group)
        .next_back()
        .map(|(k, p)| (*k, p.text.len()))
    else {
        return false;
    };
    s.anchor = Some(Pos {
        key: first,
        offset: 0,
    });
    s.head = Some(Pos {
        key: last.0,
        offset: last.1,
    });
    s.dragging = false;
    s.whole = id;
    window.refresh();
    true
}

/// The message [`select_group`] selected whole (its [`group_id`]), while that
/// remains the active selection.
pub fn selected_whole(cx: &App) -> Option<u64> {
    cx.active_text_selection.upgrade().and_then(|s| {
        let s = s.borrow();
        s.anchor.and(s.whole)
    })
}

/// Snapshot of the active text selection and its visible window geometry.
#[derive(Clone, Debug, PartialEq)]
pub struct Selection {
    /// Selected text as it copies to the clipboard.
    pub text: String,
    /// Shared message [`group_id`] when both ends sit in the same group.
    pub group: Option<u64>,
    /// Each participating text piece from first to last.
    pub parts: Vec<Part>,
    /// Union of visible selected bounds in window pixels, if any part is on screen.
    pub bounds: Option<Bounds<Pixels>>,
}

/// One text piece contributing to a [`Selection`].
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    /// The piece's key within its scope.
    pub key: u64,
    /// The virtual-list [`row`] it was laid out in.
    pub row: Option<u64>,
    /// All of the piece's displayed text.
    pub text: SharedString,
    /// Byte range selected within `text`.
    pub range: Range<usize>,
    /// Visible bounds of the selected bytes in window pixels.
    pub bounds: Option<Bounds<Pixels>>,
}

/// Returns the active selection in the most recently clicked scope, if any.
pub fn selection(cx: &App) -> Option<Selection> {
    let scope = cx.active_text_selection.upgrade()?;
    scope.borrow().snapshot()
}

/// Clears the active selection, if any.
pub fn clear_selection(cx: &mut App) {
    if let Some(s) = cx.active_text_selection.upgrade() {
        let mut s = s.borrow_mut();
        s.anchor = None;
        s.head = None;
        s.whole = None;
    }
}

/// A piece of text participating in the currently open [`SelectScope`].
pub struct Piece {
    scope: Rc<RefCell<Scope>>,
    key: u64,
    join: Join,
    keyed: bool,
    row: Option<u64>,
}

/// Registers a text piece in the scope currently being laid out, if any.
pub fn piece(window: &mut Window, keyed: Option<u64>, join: Join) -> Option<Piece> {
    let scope = window.text_selection.open.last().cloned().flatten()?;
    let row = window.text_selection.rows.last().map(|(row, _)| *row);
    let in_row = window.text_selection.rows.last_mut().map(|(row, next)| {
        *next += 1;
        KEYED + *row * ROW_SPAN + (*next - 1).min(ROW_SPAN - 1)
    });
    let key = {
        let mut s = scope.borrow_mut();
        match (keyed, in_row) {
            (Some(k), _) => KEYED + k,
            (None, Some(k)) => k,
            (None, None) => {
                s.next += 1;
                s.next - 1
            }
        }
    };
    for (first, last) in &mut window.text_selection.spans {
        *first = (*first).min(key);
        *last = (*last).max(key);
    }
    let keyed = keyed.is_some() || key >= KEYED;
    Some(Piece {
        scope,
        key,
        join,
        keyed,
        row,
    })
}

impl Piece {
    /// Returns the selected byte range and highlight color for a `len`-byte piece.
    pub fn selected(&self, len: usize) -> Option<(Range<usize>, Hsla)> {
        let s = self.scope.borrow();
        s.selected_in(self.key, len).map(|r| (r, s.color))
    }

    /// Records the piece's laid-out bounds and visible clip during `prepaint`.
    pub fn place(
        &self,
        text: SharedString,
        bounds: Bounds<Pixels>,
        clip: Bounds<Pixels>,
        layout: TextLayout,
    ) {
        self.place_copying(text, bounds, clip, layout, None);
    }

    /// Like [`Self::place`], also attaching custom clipboard-copy overrides.
    pub fn place_copying(
        &self,
        text: SharedString,
        bounds: Bounds<Pixels>,
        clip: Bounds<Pixels>,
        layout: TextLayout,
        copies: Option<Copies>,
    ) {
        let mut s = self.scope.borrow_mut();
        match copies {
            Some(c) => s.copies.insert(self.key, c),
            None => s.copies.remove(&self.key),
        };
        if self.keyed {
            s.kept.insert(self.key, (text.clone(), self.join, self.row));
        }
        let shown = bounds.intersect(&clip);
        s.placed.insert(
            self.key,
            Placed {
                text,
                join: self.join,
                bounds,
                shown,
                layout,
                row: self.row,
            },
        );
    }
}

/// Splits `runs` along `range` and applies `color` as the background on selected bytes.
pub fn mark_runs(runs: Vec<TextRun>, range: Range<usize>, color: Hsla) -> Vec<TextRun> {
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut at = 0;
    for run in runs {
        let (start, end) = (at, at + run.len);
        at = end;
        let cuts = [
            start,
            range.start.clamp(start, end),
            range.end.clamp(start, end),
            end,
        ];
        for w in cuts.windows(2) {
            if w[1] > w[0] {
                let selected = w[0] >= range.start && w[1] <= range.end;
                out.push(TextRun {
                    len: w[1] - w[0],
                    background_color: if selected {
                        Some(color)
                    } else {
                        run.background_color
                    },
                    ..run.clone()
                });
            }
        }
    }
    out
}

/// Builds text runs for plain text with `range` marked in `color`.
pub(crate) fn marked_runs(
    len: usize,
    range: Range<usize>,
    color: Hsla,
    window: &Window,
) -> Vec<TextRun> {
    let base = window.text_style().to_run(0);
    let run = |n: usize, mark: bool| TextRun {
        len: n,
        background_color: if mark {
            Some(color)
        } else {
            base.background_color
        },
        ..base.clone()
    };
    [
        (range.start, false),
        (range.end - range.start, true),
        (len - range.end, false),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, mark)| run(n, mark))
    .collect()
}

/// A region whose text can be selected across pieces.
pub fn select_scope(
    id: impl Into<ElementId>,
    color: Hsla,
    child: impl IntoElement,
) -> SelectScope {
    SelectScope {
        id: id.into(),
        color,
        child: child.into_any_element(),
    }
}

/// Marks `child`'s text as one whole (a message) for [`select_group`].
pub fn group(child: impl IntoElement) -> Group {
    Group {
        child: child.into_any_element(),
        id: None,
    }
}

/// Marks one row of a multi-row message sharing `id` for [`select_group`].
pub fn group_id(id: u64, child: impl IntoElement) -> Group {
    Group {
        child: child.into_any_element(),
        id: Some(id),
    }
}

/// Wraps a virtual list's row so its text keeps stable keys across scrolling.
pub fn row(row: u64, child: impl IntoElement) -> Row {
    Row {
        row,
        child: child.into_any_element(),
    }
}

/// Wraps a control so its labels stay outside any enclosing [`select_scope`].
pub fn unselectable(child: impl IntoElement) -> Unselectable {
    Unselectable {
        child: child.into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Context, Render, TestAppContext, VisualTestContext, div, hsla, point, prelude::*, px};

    struct SelectTestView;

    impl Render for SelectTestView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let content = div()
                .flex()
                .flex_col()
                .child(group(
                    div()
                        .flex()
                        .flex_col()
                        .child(div().h(px(30.)).child("hello world"))
                        .child(div().h(px(30.)).child("second line")),
                ))
                .child(div().h(px(30.)).child("outside group"));
            div()
                .size_full()
                .child(select_scope("page", hsla(0.6, 0.9, 0.6, 0.35), content))
        }
    }

    #[crate::test]
    fn select_scope_drag_copy_and_group_work_without_thread_locals(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| SelectTestView);
        cx.run_until_parked();

        // Click inside the group and select_group.
        cx.simulate_mouse_down(
            point(px(10.), px(10.)),
            crate::MouseButton::Left,
            Default::default(),
        );
        cx.simulate_mouse_up(
            point(px(10.), px(10.)),
            crate::MouseButton::Left,
            Default::default(),
        );
        assert!(cx.update(|window, _| select_group(window)));
        let snap = cx
            .update(|_, cx| selection(cx))
            .expect("selection snapshot");
        assert_eq!(snap.text, "hello world\nsecond line");
        assert!(cx.update(|_, cx| copy_selection(cx)));
        cx.update(|_, cx| clear_selection(cx));
        assert!(cx.update(|_, cx| selection(cx)).is_none());

        // Drag across both lines in the group.
        cx.simulate_mouse_down(
            point(px(2.), px(10.)),
            crate::MouseButton::Left,
            Default::default(),
        );
        cx.simulate_mouse_move(
            point(px(120.), px(40.)),
            Some(crate::MouseButton::Left),
            Default::default(),
        );
        cx.simulate_mouse_up(
            point(px(120.), px(40.)),
            crate::MouseButton::Left,
            Default::default(),
        );
        let dragged = cx
            .update(|_, cx| selection(cx))
            .expect("drag selection snapshot");
        assert!(dragged.text.contains("hello world"));
        assert!(dragged.text.contains("second line"));
        let _ = std::any::type_name::<VisualTestContext>();
    }
}
