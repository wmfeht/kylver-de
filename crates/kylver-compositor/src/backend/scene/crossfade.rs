// SPDX-License-Identifier: MIT

//! Zero-copy resize crossfade snapshots and exposed grow-pad strip geometry.

use std::time::{Duration, Instant};

use kylver_core::{Rect, Size, WindowId};
use smithay::utils::{Physical, Rectangle};

use crate::{
    color_management::{surface_color_description, surface_color_representation},
    state::{ContentResizeAnchor, KylverState, window_geometry_offset},
    xwayland::ManagedWindow,
};

use super::{
    StageBSceneHost,
    types::{
        ActiveCrossfadeDraw, RESIZE_CROSSFADE_DURATION, StageBResizeCrossfade,
        StageBWindowSnapshot, SyncedSurfaceBuffers,
    },
};

/// Computes the ease-out opacity (`1.0 -> 0.0`) of the previous 1:1 texture during a resize
/// crossfade transition.
#[must_use]
pub fn crossfade_old_alpha(elapsed: Duration, duration: Duration) -> f32 {
    if duration.is_zero() || elapsed >= duration {
        return 0.0;
    }
    let t = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
    let remaining = 1.0 - t;
    remaining * remaining
}

/// Computes up to two non-overlapping exposed backdrop pad rectangles (`[right_strip, bottom_strip]`)
/// between the 1:1 committed client buffer size and the animated window clip rect.
///
/// Shrinking yields `[None, None]` (cropped cleanly with zero pad). Growing yields only the
/// exposed strip(s) outside the committed client pixels, preserving translucent terminal alpha
/// over the already-painted region while seamlessly filling growing edges with `surface.canvas`.
#[must_use]
pub fn compute_pad_strips(
    clip: Rectangle<i32, Physical>,
    committed: Size,
    pose_scale: f32,
) -> [Option<Rectangle<i32, Physical>>; 2] {
    let vis_w = clip.size.w.max(0);
    let vis_h = clip.size.h.max(0);
    if vis_w == 0 || vis_h == 0 {
        return [None, None];
    }
    if committed.width <= 0 || committed.height <= 0 {
        return [Some(clip), None];
    }

    let scale = f64::from(pose_scale.max(0.05));
    let cw = (f64::from(committed.width) * scale).round() as i32;
    let ch = (f64::from(committed.height) * scale).round() as i32;
    let covered_w = cw.clamp(0, vis_w);
    let covered_h = ch.clamp(0, vis_h);

    let right_strip = (vis_w > covered_w).then(|| {
        Rectangle::<i32, Physical>::new(
            (clip.loc.x + covered_w, clip.loc.y).into(),
            (vis_w - covered_w, vis_h).into(),
        )
    });
    let bottom_strip = (vis_h > covered_h && covered_w > 0).then(|| {
        Rectangle::<i32, Physical>::new(
            (clip.loc.x, clip.loc.y + covered_h).into(),
            (covered_w, vis_h - covered_h).into(),
        )
    });

    [right_strip, bottom_strip]
}

fn build_horizontal_pad_strip(
    content_rect: Rect,
    covered_w: f32,
    anchor_right: bool,
) -> Option<Rect> {
    let vis_w = content_rect.width;
    if vis_w <= covered_w + 0.5 {
        return None;
    }
    let strip_x = if anchor_right {
        content_rect.x
    } else {
        content_rect.x + covered_w
    };
    Some(Rect::new(
        strip_x,
        content_rect.y,
        vis_w - covered_w,
        content_rect.height,
    ))
}

fn build_vertical_pad_strip(
    content_rect: Rect,
    covered: (f32, f32),
    anchor: ContentResizeAnchor,
) -> Option<Rect> {
    let (covered_w, covered_h) = covered;
    if content_rect.height <= covered_h + 0.5 || covered_w <= 0.0 {
        return None;
    }
    let covered_x = if anchor.anchor_right {
        content_rect.x + (content_rect.width - covered_w)
    } else {
        content_rect.x
    };
    let strip_y = if anchor.anchor_bottom {
        content_rect.y
    } else {
        content_rect.y + covered_h
    };
    Some(Rect::new(
        covered_x,
        strip_y,
        covered_w,
        content_rect.height - covered_h,
    ))
}

/// Computes up to two non-overlapping exposed grow-pad rectangles in logical coordinates when the
/// committed client buffer is smaller than `content_rect`.
///
/// Honors [`ContentResizeAnchor`] so uncovered strips appear along the moving edge(s) (left/top
/// when bottom-right anchored during top/left edge resizes; right/bottom when top-left anchored).
pub(super) fn compute_logical_pad_strips(
    content_rect: Rect,
    committed: Size,
    anchor: ContentResizeAnchor,
) -> [Option<Rect>; 2] {
    if content_rect.width <= 0.0 || content_rect.height <= 0.0 {
        return [None, None];
    }
    if committed.width <= 0 || committed.height <= 0 {
        return [Some(content_rect), None];
    }

    let covered_w = (committed.width as f32).clamp(0.0, content_rect.width);
    let covered_h = (committed.height as f32).clamp(0.0, content_rect.height);

    [
        build_horizontal_pad_strip(content_rect, covered_w, anchor.anchor_right),
        build_vertical_pad_strip(content_rect, (covered_w, covered_h), anchor),
    ]
}

