//! A developer overlay that paints frame-time statistics directly into the
//! scene, bypassing layout, text, and view invalidation entirely (to avoid
//! infinitely triggering new frames).

use crate::{
    BorderStyle, Bounds, ContentMask, Corners, Edges, Hsla, Pixels, Quad, ScaledPixels, Scene,
    Size, point, rgba, size, transparent_black,
};
use gpui_scheduler::Instant;
use std::{collections::VecDeque, time::Duration};

#[allow(missing_docs)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum DebugFrameOverlayMode {
    #[default]
    Hidden,
    Minimal,
    Full,
}

impl DebugFrameOverlayMode {
    /// Returns the next mode in the Hidden -> Minimal -> Full cycle.
    pub fn next(self) -> Self {
        match self {
            Self::Hidden => Self::Minimal,
            Self::Minimal => Self::Full,
            Self::Full => Self::Hidden,
        }
    }
}

/// The number of most recent samples retained for percentile statistics.
const MAX_SAMPLES: usize = 1000;
/// Active window of recent present intervals used to compute live FPS.
const FPS_WINDOW_SAMPLES: usize = 30;
/// Present gaps longer than this indicate an idle period rather than a dropped frame.
const IDLE_GAP_THRESHOLD: Duration = Duration::from_millis(250);
const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_micros(16_667);
const DROPPED_FRAME_RATIO: f32 = 1.5;

const GLYPH_WIDTH: usize = 5;
const GLYPH_HEIGHT: usize = 7;
/// Glyph advance and line advance, in font cells.
const CHAR_ADVANCE: f32 = (GLYPH_WIDTH + 1) as f32;
const LINE_ADVANCE: f32 = (GLYPH_HEIGHT + 2) as f32;
/// Padding between the panel edge and the text, in font cells.
const PANEL_PADDING: f32 = 2.0;
/// Margin between the panel and the window corner, in font cells.
const PANEL_MARGIN: f32 = 4.0;
/// Side of one square font cell, in logical pixels.
const CELL_SIZE: f32 = 2.0;

fn text_color() -> Hsla {
    rgba(0x33ff33ff).into()
}

fn panel_color() -> Hsla {
    rgba(0x000000aa).into()
}

pub(crate) struct DebugFrameOverlay {
    mode: DebugFrameOverlayMode,
    draw_durations: VecDeque<Duration>,
    present_intervals: VecDeque<Duration>,
    last_present_at: Option<Instant>,
    last_refresh_interval: Option<Duration>,
    dropped_frame_count: u64,
    total_frame_count: u64,
}

impl DebugFrameOverlay {
    pub(crate) fn new() -> Self {
        Self {
            mode: DebugFrameOverlayMode::default(),
            draw_durations: VecDeque::new(),
            present_intervals: VecDeque::new(),
            last_present_at: None,
            last_refresh_interval: None,
            dropped_frame_count: 0,
            total_frame_count: 0,
        }
    }

    pub(crate) fn mode(&self) -> DebugFrameOverlayMode {
        self.mode
    }

    pub(crate) fn set_mode(&mut self, mode: DebugFrameOverlayMode) {
        self.mode = mode;
    }

    /// Clears the rolling frame-time and present-interval samples, restarting the
    /// percentile window and dropped-frame count. The total frame count is left untouched.
    pub(crate) fn reset_stats(&mut self) {
        self.draw_durations.clear();
        self.present_intervals.clear();
        self.last_present_at = None;
        self.dropped_frame_count = 0;
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.mode != DebugFrameOverlayMode::Hidden
    }

    pub(crate) fn record_draw(
        &mut self,
        draw_duration: Duration,
        refresh_interval: Option<Duration>,
    ) {
        self.total_frame_count += 1;
        if refresh_interval.is_some() {
            self.last_refresh_interval = refresh_interval;
        }
        if self.draw_durations.len() >= MAX_SAMPLES {
            self.draw_durations.pop_front();
        }
        self.draw_durations.push_back(draw_duration);
    }

    pub(crate) fn record_present(&mut self, now: Instant) {
        if let Some(prev) = self.last_present_at {
            let dt = now.saturating_duration_since(prev);
            if !dt.is_zero() && dt <= IDLE_GAP_THRESHOLD {
                if self.present_intervals.len() >= MAX_SAMPLES {
                    self.present_intervals.pop_front();
                }
                self.present_intervals.push_back(dt);
                let refresh = self
                    .last_refresh_interval
                    .unwrap_or(DEFAULT_REFRESH_INTERVAL);
                if dt > refresh.mul_f32(DROPPED_FRAME_RATIO) {
                    self.dropped_frame_count += 1;
                }
            }
        }
        self.last_present_at = Some(now);
    }

