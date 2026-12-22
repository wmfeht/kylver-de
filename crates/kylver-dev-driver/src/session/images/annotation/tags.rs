// SPDX-License-Identifier: MIT

use image::{Rgba, RgbaImage, imageops};
use kylver_shell_core::BarEdge;

type Rect = [u32; 4];

const ACCENT: Rgba<u8> = Rgba([255, 198, 28, 255]);
const INK: Rgba<u8> = Rgba([17, 22, 37, 255]);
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

fn borders([x, y, w, h]: Rect) -> [Rect; 4] {
    [
        [x, y, w, 1],
        [x, y + h - 1, w, 1],
        [x, y, 1, h],
        [x + w - 1, y, 1, h],
    ]
}

fn fill(image: &mut RgbaImage, [x, y, w, h]: Rect) {
    for py in y..y + h {
        for px in x..x + w {
            image.put_pixel(px, py, ACCENT);
        }
    }
}

pub(super) fn outline(image: &mut RgbaImage, bounds: Rect) {
    for edge in borders(bounds) {
        fill(image, edge);
    }
}

pub(super) struct Tag {
    text: String,
    bounds: Rect,
    leader: Rect,
}

impl Tag {
    pub(super) fn draw(self, image: &mut RgbaImage) -> Rect {
        fill(image, self.leader);
        fill(image, self.bounds);
        let [left, top, ..] = self.bounds;
        for (i, digit) in self.text.bytes().enumerate() {
            let bits = DIGITS[(digit - b'0') as usize];
            for row in 0..10 {
                for col in 0..6 {
                    if bits & (1 << (14 - (row / 2 * 3 + col / 2))) != 0 {
                        image.put_pixel(left + 2 + i as u32 * 8 + col, top + 2 + row, INK);
                    }
                }
            }
        }
        self.bounds
    }
}

#[derive(Clone, Copy)]
enum Side {
    Above,
    Below,
    Left,
    Right,
}

impl Side {
    // Use the same placement search along horizontal and vertical edges.
    fn orient(self, [x, y, w, h]: Rect) -> Rect {
        match self {
            Self::Above | Self::Below => [x, y, w, h],
            Self::Left | Self::Right => [y, x, h, w],
        }
    }

