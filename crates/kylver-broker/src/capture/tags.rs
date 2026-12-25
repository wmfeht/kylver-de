// SPDX-License-Identifier: MIT

use super::{Rect, RgbaFrame};

#[cfg(test)]
mod tests;

pub const ACCENT: [u8; 4] = [255, 198, 28, 255];
pub const INK: [u8; 4] = [17, 22, 37, 255];
const DIGITS: [u16; 10] = [
    0b111_101_101_101_111,
    0b010_110_010_010_111,
    0b111_001_111_100_111,
    0b111_001_111_001_111,
    0b101_101_111_001_001,
    0b111_100_111_001_111,
    0b111_100_111_101_111,
    0b111_001_001_001_001,
    0b111_101_111_101_111,
    0b111_101_111_001_111,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarEdge {
    Top,
    Bottom,
    Left,
    Right,
}

impl BarEdge {
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

pub fn borders([x, y, w, h]: Rect) -> [Rect; 4] {
    [
        [x, y, w, 1],
        [x, y + h.saturating_sub(1), w, 1],
        [x, y, 1, h],
        [x + w.saturating_sub(1), y, 1, h],
    ]
}

fn fill(image: &mut RgbaFrame, [x, y, w, h]: Rect) {
    let max_x = x.saturating_add(w).min(image.width());
    let max_y = y.saturating_add(h).min(image.height());
    for py in y..max_y {
        for px in x..max_x {
            image.put_pixel(px, py, ACCENT);
        }
    }
}

pub fn outline(image: &mut RgbaFrame, bounds: Rect) {
    if bounds[2] == 0 || bounds[3] == 0 {
        return;
    }
    for edge in borders(bounds) {
        fill(image, edge);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    pub text: String,
    pub bounds: Rect,
    pub leader: Rect,
}

impl Tag {
    pub fn draw(self, image: &mut RgbaFrame) -> Rect {
        fill(image, self.leader);
        fill(image, self.bounds);
        let [left, top, ..] = self.bounds;
        for (i, digit) in self.text.bytes().enumerate() {
            let bits = DIGITS[(digit - b'0') as usize];
            draw_digit(image, bits, [left + 2 + i as u32 * 8, top + 2]);
        }
        self.bounds
    }
}

fn draw_digit(image: &mut RgbaFrame, bits: u16, [origin_x, origin_y]: [u32; 2]) {
    for row in 0..10 {
        for col in 0..6 {
            if bits & (1 << (14 - (row / 2 * 3 + col / 2))) != 0 {
                image.put_pixel(origin_x + col, origin_y + row, INK);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Side {
    Above,
    Below,
    Left,
    Right,
}

struct TrackQuery {
    target: Rect,
    canvas: [u32; 2],
    size: [u32; 2],
    gap: u32,
    strip: bool,
}

struct EdgeSpan {
    y: u32,
    end_y: u32,
    max_y: u32,
    height: u32,
}

impl Side {
    // Use the same placement search along horizontal and vertical edges.
    fn orient(self, [x, y, w, h]: Rect) -> Rect {
        match self {
            Self::Above | Self::Below => [x, y, w, h],
            Self::Left | Self::Right => [y, x, h, w],
        }
    }

    fn track(self, query: &TrackQuery) -> Option<Track> {
        let [x, y, w, h] = self.orient(query.target);
        let [max_x, max_y, width, height] = self.orient([
            query.canvas[0],
            query.canvas[1],
            query.size[0],
            query.size[1],
        ]);
        let end_y = y.checked_add(h)?;
        let span = EdgeSpan {
            y,
            end_y,
            max_y,
            height,
        };
        let (top, line_y, length) = self.offset(&span, query)?;
        Some(Track {
            side: self,
            anchors: x..x.checked_add(w)?,
            last: max_x.checked_sub(width)?,
            label: [0, top, width, height],
            line: [0, line_y, 1, length],
        })
    }

    fn offset(self, span: &EdgeSpan, query: &TrackQuery) -> Option<(u32, u32, u32)> {
        let gap = query.gap;
        match self {
            Self::Above | Self::Left => {
                let top = span.y.checked_sub(gap.checked_add(span.height)?)?;
                Some((top, span.y - gap, gap))
            }
            _ if query.strip => {
                let top = span.max_y.checked_add(gap)?;
                let length = top.checked_sub(span.end_y)?;
                Some((top, span.end_y, length))
            }
            _ if span
                .end_y
                .checked_add(gap)
                .and_then(|v| v.checked_add(span.height))
                .is_some_and(|v| v <= span.max_y) =>
            {
                Some((span.end_y + gap, span.end_y, gap))
            }
            _ => None,
        }
    }
}

struct Track {
    side: Side,
    anchors: std::ops::Range<u32>,
    last: u32,
    label: Rect,
    line: Rect,
}

impl Track {
    fn positions(&self) -> impl Iterator<Item = (Rect, Rect)> + '_ {
        let [_, top, width, height] = self.label;
        let [_, line_y, _, length] = self.line;
        let first = self.anchors.start;
        let span = self.anchors.end.saturating_sub(first).saturating_sub(1);
        let center = first + span.div_ceil(2);
        let steps = span.clamp(1, 64);
        std::iter::once(center)
            .chain((0..=steps).map(move |i| first + i * span / steps))
            .map(move |anchor| {
                let left = anchor.saturating_sub(width / 2).min(self.last);
                let label = self.side.orient([left, top, width, height]);
                let leader = self.side.orient([anchor, line_y, 1, length]);
                (label, leader)
            })
    }
}

pub fn touches([x, y, w, h]: Rect, [a, b, u, v]: Rect) -> bool {
    x <= a.saturating_add(u)
        && a <= x.saturating_add(w)
        && y <= b.saturating_add(v)
        && b <= y.saturating_add(h)
}

pub struct Layout {
    content: [u32; 2],
    rendered: [u32; 2],
    occupied: Vec<Rect>,
    strip: Option<Side>,
}

impl Layout {
    pub fn new(content: [u32; 2], bar: Option<BarEdge>) -> Self {
        let strip = bar.map(|edge| {
            if edge.is_vertical() {
                Side::Right
            } else {
                Side::Below
            }
        });
        Self {
            content,
            rendered: content,
            occupied: Vec::new(),
            strip,
        }
    }

    pub const fn rendered_size(&self) -> [u32; 2] {
        self.rendered
    }

    pub fn reserve(&mut self, bounds: Rect, key: Option<&str>) {
        if bounds[2] == 0 || bounds[3] == 0 {
            return;
        }
        // The transparent dismiss layer sits behind the entire panel.
        if key == Some("luau-panel-backdrop") {
            self.occupied.extend(borders(bounds));
        } else {
            self.occupied.push(bounds);
        }
    }

    fn candidate_sides(&self, [_, _, w, h]: Rect) -> &[Side] {
        match &self.strip {
            Some(side) => std::slice::from_ref(side),
            // Keep the space above icon buttons clear for section headings.
            None if w.abs_diff(h) <= w.min(h) / 2 => {
                &[Side::Left, Side::Right, Side::Above, Side::Below]
            }
            None => &[Side::Above, Side::Below, Side::Left, Side::Right],
        }
    }

    fn fits(&self, target: Rect, tag: Rect, leader: Rect) -> bool {
        self.occupied
            .iter()
            .all(|&zone| !touches(zone, tag) && (zone == target || !touches(zone, leader)))
    }

    fn find_on_side(&self, side: Side, query: &TrackQuery) -> Option<(Rect, Rect)> {
        let track = side.track(query)?;
        track
            .positions()
            .find(|&(tag, leader)| self.fits(query.target, tag, leader))
    }

    fn search(&self, target: Rect, size: [u32; 2]) -> Option<(Rect, Rect)> {
        let sides = self.candidate_sides(target);
        for gap in [4, 2] {
            let query = TrackQuery {
                target,
                canvas: self.content,
                size,
                gap,
                strip: self.strip.is_some(),
            };
            if let Some(found) = sides
                .iter()
                .find_map(|&side| self.find_on_side(side, &query))
            {
                return Some(found);
            }
        }
        None
    }

    pub fn place(&mut self, target: Rect, number: usize) -> Option<Tag> {
        if target[2] == 0 || target[3] == 0 {
            return None;
        }
        let text = number.to_string();
        let size = [8 * text.len() as u32 + 2, 14];
        let (bounds, leader) = self.search(target, size)?;
        self.occupied.extend([bounds, leader]);
        if let Some(side) = self.strip {
            let axis = usize::from(matches!(side, Side::Below));
            self.rendered[axis] = self.rendered[axis].max(bounds[axis] + bounds[axis + 2] + 2);
        }
        Some(Tag {
            text,
            bounds,
            leader,
        })
    }

    pub fn extend(&self, image: &mut RgbaFrame) -> bool {
        if self.content == self.rendered {
            return false;
        }
        let Ok(mut output) = RgbaFrame::from_pixel(self.rendered[0], self.rendered[1], INK) else {
            return false;
        };
        output.blit(image, [0, 0]);
        *image = output;
        true
    }
}