    #[cfg(test)]
    pub(crate) fn record_frame(&mut self, draw_duration: Duration) {
        self.record_draw(draw_duration, None);
    }

    #[cfg(test)]
    pub(crate) fn record_frame_at(
        &mut self,
        draw_duration: Duration,
        now: Instant,
        refresh_interval: Option<Duration>,
    ) {
        self.record_draw(draw_duration, refresh_interval);
        self.record_present(now);
    }

    pub(crate) fn paint(&self, scene: &mut Scene, viewport_size: Size<Pixels>, scale_factor: f32) {
        if !self.is_enabled() {
            return;
        }

        let lines = self.lines();
        let max_line_chars = lines.iter().map(|line| line.len()).max().unwrap_or(0);
        // Ensure at least one physical pixel per cell so the text stays legible
        // at fractional downscale factors.
        let cell = (CELL_SIZE * scale_factor).max(1.0);

        let panel_width = cell * (max_line_chars as f32 * CHAR_ADVANCE + 2.0 * PANEL_PADDING);
        let panel_height = cell * (lines.len() as f32 * LINE_ADVANCE + 2.0 * PANEL_PADDING);
        let viewport = viewport_size.scale(scale_factor);
        let panel_left = viewport.width.0 - panel_width - cell * PANEL_MARGIN;
        let panel_top = cell * PANEL_MARGIN;

        let content_mask = ContentMask {
            bounds: Bounds {
                origin: point(ScaledPixels(0.), ScaledPixels(0.)),
                size: viewport,
            },
        };

        scene.insert_primitive(solid_quad(
            scaled_bounds(panel_left, panel_top, panel_width, panel_height),
            &content_mask,
            panel_color(),
        ));

        let text_color = text_color();
        for (line_index, line) in lines.iter().enumerate() {
            let line_top = panel_top + cell * (PANEL_PADDING + line_index as f32 * LINE_ADVANCE);
            for (char_index, character) in line.chars().enumerate() {
                let Some(rows) = glyph(character) else {
                    continue;
                };
                let glyph_left =
                    panel_left + cell * (PANEL_PADDING + char_index as f32 * CHAR_ADVANCE);
                paint_glyph(scene, rows, glyph_left, line_top, cell, &content_mask, text_color);
            }
        }
    }

    fn live_fps(&self) -> Option<f32> {
        let len = self.present_intervals.len();
        if len == 0 {
            return None;
        }
        let count = len.min(FPS_WINDOW_SAMPLES);
        let total: Duration = self.present_intervals.iter().rev().take(count).copied().sum();
        let secs = total.as_secs_f32();
        (secs > 0.0).then(|| count as f32 / secs)
    }

    fn lines(&self) -> Vec<String> {
        let current_draw = self.draw_durations.back().copied();
        match self.mode {
            DebugFrameOverlayMode::Hidden => Vec::new(),
            DebugFrameOverlayMode::Minimal => vec![format_ms(current_draw)],
            DebugFrameOverlayMode::Full => {
                let draw = Percentiles::from_samples(&self.draw_durations);
                let dt = Percentiles::from_samples(&self.present_intervals);
                let current_dt = self.present_intervals.back().copied();
                let frames = format_count(self.total_frame_count);
                let dropped = format_count(self.dropped_frame_count);
                vec![
                    format!("FPS {}  DT {}", format_fps(self.live_fps()), format_ms(current_dt)),
                    format!(
                        "DRAW CUR {}  MAX {}",
                        format_ms_short(current_draw),
                        format_ms_short(draw.max)
                    ),
                    format!(
                        "DRAW P50 {} P95 {} P99 {}",
                        format_ms_short(draw.p50),
                        format_ms_short(draw.p95),
                        format_ms_short(draw.p99)
                    ),
                    format!(
                        "DT   P50 {} P95 {} P99 {}",
                        format_ms_short(dt.p50),
                        format_ms_short(dt.p95),
                        format_ms_short(dt.p99)
                    ),
                    format!("DROP {dropped:>5}  FRAMES {frames:>5}"),
                ]
            }
        }
    }
}

struct Percentiles {
    p50: Option<Duration>,
    p95: Option<Duration>,
    p99: Option<Duration>,
    max: Option<Duration>,
}

impl Percentiles {
    fn from_samples(samples: &VecDeque<Duration>) -> Self {
        if samples.is_empty() {
            return Self {
                p50: None,
                p95: None,
                p99: None,
                max: None,
            };
        }
        let mut sorted: Vec<Duration> = samples.iter().copied().collect();
        sorted.sort_unstable();
        let pick = |numerator: usize| Some(sorted[(sorted.len() - 1) * numerator / 100]);
        Self {
            p50: pick(50),
            p95: pick(95),
            p99: pick(99),
            max: sorted.last().copied(),
        }
    }
}

