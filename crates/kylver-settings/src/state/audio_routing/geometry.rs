// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_services::AudioStreamDirection;

pub const WIRE_DRAG_THRESHOLD_PX: f32 = 4.0;
pub const DEVICE_SNAP_MARGIN_PX: f32 = 12.0;

#[derive(Clone, Copy, Debug, Default)]
pub struct SocketPos {
    pub window: [f32; 2],
    pub local: [f32; 2],
}

#[derive(Clone, Debug, Default)]
pub struct AudioGraphGeometry {
    pub canvas_rect: [f32; 4],
    pub device_cards: BTreeMap<u32, [f32; 4]>,
    pub device_sockets: BTreeMap<u32, SocketPos>,
    pub app_sockets: BTreeMap<(u32, AudioStreamDirection), SocketPos>,
}

impl AudioGraphGeometry {
    pub fn record_canvas_rect(&mut self, rect: [f32; 4]) -> (bool, bool) {
        let was_unset = self.canvas_rect[2] <= 1.0;
        let size_changed = was_unset
            || (self.canvas_rect[2] - rect[2]).abs() > 0.5
            || (self.canvas_rect[3] - rect[3]).abs() > 0.5;
        let reflow_changed = !was_unset && size_changed;
        self.canvas_rect = rect;
        (size_changed, reflow_changed)
    }

    pub fn record_device_card(&mut self, device_id: u32, rect: [f32; 4]) {
        self.device_cards.insert(device_id, rect);
    }

    pub fn record_device_socket(&mut self, device_id: u32, center_window: [f32; 2]) -> bool {
        let pos = SocketPos {
            window: center_window,
            local: self.to_canvas_local(center_window),
        };
        upsert_socket(&mut self.device_sockets, device_id, pos)
    }

    pub fn record_app_socket(
        &mut self,
        stream_id: u32,
        direction: AudioStreamDirection,
        center_window: [f32; 2],
    ) -> bool {
        let pos = SocketPos {
            window: center_window,
            local: self.to_canvas_local(center_window),
        };
        upsert_socket(&mut self.app_sockets, (stream_id, direction), pos)
    }

    #[must_use]
    pub fn device_socket_local(&self, device_id: u32) -> Option<[f32; 2]> {
        self.device_sockets
            .get(&device_id)
            .map(|p| self.to_canvas_local(p.window))
    }

    #[must_use]
    pub fn app_socket_local(
        &self,
        stream_id: u32,
        direction: AudioStreamDirection,
    ) -> Option<[f32; 2]> {
        self.app_sockets
            .get(&(stream_id, direction))
            .map(|p| self.to_canvas_local(p.window))
    }

    #[must_use]
    pub fn to_canvas_local(&self, pt: [f32; 2]) -> [f32; 2] {
        [pt[0] - self.canvas_rect[0], pt[1] - self.canvas_rect[1]]
    }

    #[must_use]
    pub fn resolve_snap_target(
        &self,
        pointer_window: [f32; 2],
        compatible_device_ids: &[u32],
        exclude_device_id: Option<u32>,
    ) -> Option<u32> {
        let mut best = SnapCandidate::default();
        for &dev_id in compatible_device_ids {
            if Some(dev_id) == exclude_device_id {
                continue;
            }
            if let Some(hit) = self
                .device_cards
                .get(&dev_id)
                .and_then(|&rect| hit_card_with_margin(rect, pointer_window))
            {
                best.consider(dev_id, hit);
            }
        }
        best.winner()
    }
}

#[derive(Default)]
struct SnapCandidate {
    best: Option<(bool, f32, u32)>,
    tied: bool,
}

impl SnapCandidate {
    fn consider(&mut self, dev_id: u32, hit: (bool, f32)) {
        match self.best {
            None => {
                self.best = Some((hit.0, hit.1, dev_id));
                self.tied = false;
            }
            Some((best_direct, best_dist, _)) if is_better_hit(hit, (best_direct, best_dist)) => {
                self.best = Some((hit.0, hit.1, dev_id));
                self.tied = false;
            }
            Some((best_direct, best_dist, _)) if is_tied_hit(hit, (best_direct, best_dist)) => {
                self.tied = true;
            }
            Some(_) => {}
        }
    }

    fn winner(&self) -> Option<u32> {
        if self.tied {
            None
        } else {
            self.best.map(|(_, _, id)| id)
        }
    }
}

fn axis_distance(val: f32, start: f32, size: f32) -> f32 {
    if val < start {
        start - val
    } else if val > start + size {
        val - (start + size)
    } else {
        0.0
    }
}

fn hit_card_with_margin(rect: [f32; 4], pt: [f32; 2]) -> Option<(bool, f32)> {
    let [x, y, w, h] = rect;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let dx = axis_distance(pt[0], x, w);
    let dy = axis_distance(pt[1], y, h);
    if dx > DEVICE_SNAP_MARGIN_PX || dy > DEVICE_SNAP_MARGIN_PX {
        return None;
    }
    let direct = dx == 0.0 && dy == 0.0;
    let dist_sq = if direct {
        (pt[0] - (x + w * 0.5)).powi(2) + (pt[1] - (y + h * 0.5)).powi(2)
    } else {
        dx * dx + dy * dy
    };
    Some((direct, dist_sq))
}

fn is_better_hit(cand: (bool, f32), best: (bool, f32)) -> bool {
    (cand.0 && !best.0) || (cand.0 == best.0 && cand.1 + 0.25 < best.1)
}

fn is_tied_hit(cand: (bool, f32), best: (bool, f32)) -> bool {
    cand.0 == best.0 && (cand.1 - best.1).abs() <= 0.25
}

pub(super) fn points_close(a: [f32; 2], b: [f32; 2]) -> bool {
    (a[0] - b[0]).abs() < 0.5 && (a[1] - b[1]).abs() < 0.5
}

fn upsert_socket<K: Ord>(map: &mut BTreeMap<K, SocketPos>, key: K, next: SocketPos) -> bool {
    let moved = map
        .get(&key)
        .is_none_or(|prev| !points_close(prev.local, next.local));
    map.insert(key, next);
    moved
}
