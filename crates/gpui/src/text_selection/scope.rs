use std::collections::BTreeMap;
use std::ops::Range;

use crate::{Bounds, Hsla, Pixels, Point, SharedString, TextLayout};

use super::{Copies, Join, Part, Selection};

/// Pieces with their own key (rows of a virtual list) sort after the numbered
/// ones and keep their text while scrolled away.
pub(crate) const KEYED: u64 = 1 << 40;

/// Pieces a virtual-list [`super::Row`] can hold.
pub(crate) const ROW_SPAN: u64 = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) struct Pos {
    pub(crate) key: u64,
    pub(crate) offset: usize,
}

pub(crate) struct Placed {
    pub(crate) text: SharedString,
    pub(crate) join: Join,
    pub(crate) bounds: Bounds<Pixels>,
    /// What of it shows within the clip it was laid out in.
    pub(crate) shown: Bounds<Pixels>,
    pub(crate) layout: TextLayout,
    /// The virtual-list row it was laid out in.
    pub(crate) row: Option<u64>,
}

/// One region's pieces and active selection.
#[derive(Default)]
pub struct Scope {
    pub(crate) color: Hsla,
    pub(crate) next: u64,
    pub(crate) placed: BTreeMap<u64, Placed>,
    pub(crate) kept: BTreeMap<u64, (SharedString, Join, Option<u64>)>,
    /// What parts of a piece copy as instead of what they show, by piece key.
    pub(crate) copies: BTreeMap<u64, Copies>,
    /// The piece-key ranges of each group as laid out, and its shared message id.
    pub(crate) groups: Vec<(Range<u64>, Option<u64>)>,
    /// The message selected whole via `select_group`, by its group id.
    pub(crate) whole: Option<u64>,
    pub(crate) anchor: Option<Pos>,
    pub(crate) head: Option<Pos>,
    pub(crate) dragging: bool,
    pub(crate) moved: bool,
    pub(crate) down_at: Point<Pixels>,
}

impl Scope {
    pub(crate) fn range(&self) -> Option<(Pos, Pos)> {
        let (a, h) = (self.anchor?, self.head?);
        (a != h).then(|| if a <= h { (a, h) } else { (h, a) })
    }

    pub(crate) fn selected_in(&self, key: u64, len: usize) -> Option<Range<usize>> {
        let (start, end) = self.range()?;
        if key < start.key || key > end.key {
            return None;
        }
        let from = if key == start.key {
            start.offset.min(len)
        } else {
            0
        };
        let to = if key == end.key {
            end.offset.min(len)
        } else {
            len
        };
        (from < to).then_some(from..to)
    }

    /// The text right under `at`, if any.
    pub(crate) fn hit_exact(&self, at: Point<Pixels>) -> Option<Pos> {
        self.placed
            .iter()
            .find(|(_, p)| p.shown.contains(&at))
            .map(|(key, p)| {
                let offset = p.layout.index_for_position(at).unwrap_or_else(|i| i);
                Pos {
                    key: *key,
                    offset: offset.min(p.text.len()),
                }
            })
    }

    pub(crate) fn hit(&self, at: Point<Pixels>) -> Option<Pos> {
        for (key, p) in &self.placed {
            if p.shown.contains(&at) {
                let offset = p.layout.index_for_position(at).unwrap_or_else(|i| i);
                return Some(Pos {
                    key: *key,
                    offset: offset.min(p.text.len()),
                });
            }
        }
        let mut best = None;
        for (key, p) in self.placed.iter().filter(|(_, p)| !p.shown.is_empty()) {
            if p.shown.top() <= at.y {
                if at.y < p.shown.bottom() && at.x < p.shown.left() {
                    return Some(Pos {
                        key: *key,
                        offset: 0,
                    });
                }
                best = Some(Pos {
                    key: *key,
                    offset: p.text.len(),
                });
            }
        }
        best.or_else(|| {
            self.placed.keys().next().map(|key| Pos {
                key: *key,
                offset: 0,
            })
        })
    }

    pub(crate) fn texts(&self) -> BTreeMap<u64, (SharedString, Join, Option<Bounds<Pixels>>)> {
        let mut all: BTreeMap<u64, (SharedString, Join, Option<Bounds<Pixels>>)> = self
            .kept
            .iter()
            .map(|(k, (t, j, _))| (*k, (t.clone(), *j, None)))
            .collect();
        for (key, p) in &self.placed {
            all.insert(*key, (p.text.clone(), p.join, Some(p.bounds)));
        }
        all
    }