fn paint_glyph(
    scene: &mut Scene,
    rows: [u8; GLYPH_HEIGHT],
    glyph_left: f32,
    line_top: f32,
    cell: f32,
    content_mask: &ContentMask<ScaledPixels>,
    color: Hsla,
) {
    for (row_index, row) in rows.iter().enumerate() {
        let row_top = line_top + cell * row_index as f32;
        let mut column = 0;
        while column < GLYPH_WIDTH {
            if row & (1 << (GLYPH_WIDTH - 1 - column)) == 0 {
                column += 1;
                continue;
            }
            let run_start = column;
            while column < GLYPH_WIDTH && row & (1 << (GLYPH_WIDTH - 1 - column)) != 0 {
                column += 1;
            }
            scene.insert_primitive(solid_quad(
                scaled_bounds(
                    glyph_left + cell * run_start as f32,
                    row_top,
                    cell * (column - run_start) as f32,
                    cell,
                ),
                content_mask,
                color,
            ));
        }
    }
}

fn format_count(count: u64) -> String {
    if count > 99_999 {
        "LOTS".to_string()
    } else {
        count.to_string()
    }
}

fn format_fps(fps: Option<f32>) -> String {
    match fps {
        Some(fps) => format!("{fps:>5.1}"),
        None => "   --".into(),
    }
}

/// Formats as `abc.d MS`, right-aligned in room for three integer digits and
/// one decimal (padded with spaces, not zeroes), so stacked readouts align.
fn format_ms(duration: Option<Duration>) -> String {
    match duration {
        Some(duration) => {
            let ms = duration.as_secs_f32() * 1000.0;
            format!("{ms:>5.1} MS")
        }
        None => "   -- MS".into(),
    }
}

fn format_ms_short(duration: Option<Duration>) -> String {
    match duration {
        Some(duration) => {
            let ms = duration.as_secs_f32() * 1000.0;
            format!("{ms:>5.1}")
        }
        None => "   --".into(),
    }
}

fn scaled_bounds(left: f32, top: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
    Bounds {
        origin: point(ScaledPixels(left), ScaledPixels(top)),
        size: size(ScaledPixels(width), ScaledPixels(height)),
    }
}

fn solid_quad(
    bounds: Bounds<ScaledPixels>,
    content_mask: &ContentMask<ScaledPixels>,
    color: Hsla,
) -> Quad {
    Quad {
        order: 0,
        border_style: BorderStyle::Solid,
        bounds,
        content_mask: *content_mask,
        background: color.into(),
        border_color: transparent_black(),
        corner_radii: Corners::default(),
        border_widths: Edges::default(),
        rounded_clip: 0,
        pad: 0,
    }
}

