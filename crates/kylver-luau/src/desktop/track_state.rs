// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_core::desktop_widgets::animation::{
    Easing, RetargetConfig, RetargetRequest, RetargetedTrack, TrackEvalContext,
};
use kylver_core::desktop_widgets::color::{Channel, Rgba};
use kylver_core::desktop_widgets::mesh::{MeshGrid, MeshPoint};
use kylver_core::desktop_widgets::mesh_anim::{MeshTransitionMode, classify_mesh_transition};

use super::scene::{DesktopNode, DesktopNodeKind, DesktopScene};
use super::scene_paint::{DesktopPaint, EaseKind, TweenSpec};

#[derive(Debug, Clone, PartialEq)]
pub struct MeshTrack {
    pub from: MeshGrid,
    pub to: MeshGrid,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub easing: Easing,
    pub mode: MeshTransitionMode,
}

impl MeshTrack {
    fn is_settled(&self, reduced_motion: bool) -> bool {
        reduced_motion || self.duration_ms == 0 || self.mode == MeshTransitionMode::Snap
    }

    #[must_use]
    pub fn sample(&self, now_ms: u64, reduced_motion: bool) -> MeshGrid {
        if self.is_settled(reduced_motion) || now_ms >= self.deadline_ms() {
            return self.to.clone();
        }
        if now_ms <= self.start_ms {
            return self.from.clone();
        }
        let elapsed = now_ms.saturating_sub(self.start_ms);
        let eased = self
            .easing
            .sample_geometry(Channel(elapsed as f32 / self.duration_ms as f32));
        let inv = 1.0 - eased;
        let points = self
            .from
            .points()
            .iter()
            .zip(self.to.points().iter())
            .map(|(a, b)| {
                let color = a
                    .color
                    .to_premul_linear()
                    .lerp(b.color.to_premul_linear(), Channel(eased))
                    .to_srgba();
                MeshPoint::new(a.x * inv + b.x * eased, a.y * inv + b.y * eased, color)
            })
            .collect();
        MeshGrid::new(self.to.rows(), self.to.cols(), points).unwrap_or_else(|_| self.to.clone())
    }

    #[must_use]
    pub const fn deadline_ms(&self) -> u64 {
        self.start_ms.saturating_add(self.duration_ms)
    }
}

#[derive(Debug, Clone, Default)]
pub struct SceneTrackState {
    pub opacity: BTreeMap<String, RetargetedTrack>,
    pub meshes: BTreeMap<String, MeshTrack>,
}

struct SyncCtx {
    now_ms: u64,
    reduced_motion: bool,
    opacity: BTreeMap<String, RetargetedTrack>,
    meshes: BTreeMap<String, MeshTrack>,
}

struct MeshRetargetReq<'a> {
    target: MeshGrid,
    tween: &'a TweenSpec,
    now_ms: u64,
    reduced_motion: bool,
}

impl SceneTrackState {
    pub fn sync_scene(&mut self, scene: &DesktopScene, now_ms: u64, reduced_motion: bool) {
        let mut ctx = SyncCtx {
            now_ms,
            reduced_motion,
            opacity: BTreeMap::new(),
            meshes: BTreeMap::new(),
        };
        self.walk_node(&scene.root, &mut ctx);
        self.opacity = ctx.opacity;
        self.meshes = ctx.meshes;
    }

    #[must_use]
    pub fn sample_opacity(&self, node_key: &str, now_ms: u64, reduced_motion: bool) -> Option<f32> {
        self.opacity.get(node_key).map(|track| {
            track
                .sample(TrackEvalContext {
                    now_ms,
                    reduced_motion,
                    clock_discontinuity: false,
                })
                .value
        })
    }

    fn walk_node(&self, node: &DesktopNode, ctx: &mut SyncCtx) {
        if let Some(tween) = &node.tween {
            self.sync_node_tween(node, tween, ctx);
        }
        if let Some(children) = node_children(node) {
            for child in children {
                self.walk_node(child, ctx);
            }
        }
    }

