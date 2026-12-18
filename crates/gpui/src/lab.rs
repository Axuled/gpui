//! UI lab recording (`LabBox`, `LabLine`, `LabFont`, `LabNode`) and headless
//! platform stand-ins (`LabPrompt`, `LabStandIns`) behind `feature = "lab"`
//! (Patches 52, 103, 111).

use std::collections::VecDeque;
use std::path::PathBuf;

use crate::{Bounds, ClipboardItem, Hsla, Pixels, SharedString};

/// One element as laid out, for the UI lab (Patch 52).
#[derive(Clone, Debug)]
pub struct LabBox {
    /// Where the element was constructed, when tracked.
    pub source: Option<&'static std::panic::Location<'static>>,
    /// Its `ElementId` formatted with `Debug`, if any.
    pub id: Option<String>,
    /// Its leaf `ElementId` formatted with `Display` (headless target key).
    pub key: Option<String>,
    /// Its full `/` joined `ElementId` path.
    pub path: Option<String>,
    /// The element's short Rust type name (`Div`, `StyledText`, ...).
    pub kind: &'static str,
    /// The words it draws, for text elements.
    pub text: Option<SharedString>,
    /// The text style it was drawn with, for text elements.
    pub font: Option<LabFont>,
    /// Each line's unwrapped shaped width in logical pixels (text elements).
    pub line_widths: Vec<f32>,
    /// Leading whitespace advance before the first visible glyph (logical px).
    pub lead: f32,
    /// Each run's byte length and letter-spacing in logical pixels.
    pub letter_spacing: Vec<(usize, f32)>,
    /// Each wrapped row's trimmed width in logical pixels.
    pub rows: Vec<f32>,
    /// Width before truncation affix on the last line, in logical pixels.
    pub kept_width: Option<f32>,
    /// Index of the parent box in `lab_boxes()`.
    pub parent: Option<usize>,
    /// Laid-out bounds in logical pixels.
    pub bounds: Bounds<Pixels>,
    /// AccessKit node id if an a11y node was pushed for this element.
    pub a11y: Option<u64>,
}

/// One node of a window's accessibility tree for the UI lab (Patches 103, 111).
#[derive(Clone, Debug)]
pub struct LabNode {
    /// AccessKit node id (`LabBox::a11y` references this).
    pub id: u64,
    /// AccessKit role (`Button`, `TextInput`, `Dialog`, ...).
    pub role: accesskit::Role,
    /// Accessible label/name.
    pub name: Option<String>,
    /// Accessible value.
    pub value: Option<String>,
    /// Accessible description.
    pub description: Option<String>,
    /// Whether GPUI focus (or active descendant) is on this node.
    pub focused: bool,
    /// Whether a focus handle tracks this node.
    pub focusable: bool,
    /// Selected state, if set.
    pub selected: Option<bool>,
    /// Expanded state, if set.
    pub expanded: Option<bool>,
    /// Toggled state, if set.
    pub toggled: Option<accesskit::Toggled>,
    /// Whether the node is disabled.
    pub disabled: bool,
    /// Whether the node is hidden from assistive tech.
    pub hidden: bool,
    /// Whether the node is a modal dialog.
    pub modal: bool,
    /// Supported AccessKit actions.
    pub actions: Vec<accesskit::Action>,
    /// Heading or outline level (`aria_level`), Patch 111.
    pub level: Option<usize>,
    /// Child AccessKit node ids in tree order.
    pub children: Vec<u64>,
    /// Logical-pixel bounds.
    pub bounds: Option<Bounds<Pixels>>,
}

/// Text style captured for a text element during lab recording (Patch 52).
#[derive(Clone, Debug)]
pub struct LabFont {
    /// Font family name.
    pub family: SharedString,
    /// Font size in logical pixels.
    pub size: f32,
    /// Line height in logical pixels.
    pub line_height: f32,
    /// Numeric font weight (`400`, `600`, ...).
    pub weight: f32,
    /// Text color.
    pub color: Hsla,
    /// Letter spacing in logical pixels.
    pub letter_spacing: f32,
}

/// One painted line of text captured for the UI lab (Patch 52).
#[derive(Clone, Debug)]
pub struct LabLine {
    /// Logical-pixel x origin.
    pub x: f32,
    /// Logical-pixel baseline y (rounded to device pixels as glyphs paint).
    pub baseline: f32,
    /// Shaped line width in logical pixels.
    pub width: f32,
    /// Line text when painted as a `ShapedLine` or `WrappedLine`.
    pub text: Option<SharedString>,
}

/// Per-window box and line recorder active when `Window::lab_record(true)` is set.
#[derive(Default)]
pub(crate) struct LabRecorder {
    pub(crate) boxes: Vec<LabBox>,
    pub(crate) stack: Vec<usize>,
    pub(crate) done: Vec<LabBox>,
    pub(crate) lines: Vec<LabLine>,
    pub(crate) lines_done: Vec<LabLine>,
}

/// Platform prompt or external side-effect captured while `App::lab_stand_ins(true)` is active.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LabPrompt {
    /// Open-file/folder dialog request.
    Paths {
        /// Files may be picked.
        files: bool,
        /// Directories may be picked.
        directories: bool,
        /// Multiple items may be picked.
        multiple: bool,
    },
    /// Save-file dialog request.
    NewPath {
        /// Initial directory.
        directory: PathBuf,
        /// Optional suggested filename.
        suggested_name: Option<String>,
    },
    /// Native message box (`Window::prompt`) request.
    Message {
        /// Prompt level name (`Info`, `Warning`, `Critical`).
        level: String,
        /// Primary message text.
        message: String,
        /// Optional secondary detail text.
        detail: Option<String>,
        /// Button labels.
        answers: Vec<String>,
    },
    /// Side-effect held back (`open_url`, `reveal_path`, app-defined hooks).
    Held {
        /// Side-effect name.
        what: String,
        /// Associated target/detail string.
        detail: String,
    },
}

/// In-memory clipboard and queued dialog answers for headless runs (Patch 103).
#[derive(Default)]
pub(crate) struct LabStandIns {
    pub(crate) clipboard: Option<ClipboardItem>,
    pub(crate) paths: VecDeque<Option<Vec<PathBuf>>>,
    pub(crate) new_paths: VecDeque<Option<PathBuf>>,
    pub(crate) messages: VecDeque<Option<usize>>,
    pub(crate) asked: Vec<LabPrompt>,
}
