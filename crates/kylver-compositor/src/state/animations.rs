// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::{WindowDecorationContext, WindowId, WindowPose};
use kylver_tokens::ThemeSnapshot;

use crate::xwayland::ManagedWindow;

use super::KylverState;

struct DecorationSyncPass<'a> {
    snap: &'a ThemeSnapshot,
    theme_rev: u64,
    window_count: usize,
}

struct ModalHit {
    key: (i32, WindowId),
    hit: (WindowId, f32, f32),
}

struct HitPoint {
    x: f32,
    y: f32,
}

impl HitPoint {
    fn in_rect(&self, rect: kylver_core::Rect) -> bool {
        let inside_x = self.x >= rect.x && self.x < rect.x + rect.width;
        let inside_y = self.y >= rect.y && self.y < rect.y + rect.height;
        inside_x && inside_y
    }
}

impl KylverState {
    fn needs_decoration_resync(
        &self,
        scale_was_animating: bool,
        slide_state_changed: bool,
    ) -> bool {
        self.decorations_dirty
            || scale_was_animating
            || self.reconciler.is_scale_animating()
            || slide_state_changed
    }

    pub fn tick_animations(&mut self) -> bool {
        let _ = self.poll_session_lock();
        self.tick_animations_at(Instant::now())
    }

    fn flush_preferred_scale_sync(&mut self, pose_anim: bool, geom_changed: bool) {
        self.preferred_scale_sync_pending |= geom_changed;
        if pose_anim || self.is_scale_boost_blocked() {
            self.preferred_scale_sync_pending = true;
            return;
        }
        if std::mem::take(&mut self.preferred_scale_sync_pending) {
            self.sync_settled_window_preferred_scales();
        }
    }

    fn sync_after_reconcile(&mut self, geom_changed: bool, slide_state_changed: bool) {
        if slide_state_changed {
            self.sync_x11_hidden_states();
        }
        if geom_changed {
            self.sync_pointer_focus_if_changed(self.elapsed_ms());
        }
    }

    pub(crate) fn tick_animations_at(&mut self, now: Instant) -> bool {
        let dt = now.saturating_duration_since(self.last_tick).as_secs_f32();
        self.last_tick = now;
        let scale_was_animating = self.reconciler.is_scale_animating();
        let slide_was_active = self.reconciler.is_workspace_sliding();
        let prev_geom_rev = self.reconciler.geometry_revision();
        let snap = self.theme_store.snapshot();
        let pose_anim = self.reconciler.reconcile_with_animations(
            &self.core,
            dt,
            snap.tokens.motion.animations_enabled,
        );
        let geom_changed = self.reconciler.geometry_revision() != prev_geom_rev;
        if geom_changed && self.core.is_overview_active() {
            self.refresh_overview_hover_from_pointer();
        }
        let slide_state_changed = slide_was_active != self.reconciler.is_workspace_sliding();
        let moving_changed = self.refresh_moving_drag_windows();
        // The elapsed interval belongs to the previous scene. A new focus fade must
        // start on this frame, even when the previous frame was before a long idle.
        let previous_ssd_revision = self.ssd_engine.revision();
        let mut ssd_anim = self
            .ssd_engine
            .tick(dt, snap.tokens.motion.animations_enabled);
        if self.needs_decoration_resync(scale_was_animating, slide_state_changed || moving_changed)
        {
            self.sync_window_decorations_state(&snap);
            ssd_anim = self.ssd_engine.is_animating();
        }
        // Settling can switch back to a cached decoration without a GPU upload.
        // Present that last frame even though no further tick is needed.
        self.needs_redraw |= !ssd_anim && self.ssd_engine.revision() != previous_ssd_revision;
        self.sync_after_reconcile(geom_changed, slide_state_changed);
        self.flush_preferred_scale_sync(pose_anim, geom_changed);
        self.poll_overview_a11y();
        let bell_anim = self.visual_bell_alpha(now) > 0.0;
        pose_anim || ssd_anim || bell_anim
    }