    fn sync_node_tween(&self, node: &DesktopNode, tween: &TweenSpec, ctx: &mut SyncCtx) {
        let delay_ms = if ctx.reduced_motion {
            0
        } else {
            tween.delay_ms.round().max(0.0) as u64
        };
        let effective_start = ctx.now_ms.saturating_add(delay_ms);
        if tween.fields.iter().any(|f| f == "opacity") {
            let mut track = self
                .opacity
                .get(&node.key)
                .copied()
                .unwrap_or_else(|| RetargetedTrack::settled(node.opacity, effective_start));
            let target_changed = (node.opacity - track.target).abs() > 1e-6;
            if target_changed {
                let current = track
                    .sample(TrackEvalContext {
                        now_ms: ctx.now_ms,
                        reduced_motion: ctx.reduced_motion,
                        clock_discontinuity: false,
                    })
                    .value;
                track = RetargetedTrack::settled(current, ctx.now_ms);
                let req = RetargetRequest {
                    new_target: node.opacity,
                    now_ms: effective_start,
                    cfg: RetargetConfig {
                        duration_ms: tween.ms.round().max(0.0) as u64,
                        easing: to_core_easing(tween.ease),
                        reduced_motion: ctx.reduced_motion,
                    },
                };
                track.retarget(req);
            }
            ctx.opacity.insert(node.key.clone(), track);
        }
        if tween.fields.iter().any(|f| f == "fill.points")
            && let Some(target) = extract_node_mesh(node)
        {
            let req = MeshRetargetReq {
                target,
                tween,
                now_ms: ctx.now_ms,
                reduced_motion: ctx.reduced_motion,
            };
            let track = next_mesh_track(self.meshes.get(&node.key), req);
            ctx.meshes.insert(node.key.clone(), track);
        }
    }
}

fn next_mesh_track(prev: Option<&MeshTrack>, req: MeshRetargetReq<'_>) -> MeshTrack {
    let easing = to_core_easing(req.tween.ease);
    let duration_ms = req.tween.ms.round().max(0.0) as u64;
    let delay_ms = if req.reduced_motion {
        0
    } else {
        req.tween.delay_ms.round().max(0.0) as u64
    };
    let Some(existing) = prev else {
        return MeshTrack {
            from: req.target.clone(),
            to: req.target,
            start_ms: req.now_ms,
            duration_ms: 0,
            easing,
            mode: MeshTransitionMode::Interpolate,
        };
    };
    if grids_equal(&existing.to, &req.target) {
        return existing.clone();
    }
    let current = existing.sample(req.now_ms, req.reduced_motion);
    let mode = classify_mesh_transition(&current, &req.target, false);
    MeshTrack {
        from: current,
        to: req.target,
        start_ms: req.now_ms.saturating_add(delay_ms),
        duration_ms: if req.reduced_motion { 0 } else { duration_ms },
        easing,
        mode,
    }
}

fn grids_equal(a: &MeshGrid, b: &MeshGrid) -> bool {
    if !a.same_topology(b) {
        return false;
    }
    a.points().iter().zip(b.points().iter()).all(|(pa, pb)| {
        (pa.x - pb.x).abs() <= 1e-6
            && (pa.y - pb.y).abs() <= 1e-6
            && colors_equal(pa.color, pb.color)
    })
}

fn colors_equal(a: Rgba, b: Rgba) -> bool {
    (a.r - b.r).abs() <= 1e-4
        && (a.g - b.g).abs() <= 1e-4
        && (a.b - b.b).abs() <= 1e-4
        && (a.a - b.a).abs() <= 1e-4
}

fn to_core_easing(kind: EaseKind) -> Easing {
    match kind {
        EaseKind::Linear => Easing::Linear,
        EaseKind::EaseIn => Easing::EaseIn,
        EaseKind::EaseOut => Easing::EaseOut,
        EaseKind::EaseInOut => Easing::EaseInOut,
        EaseKind::Spring => Easing::Spring {
            stiffness: 420.0,
            damping: 34.0,
        },
    }
}

fn extract_node_mesh(node: &DesktopNode) -> Option<MeshGrid> {
    let fill = match &node.kind {
        DesktopNodeKind::Rect { fill, .. }
        | DesktopNodeKind::Circle { fill, .. }
        | DesktopNodeKind::Path { fill, .. }
        | DesktopNodeKind::Polyline { fill, .. } => fill.as_ref()?,
        _ => return None,
    };
    match fill {
        DesktopPaint::Mesh(grid) => Some(grid.clone()),
        _ => None,
    }
}

fn node_children(node: &DesktopNode) -> Option<&[DesktopNode]> {
    match &node.kind {
        DesktopNodeKind::Scene { children }
        | DesktopNodeKind::Group { children }
        | DesktopNodeKind::Row { children, .. }
        | DesktopNodeKind::Column { children, .. }
        | DesktopNodeKind::Stack { children, .. } => Some(children),
        _ => None,
    }
}
