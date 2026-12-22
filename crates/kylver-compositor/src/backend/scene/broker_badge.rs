// SPDX-License-Identifier: MIT

use kylver_core::{OutputId, Rect};
use kylver_gpu::SceneItem;

use crate::state::KylverState;

use super::quads::screen_pose;

// STOP strokes in badge-local coordinates, independent of fonts and shell textures.
const STOP: [[u8; 4]; 15] = [
    [37, 10, 12, 3],
    [37, 13, 3, 4],
    [37, 17, 12, 3],
    [46, 20, 3, 3],
    [37, 23, 12, 3],
    [53, 10, 13, 3],
    [58, 13, 3, 13],
    [70, 10, 13, 3],
    [70, 13, 3, 10],
    [80, 13, 3, 10],
    [70, 23, 13, 3],
    [87, 10, 12, 3],
    [87, 13, 3, 13],
    [96, 13, 3, 4],
    [90, 17, 9, 3],
];

pub(super) fn emit(
    items: &mut Vec<SceneItem<'_>>,
    state: &KylverState,
    output: OutputId,
    size: [f32; 2],
) {
    if !state.broker_activity || state.core.is_locked() {
        return;
    }
    let rect = state.broker_badge_rect(output, size);
    let scale = rect.width / 112.0;
    let mut fill = |xywh: [u8; 4], radius: f32, color| {
        let [x, y, w, h] = xywh.map(|value| f32::from(value) * scale);
        items.push(SceneItem::SolidRect {
            pose: screen_pose(Rect::new(rect.x + x, rect.y + y, w, h), 1.0),
            corner_radius_px: radius * scale,
            color,
            clip_rect: None,
            color_uniforms: None,
        });
    };
    let white = [1.0; 4];
    fill([0, 0, 112, 36], 12.0, white);
    fill([2, 2, 108, 32], 10.0, [0.50, 0.008, 0.025, 1.0]);
    fill([12, 10, 16, 16], 2.0, white);
    for stroke in STOP {
        fill(stroke, 0.0, white);
    }
}