    pub fn update_window_decorations(&mut self, dt_secs: f32) -> bool {
        let snap = self.theme_store.snapshot();
        self.sync_window_decorations_state(&snap);
        self.ssd_engine
            .tick(dt_secs, snap.tokens.motion.animations_enabled)
    }

    fn overview_item_flags(&self, entry: &kylver_core::ReconciledWindow) -> (bool, bool) {
        if !entry.in_overview || entry.outgoing {
            return (false, false);
        }
        let overview = self.core.overview();
        (
            overview.selected == Some(entry.id),
            overview.hovered == Some(entry.id),
        )
    }

    fn allow_moving_drag_state(&self) -> bool {
        let is_resize = matches!(
            self.core.active_grab(),
            Some(kylver_core::ActiveGrab::Resize { .. })
        );
        !self.core.is_overview_active() && !self.reconciler.is_workspace_sliding() && !is_resize
    }

    fn is_settling_moving_window(&self, id: WindowId, grabbed_move: Option<WindowId>) -> bool {
        grabbed_move != Some(id)
            && self.core.window(id).is_some()
            && self.reconciler.is_window_geometry_animating(id)
    }

    fn refresh_moving_drag_windows(&mut self) -> bool {
        let mut next = std::collections::HashSet::new();
        if self.allow_moving_drag_state() {
            let grabbed_move = self.core.move_grabbed_window();
            next.extend(self.core.tiled_move_displaced_windows());
            for &prev in &self.moving_drag_windows {
                if self.is_settling_moving_window(prev, grabbed_move) {
                    next.insert(prev);
                }
            }
        }
        let changed = next != self.moving_drag_windows;
        if changed {
            self.moving_drag_windows = next;
        }
        changed
    }

    fn update_single_window_decoration(
        &mut self,
        entry: &kylver_core::ReconciledWindow,
        pass: &DecorationSyncPass<'_>,
    ) {
        let Some(win) = self.core.window(entry.id) else {
            return;
        };
        let active_entry = !entry.outgoing;
        let (overview_selected, overview_hovered) = self.overview_item_flags(entry);
        let grabbed = active_entry && self.core.move_grabbed_window() == Some(entry.id);
        let moving = active_entry && !grabbed && self.moving_drag_windows.contains(&entry.id);
        let ctx = WindowDecorationContext {
            window_id: entry.id,
            focused: active_entry && self.core.focused_window() == Some(entry.id),
            moving,
            grabbed,
            drop_target: active_entry
                && !moving
                && self.core.active_drop_target() == Some(entry.id),
            floating: win.floating,
            fullscreen: win.fullscreen,
            urgent: win.urgent,
            xwayland: matches!(self.windows.get(&entry.id), Some(ManagedWindow::X11(_))),
            is_light: pass.snap.tokens.is_light,
            decoration_style: entry.pose.decorations,
            layout_id: self.core.workspace_layout_id_for_key(win.workspace_key()),
            workspace: entry.workspace,
            window_count: pass.window_count,
            app_id: &win.app_id,
            title: &win.title,
            in_overview: entry.in_overview,
            overview_selected,
            overview_hovered,
            scale: entry.pose.scale,
            tab_strip: entry.pose.tab_strip.as_ref(),
        };
        self.ssd_engine.update_window(
            &mut self.decoration_registry,
            &ctx,
            &pass.snap.tokens,
            pass.theme_rev,
        );
    }