fn should_start_resize_crossfade(
    prev: &StageBWindowSnapshot,
    committed_size: Size,
    new_texture_key: kylver_gpu::SceneTextureKey,
) -> bool {
    let prev_valid = prev.committed_size.width > 0 && prev.committed_size.height > 0;
    let next_valid = committed_size.width > 0 && committed_size.height > 0;
    let resized = prev.committed_size != committed_size && prev.texture_key != new_texture_key;
    prev_valid && next_valid && resized
}

struct SnapshotUpdateCtx<'a> {
    state: &'a KylverState,
    synced: &'a SyncedSurfaceBuffers,
    now: Instant,
}

impl StageBSceneHost {
    fn maybe_start_crossfade(
        &mut self,
        win_id: WindowId,
        committed_size: Size,
        new_key_and_now: (kylver_gpu::SceneTextureKey, Instant),
    ) {
        let (new_key, now) = new_key_and_now;
        let Some(prev) = self.window_snapshots.get(&win_id) else {
            return;
        };
        if !should_start_resize_crossfade(prev, committed_size, new_key) {
            return;
        }
        self.crossfades.insert(
            win_id,
            StageBResizeCrossfade {
                old_texture_key: prev.texture_key,
                old_surface_size: prev.surface_size,
                old_src_uv: prev.src_uv,
                old_geo_offset: prev.geo_offset,
                old_color_desc: prev.color_desc,
                old_color_repr: prev.color_repr,
                old_is_10bit_buffer: prev.is_10bit_buffer,
                _held_buffer: prev.held_buffer.clone(),
                started_at: now,
                duration: RESIZE_CROSSFADE_DURATION,
            },
        );
    }

    fn update_single_window_snapshot(
        &mut self,
        win: &kylver_core::WindowState,
        ctx: &SnapshotUpdateCtx<'_>,
    ) {
        let Some(managed) = ctx.state.windows.get(&win.id) else {
            return;
        };
        let Some(wl_surface) = managed.wl_surface() else {
            return;
        };
        let Some(resolved) = ctx.synced.get(&wl_surface) else {
            return;
        };

        let matches_prev = self.window_snapshots.get(&win.id).is_some_and(|prev| {
            prev.commit == resolved.commit
                && prev.committed_size == win.committed_size
                && prev.texture_key == resolved.texture_key
        });
        if matches_prev {
            return;
        }

        self.maybe_start_crossfade(win.id, win.committed_size, (resolved.texture_key, ctx.now));

        let geo_offset = match managed {
            ManagedWindow::Wayland(_) => window_geometry_offset(&wl_surface),
            ManagedWindow::X11(_) => (0, 0).into(),
        };
        let color_desc = surface_color_description(&wl_surface);
        let color_repr = surface_color_representation(&wl_surface);
        let is_10bit_buffer = super::hdr_resolve::is_10bit_resolved_buffer(resolved);
        self.window_snapshots.insert(
            win.id,
            StageBWindowSnapshot {
                commit: resolved.commit,
                committed_size: win.committed_size,
                texture_key: resolved.texture_key,
                surface_size: resolved.surface_size,
                src_uv: resolved.src_uv,
                geo_offset,
                color_desc,
                color_repr,
                is_10bit_buffer,
                held_buffer: resolved.held_buffer.clone(),
            },
        );
    }

    pub(super) fn update_window_snapshots(
        &mut self,
        state: &KylverState,
        synced: &SyncedSurfaceBuffers,
        now: Instant,
    ) {
        let ctx = SnapshotUpdateCtx { state, synced, now };
        for win in state.core.windows_back_to_front() {
            self.update_single_window_snapshot(win, &ctx);
        }
    }

    pub(super) fn prune_expired_crossfades(&mut self, now: Instant) {
        self.crossfades.retain(|_, fade| {
            crossfade_old_alpha(
                now.saturating_duration_since(fade.started_at),
                fade.duration,
            ) > 0.001
        });
    }

    pub(super) fn active_crossfade(
        &mut self,
        win_id: WindowId,
        now: Instant,
    ) -> Option<ActiveCrossfadeDraw> {
        let alpha = {
            let fade = self.crossfades.get(&win_id)?;
            crossfade_old_alpha(
                now.saturating_duration_since(fade.started_at),
                fade.duration,
            )
        };
        if alpha <= 0.001 {
            self.crossfades.remove(&win_id);
            return None;
        }
        self.crossfades.get(&win_id).map(|f| ActiveCrossfadeDraw {
            texture_key: f.old_texture_key,
            surface_size: f.old_surface_size,
            src_uv: f.old_src_uv,
            geo_offset: f.old_geo_offset,
            color_desc: f.old_color_desc,
            color_repr: f.old_color_repr,
            is_10bit_buffer: f.old_is_10bit_buffer,
            alpha,
        })
    }
}
