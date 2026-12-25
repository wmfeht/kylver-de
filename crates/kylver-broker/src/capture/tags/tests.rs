// SPDX-License-Identifier: MIT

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
        let mut zones = vec![target];
        for (i, &rect) in neighbors.iter().enumerate() {
            if i != free {
                layout.reserve(rect, None);
                zones.push(rect);
            }
        }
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
    assert_eq!(layout.rendered_size(), [58, 32]);
}

#[test]
fn tags_never_route_through_an_unmarked_control() {
    let mut layout = Layout::new([60, 30], Some(BarEdge::Bottom));
    let target = [0, 0, 60, 15];
    layout.reserve(target, Some("target"));
    layout.reserve([0, 18, 60, 4], None);
    assert!(layout.place(target, 1).is_none());
    assert_eq!(layout.rendered_size(), [60, 30]);
}

#[test]
fn tags_handle_multi_digit_extension_and_tiny_crops() {
    let mut tiny = Layout::new([8, 8], None);
    tiny.reserve([1, 1, 6, 6], None);
    assert!(tiny.place([1, 1, 6, 6], 1).is_none());

    let mut frame = RgbaFrame::from_pixel(60, 12, [0, 0, 0, 255]).expect("frame");
    let mut layout = Layout::new([60, 12], Some(BarEdge::Top));
    layout.reserve([2, 0, 30, 12], None);
    let tag = layout.place([2, 0, 30, 12], 42).expect("42");
    assert_eq!(&tag.bounds[2..], &[18, 14]);
    assert!(layout.extend(&mut frame));
    assert_eq!(frame.height(), 32);
    outline(&mut frame, [2, 0, 30, 12]);
    let drawn = tag.draw(&mut frame);
    assert_eq!(frame.get_pixel(drawn[0], drawn[1]), ACCENT);
    assert_eq!(frame.get_pixel(2, 0), ACCENT);
}