    pub(crate) fn sync_window_decorations_state(&mut self, snap: &ThemeSnapshot) {
        #[cfg(test)]
        {
            self.decoration_sync_count += 1;
        }
        let theme_rev = snap.revision ^ self.decoration_registry.revision().rotate_left(32);
        let visible_windows = self.reconciler.visible_windows(&self.core);

        let windows = &self.windows;
        let core = &self.core;
        self.ssd_engine
            .prune_closed_with(|id| windows.contains_key(&id) || core.window(id).is_some());

        for entry in &visible_windows {
            let window_count = visible_windows
                .iter()
                .filter(|other| other.workspace == entry.workspace)
                .count();
            let pass = DecorationSyncPass {
                snap,
                theme_rev,
                window_count,
            };
            self.update_single_window_decoration(entry, &pass);
        }

        let visible_ids = self.collect_visible_decoration_ids(&visible_windows);
        self.ssd_engine
            .set_visible_windows(&visible_ids, snap.tokens.motion.animations_enabled);

        self.decorations_dirty = false;
    }

    fn collect_visible_decoration_ids(
        &self,
        primary_visible: &[kylver_core::ReconciledWindow],
    ) -> std::collections::HashSet<WindowId> {
        let focused_output = self.core.focused_output();
        let secondary = self
            .core
            .outputs()
            .values()
            .filter(|out| out.is_independent() && out.id != focused_output)
            .flat_map(|out| self.core.windows_back_to_front_on_output(out.id))
            .map(|w| w.id);
        primary_visible
            .iter()
            .map(|entry| entry.id)
            .chain(secondary)
            .collect()
    }

    #[must_use]
    pub fn visual_pose(&self, id: WindowId) -> Option<WindowPose> {
        self.reconciler.visual_pose(id).or_else(|| {
            let mut pose = self.core.window(id)?.desired_pose.clone();
            if self.core.is_overview_active() {
                let (sx, sy) = self.reconciler.overview_scroll_offset();
                pose.rect.x -= sx;
                pose.rect.y -= sy;
            }
            Some(pose)
        })
    }

    fn base_window_at_visual(&self, pt: &HitPoint) -> Option<(WindowId, f32, f32)> {
        if let Some(hit) = self.reconciler.window_at(pt.x, pt.y) {
            return Some(hit);
        }
        let hit = self.core.window_at(pt.x, pt.y)?;
        let on_non_focused_ws = self
            .core
            .window(hit.0)
            .is_some_and(|w| w.workspace != self.core.active_workspace());
        let no_reconciled_windows = !self.reconciler.is_workspace_sliding()
            && self.reconciler.visible_windows(&self.core).is_empty();
        if on_non_focused_ws || no_reconciled_windows {
            Some(hit)
        } else {
            None
        }
    }

    fn modal_hit_candidate(&self, modal_id: WindowId, pt: &HitPoint) -> Option<ModalHit> {
        let win = self.core.window(modal_id)?;
        if !self.core.is_workspace_key_visible(win.workspace_key()) {
            return None;
        }
        let pose = self.visual_pose(modal_id)?;
        if pose.hidden || pose.opacity <= 0.01 {
            return None;
        }
        let rect = pose.projected_aabb()?;
        if !pt.in_rect(rect) {
            return None;
        }
        let key = (
            self.effective_modal_z_index(modal_id, pose.z_index),
            modal_id,
        );
        Some(ModalHit {
            key,
            hit: (modal_id, rect.x, rect.y),
        })
    }

    pub(super) fn window_at_visual(&self, px: f32, py: f32) -> Option<(WindowId, f32, f32)> {
        let pt = HitPoint { x: px, y: py };
        let mut best = self.base_window_at_visual(&pt);
        if !self.has_elevated_dialogs() || self.reconciler.is_workspace_sliding() {
            return best;
        }
        let mut best_key = best.map(|(id, _, _)| {
            let z = self
                .visual_pose(id)
                .map_or(0, |pose| self.effective_modal_z_index(id, pose.z_index));
            (z, id)
        });
        for modal_id in self
            .modal_windows
            .iter()
            .copied()
            .chain(self.core.dialog_child_ids())
        {
            let Some(cand) = self.modal_hit_candidate(modal_id, &pt) else {
                continue;
            };
            if best_key.is_none_or(|cur| cand.key > cur) {
                best_key = Some(cand.key);
                best = Some(cand.hit);
            }
        }
        best
    }
}