    fn track(
        self,
        target: Rect,
        canvas: [u32; 2],
        size: [u32; 2],
        gap: u32,
        strip: bool,
    ) -> Option<Track> {
        let [x, y, w, h] = self.orient(target);
        let [max_x, max_y, width, height] = self.orient([canvas[0], canvas[1], size[0], size[1]]);
        let (top, line_y, length) = match self {
            Self::Above | Self::Left => (y.checked_sub(gap + height)?, y - gap, gap),
            _ if strip => (max_y + gap, y + h, max_y + gap - (y + h)),
            _ if y + h + gap + height <= max_y => (y + h + gap, y + h, gap),
            _ => return None,
        };
        Some(Track {
            side: self,
            anchors: x..x + w,
            last: max_x.checked_sub(width)?,
            label: [0, top, width, height],
            line: [0, line_y, 1, length],
        })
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
        let span = self.anchors.end - first - 1;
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

fn touches([x, y, w, h]: Rect, [a, b, u, v]: Rect) -> bool {
    x <= a + u && a <= x + w && y <= b + v && b <= y + h
}

pub(super) struct Layout {
    content: [u32; 2],
    rendered: [u32; 2],
    occupied: Vec<Rect>,
    strip: Option<Side>,
}

impl Layout {
    pub(super) fn new(content: [u32; 2], bar: Option<BarEdge>) -> Self {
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

    pub(super) fn reserve(&mut self, bounds: Rect, key: Option<&str>) {
        // The transparent dismiss layer sits behind the entire panel.
        if key == Some("luau-panel-backdrop") {
            self.occupied.extend(borders(bounds));
        } else {
            self.occupied.push(bounds);
        }
    }

    fn search(&self, target: Rect, size: [u32; 2]) -> Option<(Rect, Rect)> {
        let [_, _, w, h] = target;
        let sides: &[Side] = match &self.strip {
            Some(side) => std::slice::from_ref(side),
            // Keep the space above icon buttons clear for section headings.
            None if w.abs_diff(h) <= w.min(h) / 2 => {
                &[Side::Left, Side::Right, Side::Above, Side::Below]
            }
            None => &[Side::Above, Side::Below, Side::Left, Side::Right],
        };
        for gap in [4, 2] {
            for &side in sides {
                let Some(track) = side.track(target, self.content, size, gap, self.strip.is_some())
                else {
                    continue;
                };
                let placement = track.positions().find(|&(tag, leader)| {
                    self.occupied.iter().all(|&zone| {
                        !touches(zone, tag) && (zone == target || !touches(zone, leader))
                    })
                });
                if placement.is_some() {
                    return placement;
                }
            }
        }
        None
    }

    pub(super) fn place(&mut self, target: Rect, number: usize) -> Option<Tag> {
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

    pub(super) fn extend(&self, image: &mut RgbaImage) -> bool {
        if self.content == self.rendered {
            return false;
        }
        let mut output = RgbaImage::from_pixel(self.rendered[0], self.rendered[1], INK);
        imageops::replace(&mut output, image, 0, 0);
        *image = output;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_avoid_blocked_edges_at_all_orientations() {
        let target = [30, 30, 32, 32];
        let neighbors = [
            [0, 0, 92, 30],
            [0, 62, 92, 30],
            [0, 30, 30, 32],
            [62, 30, 30, 32],
        ];
        for free in 0..=neighbors.len() {
            let mut layout = Layout::new([92, 92], None);
            layout.reserve(target, None);
            for (i, &rect) in neighbors.iter().enumerate() {
                if i != free {
                    layout.reserve(rect, None);
                }
            }
            let zones = layout.occupied.clone();
            let tag = layout.place(target, 128);
            if free == neighbors.len() {
                assert!(tag.is_none());
                continue;
            }
            let tag = tag.expect("free side");
            assert_eq!(&tag.bounds[2..], &[26, 14]);
            assert!(touches(tag.leader, tag.bounds));
            assert!(touches(tag.leader, target));
            for zone in zones {
                assert!(!touches(tag.bounds, zone));
                assert!(zone == target || !touches(tag.leader, zone));
            }
            assert!(touches(tag.bounds, neighbors[free]));
        }
    }

    #[test]
    fn tags_reserve_full_background_and_leader_on_dense_bar() {
        let mut layout = Layout::new([58, 12], Some(BarEdge::Top));
        let zones = [
            [0, 0, 10, 12],
            [10, 0, 6, 12],
            [16, 0, 10, 12],
            [36, 0, 22, 12],
        ];
        for bounds in zones {
            layout.reserve(bounds, None);
        }
        let one = layout.place(zones[0], 1).expect("left edge");
        assert_eq!(one.bounds, [0, 16, 10, 14]);
        assert!(layout.place(zones[1], 2).is_none());
        let three = layout.place(zones[2], 3).expect("third");
        let big = layout.place(zones[3], 128).expect("right edge");
        assert_eq!(big.bounds, [32, 16, 26, 14]);
        assert!(!touches(one.bounds, three.bounds));
        assert!(!touches(big.bounds, three.bounds));
        assert!(!touches(three.leader, big.bounds));
        assert_eq!(layout.rendered, [58, 32]);
    }

    #[test]
    fn tags_never_route_through_an_unmarked_control() {
        let mut layout = Layout::new([60, 30], Some(BarEdge::Bottom));
        let target = [0, 0, 60, 15];
        layout.reserve(target, Some("target"));
        layout.reserve([0, 18, 60, 4], None);
        assert!(layout.place(target, 1).is_none());
        assert_eq!(layout.rendered, layout.content);
    }
}