    pub(crate) fn selected_text(&self) -> Option<String> {
        let (start, end) = self.range()?;
        let mut out = String::new();
        let mut prev: Option<Bounds<Pixels>> = None;
        for (n, (key, (text, join, bounds))) in
            self.texts().range(start.key..=end.key).enumerate()
        {
            let from = if *key == start.key {
                start.offset.min(text.len())
            } else {
                0
            };
            let to = if *key == end.key {
                end.offset.min(text.len())
            } else {
                text.len()
            };
            let chunk = copied(text, from, to, self.copies.get(key));
            if n > 0 {
                let same_line = matches!(
                    (prev, bounds),
                    (Some(a), Some(b)) if a.top() < b.bottom() && b.top() < a.bottom()
                );
                out.push_str(match join {
                    Join::Line => "\n",
                    Join::Space => " ",
                    Join::Nothing => "",
                    Join::Auto if same_line => " ",
                    Join::Auto => "\n",
                });
            }
            out.push_str(&chunk);
            prev = *bounds;
        }
        Some(out)
    }

    pub(crate) fn snapshot(&self) -> Option<Selection> {
        let (start, end) = self.range()?;
        let text = self.selected_text().filter(|t| !t.is_empty())?;
        let mut parts = Vec::new();
        for (key, (shown, _, _)) in self.texts().range(start.key..=end.key) {
            let Some(range) = self.selected_in(*key, shown.len()) else {
                continue;
            };
            let placed = self.placed.get(key);
            let row = placed
                .map(|p| p.row)
                .or_else(|| self.kept.get(key).map(|k| k.2))
                .flatten();
            parts.push(Part {
                key: *key,
                row,
                text: shown.clone(),
                bounds: placed.and_then(|p| marked(p, range.clone())),
                range,
            });
        }
        let bounds = parts
            .iter()
            .filter_map(|p| p.bounds)
            .reduce(|a, b| a.union(&b));
        let message = |key: u64| {
            self.groups
                .iter()
                .filter(|(g, id)| id.is_some() && g.contains(&key))
                .min_by_key(|(g, _)| g.end - g.start)
                .and_then(|(_, id)| *id)
        };
        let group = message(start.key).filter(|id| message(end.key) == Some(*id));
        Some(Selection {
            text,
            group,
            parts,
            bounds,
        })
    }

    pub(crate) fn word(&self, pos: Pos) -> (Pos, Pos) {
        let Some(p) = self.placed.get(&pos.key) else {
            return (pos, pos);
        };
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let text = p.text.as_ref();
        let at = pos.offset.min(text.len());
        let start = text[..at]
            .char_indices()
            .rev()
            .take_while(|(_, c)| is_word(*c))
            .last()
            .map_or(at, |(i, _)| i);
        let end = text[at..]
            .char_indices()
            .take_while(|(_, c)| is_word(*c))
            .last()
            .map_or(at, |(i, c)| at + i + c.len_utf8());
        (
            Pos {
                key: pos.key,
                offset: start,
            },
            Pos {
                key: pos.key,
                offset: end,
            },
        )
    }

    /// The paragraph around `pos`: the piece and neighbours joined by spaces.
    pub(crate) fn paragraph(&self, pos: Pos) -> (Pos, Pos) {
        let texts = self.texts();
        let mut first = pos.key;
        while texts
            .get(&first)
            .is_some_and(|(_, j, _)| *j == Join::Space)
        {
            match texts.range(..first).next_back() {
                Some((k, _)) => first = *k,
                None => break,
            }
        }
        let mut last = pos.key;
        while let Some((k, (_, j, _))) = texts.range(last + 1..).next() {
            if *j != Join::Space {
                break;
            }
            last = *k;
        }
        let len = texts.get(&last).map_or(0, |(t, _, _)| t.len());
        (
            Pos {
                key: first,
                offset: 0,
            },
            Pos {
                key: last,
                offset: len,
            },
        )
    }
}

/// `text[from..to]` as it copies: a range with its own copy text gives that
/// whole when any of it is selected.
pub(crate) fn copied(text: &str, from: usize, to: usize, copies: Option<&Copies>) -> String {
    let Some(copies) = copies else {
        return text.get(from..to).unwrap_or_default().to_string();
    };
    let mut out = String::new();
    let mut at = from;
    for (range, source) in copies.iter().filter(|(r, _)| r.start < to && r.end > from) {
        out.push_str(text.get(at..range.start.max(at)).unwrap_or_default());
        out.push_str(source);
        at = range.end.min(to).max(at);
    }
    out.push_str(text.get(at..to).unwrap_or_default());
    out
}

/// Where `range` of a laid-out piece shows in window pixels.
fn marked(p: &Placed, range: Range<usize>) -> Option<Bounds<Pixels>> {
    let (from, to) = (
        p.layout.position_for_index(range.start)?,
        p.layout.position_for_index(range.end)?,
    );
    let line = p.layout.line_height();
    let marked = if from.y == to.y {
        Bounds::from_corners(from, Point::new(to.x, to.y + line))
    } else {
        // Ending at a line's start takes nothing of that line.
        let bottom = if to.x <= p.bounds.left() {
            to.y
        } else {
            to.y + line
        };
        Bounds::from_corners(
            Point::new(p.bounds.left(), from.y),
            Point::new(p.bounds.right(), bottom),
        )
    };
    let shown = marked.intersect(&p.shown);
    (!shown.is_empty()).then_some(shown)
}