/// Returns the 5x7 bitmap for the given character, one `u8` of column bits per
/// row with the most significant of the 5 bits leftmost. Only the characters
/// used by the overlay's readouts are defined.
fn glyph(character: char) -> Option<[u8; GLYPH_HEIGHT]> {
    Some(match character {
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
        '3' => [
            0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        '.' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100,
        ],
        '-' => [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
        '%' => [
            0b11001, 0b11001, 0b00010, 0b00100, 0b01000, 0b10011, 0b10011,
        ],
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' => [
            0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'W' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001,
        ],
        'X' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character the readouts can produce must have a glyph, or it
    /// would silently render as blank space.
    #[test]
    fn all_rendered_characters_have_glyphs() {
        let mut overlay = DebugFrameOverlay::new();
        overlay.set_mode(DebugFrameOverlayMode::Full);
        let mut now = Instant::now();
        let refresh = Some(Duration::from_micros(6_061));

        let mut lines = Vec::new();
        for duration in [
            Duration::ZERO,
            Duration::from_micros(1),
            Duration::from_micros(8_333),
            Duration::from_millis(123),
            Duration::from_secs(2),
        ] {
            now += Duration::from_micros(6_061);
            overlay.record_frame_at(duration, now, refresh);
            lines.extend(overlay.lines());
        }
        // Counts beyond five digits render as "LOTS".
        overlay.total_frame_count = 100_000;
        overlay.dropped_frame_count = 100_000;
        lines.extend(overlay.lines());

        // An enabled overlay with no samples yet renders placeholders.
        let mut empty = DebugFrameOverlay::new();
        empty.set_mode(DebugFrameOverlayMode::Full);
        lines.extend(empty.lines());

        for line in lines {
            for character in line.chars() {
                assert!(
                    character == ' ' || glyph(character).is_some(),
                    "no glyph for {character:?} in line {line:?}"
                );
            }
        }
    }

    #[test]
    fn percentiles_fps_and_dropped_frames_are_reported() {
        let mut overlay = DebugFrameOverlay::new();
        overlay.set_mode(DebugFrameOverlayMode::Full);
        let mut now = Instant::now();
        let refresh = Some(Duration::from_micros(6_061));
        for ms in 1..=100 {
            let step = if ms == 50 {
                Duration::from_millis(15) // dropped frame (> 1.5 * 6.06ms)
            } else {
                Duration::from_micros(6_061)
            };
            now += step;
            overlay.record_frame_at(Duration::from_millis(ms), now, refresh);
        }
        let lines = overlay.lines();
        assert!(lines[0].starts_with("FPS 165.0  DT   6.1 MS"), "got {}", lines[0]);
        assert_eq!(lines[1], "DRAW CUR 100.0  MAX 100.0");
        assert_eq!(lines[2], "DRAW P50  50.0 P95  95.0 P99  99.0");
        assert!(lines[3].starts_with("DT   P50   6.1 P95   6.1"), "got {}", lines[3]);
        assert_eq!(lines[4], "DROP     1  FRAMES   100");
    }

    #[test]
    fn idle_gaps_do_not_count_as_dropped_frames_or_pollute_fps() {
        let mut overlay = DebugFrameOverlay::new();
        overlay.set_mode(DebugFrameOverlayMode::Full);
        let mut now = Instant::now();
        let refresh = Some(Duration::from_micros(6_061));
        overlay.record_frame_at(Duration::from_millis(1), now, refresh);
        now += Duration::from_millis(500);
        overlay.record_frame_at(Duration::from_millis(1), now, refresh);
        now += Duration::from_micros(6_061);
        overlay.record_frame_at(Duration::from_millis(1), now, refresh);

        assert_eq!(overlay.dropped_frame_count, 0);
        assert_eq!(overlay.present_intervals.len(), 1);
        assert!(overlay.lines()[0].starts_with("FPS 165.0"));
    }

    #[test]
    fn reset_clears_durations_intervals_and_drops_but_keeps_frame_count() {
        let mut overlay = DebugFrameOverlay::new();
        overlay.set_mode(DebugFrameOverlayMode::Full);
        let mut now = Instant::now();
        for _ in 0..10 {
            now += Duration::from_millis(30);
            overlay.record_frame_at(Duration::from_millis(10), now, Some(Duration::from_millis(10)));
        }
        assert!(overlay.dropped_frame_count > 0);
        overlay.reset_stats();
        let lines = overlay.lines();
        assert_eq!(lines[0], "FPS    --  DT    -- MS");
        assert_eq!(lines[1], "DRAW CUR    --  MAX    --");
        assert_eq!(lines[4], "DROP     0  FRAMES    10");
        overlay.record_frame(Duration::from_millis(20));
        let lines = overlay.lines();
        assert_eq!(lines[1], "DRAW CUR  20.0  MAX  20.0");
        assert_eq!(lines[4], "DROP     0  FRAMES    11");
    }

    #[test]
    fn frame_count_accumulates_across_mode_changes() {
        let mut overlay = DebugFrameOverlay::new();
        for _ in 0..3 {
            overlay.record_frame(Duration::from_millis(10));
        }
        overlay.set_mode(DebugFrameOverlayMode::Minimal);
        assert_eq!(overlay.lines(), vec![" 10.0 MS".to_string()]);
        overlay.set_mode(DebugFrameOverlayMode::Full);
        overlay.record_frame(Duration::from_millis(10));
        assert_eq!(overlay.lines()[4], "DROP     0  FRAMES     4");
        overlay.set_mode(DebugFrameOverlayMode::Hidden);
        overlay.record_frame(Duration::from_millis(10));
        overlay.set_mode(DebugFrameOverlayMode::Full);
        assert_eq!(overlay.lines()[4], "DROP     0  FRAMES     5");
    }

    #[test]
    fn frame_count_is_right_aligned_and_saturates() {
        let mut overlay = DebugFrameOverlay::new();
        overlay.set_mode(DebugFrameOverlayMode::Full);
        overlay.record_frame(Duration::from_millis(10));
        assert_eq!(overlay.lines()[4], "DROP     0  FRAMES     1");
        overlay.total_frame_count = 99_999;
        assert_eq!(overlay.lines()[4], "DROP     0  FRAMES 99999");
        overlay.total_frame_count = 100_000;
        assert_eq!(overlay.lines()[4], "DROP     0  FRAMES  LOTS");
    }

    #[test]
    fn toggling_on_shows_previous_frame_immediately() {
        let mut overlay = DebugFrameOverlay::new();
        overlay.record_frame(Duration::from_millis(10));
        overlay.set_mode(DebugFrameOverlayMode::Minimal);
        assert_eq!(overlay.lines(), vec![" 10.0 MS".to_string()]);
    }
}
