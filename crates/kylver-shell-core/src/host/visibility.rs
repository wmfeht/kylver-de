// SPDX-License-Identifier: MIT

use std::sync::Arc;
use std::time::Instant;

use crate::luau_host::{LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID};
use crate::overlay_host::LogicalRect;
use crate::surface::{
    DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, HDR_POPOVER_SURFACE_ID, OutputInfo, PanelRole,
    SurfaceContext, TOOLTIP_SURFACE_ID,
};

use super::panels::{clear_luau_panel_surface, guard_panel_call};
use super::transport::HostTransport;
use super::{HostRuntime, MountedPanel, PanelLayout};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn active_luau_popout_identity(&self) -> Option<(String, Option<String>)> {
        self.popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_identity()
    }

    fn finish_luau_panel_switch(&mut self, panel: &mut MountedPanel) {
        self.reset_panel_transition(panel);
        clear_luau_panel_surface(panel);
        let ctx = self.build_context(panel, true);
        let _ = guard_panel_call(LUAU_PANEL_SURFACE_ID, "on_context", || {
            panel.driver.on_context(&ctx);
        });
    }

    pub(super) fn sync_luau_panel_popout_switch(&mut self) {
        if self.luau_panel_factory.is_some() {
            if self.sync_ephemeral_luau_panel() {
                self.refresh_bar_popout_owners();
            }
            return;
        }
        let next = self.active_luau_popout_identity();
        if next.is_none() || next == self.last_luau_popout {
            return;
        }
        let Some(mut panel) = self.panels.remove(LUAU_PANEL_SURFACE_ID) else {
            return;
        };
        if panel.driver.is_visible() {
            self.last_luau_popout = next;
            self.finish_luau_panel_switch(&mut panel);
        }
        self.panels.insert(LUAU_PANEL_SURFACE_ID.to_owned(), panel);
    }

    pub(super) fn refresh_visible_panels(&mut self) {
        self.sync_luau_panel_popout_switch();
        let owner = self.effective_active_popout_owner();
        let ids: Vec<String> = self
            .panels
            .iter()
            .filter(|(_, p)| p.driver.is_visible())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let panicked = if let Some(panel) = self.panels.get_mut(&id) {
                let mut ctx = SurfaceContext::new(
                    id.clone(),
                    Arc::clone(&self.latest_snapshot),
                    panel.output.clone(),
                    panel.logical_size,
                    panel.scale,
                    true,
                );
                ctx.active_popout_owner = owner.clone();
                guard_panel_call(&id, "on_context", || {
                    panel.driver.on_context(&ctx);
                })
                .is_none()
            } else {
                false
            };
            if panicked {
                self.recover_from_panel_panic(&id);
            }
        }
    }

    pub(super) fn request_action_panel_visibility(&mut self, panel_id: &str, visible: bool) {
        if visible && panel_id == LUAU_MODAL_SURFACE_ID {
            self.dismiss_hdr_popover();
        }
        if visible && panel_id == LUAU_PANEL_SURFACE_ID {
            let has_active_popout = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active()
                .is_some();
            if !has_active_popout {
                tracing::debug!(
                    target: super::LOG_TARGET,
                    panel_id,
                    "ignoring ShowPanel for luau-panel because PopupCoordinator has no active popout"
                );
                self.set_panel_visibility(panel_id, false);
                return;
            }
        }
        self.set_panel_visibility(panel_id, visible);
    }

    pub(super) fn hide_retired_panel(&mut self, panel_id: &str) {
        // Modal owners retire their slot before queuing HidePanel. A new owner may already be visible.
        if panel_id == LUAU_MODAL_SURFACE_ID && self.active_modal.is_open() {
            return;
        }
        self.apply_panel_visibility(panel_id, false);
    }

    fn hides_mounted_modal(&self, panel_id: &str, visible: bool) -> bool {
        !visible && panel_id == LUAU_MODAL_SURFACE_ID && self.panels.contains_key(panel_id)
    }

    pub(super) fn set_panel_visibility(&mut self, panel_id: &str, visible: bool) {
        if self.hides_mounted_modal(panel_id, visible) {
            self.active_modal.clear();
        }
        self.apply_panel_visibility(panel_id, visible);
    }

    fn reset_panel_transition(&mut self, panel: &mut MountedPanel) {
        self.revoke_observation_if_targeting(panel);
        // Clear any in-flight frame wait across visibility transitions so hiding while a frame
        // is pending cannot deadlock subsequent commits when re-shown.
        panel.in_flight_seq = None;
    }

    fn revoke_if_now_protected(&mut self, visible: bool, panel_protected: bool) {
        let modal_protected = self.active_modal.is_protected();
        let shown_protected = visible && panel_protected;
        if modal_protected || shown_protected {
            self.revoke_observation();
        }
    }

    fn finish_visibility_side_effects(&mut self, compacted: bool, dismiss_tooltip: bool) {
        if compacted {
            crate::panel_runtime::trim_process_heap();
        }
        if dismiss_tooltip {
            self.dismiss_tooltip_at(Instant::now(), false);
        }
        self.refresh_bar_popout_owners();
    }

    fn prepare_luau_panel_transition(
        &mut self,
        panel: &mut MountedPanel,
        was_visible: bool,
        visible: bool,
    ) -> bool {
        let next = visible
            .then(|| self.active_luau_popout_identity())
            .flatten();
        let switched = visible && was_visible && next != self.last_luau_popout;
        self.last_luau_popout = next;
        if switched {
            self.finish_luau_panel_switch(panel);
            return true;
        }
        if was_visible != visible {
            self.reset_panel_transition(panel);
            panel.awaiting_first_commit = visible;
        }
        false
    }

    fn apply_panel_visibility(&mut self, panel_id: &str, visible: bool) {
        if panel_id == LUAU_PANEL_SURFACE_ID && self.luau_panel_factory.is_some() {
            self.apply_ephemeral_luau_panel_visibility(visible);
            return;
        }
        let Some(mut panel) = self.panels.remove(panel_id) else {
            return;
        };
        let was_visible = panel.driver.is_visible();
        if panel_id == LUAU_PANEL_SURFACE_ID {
            if self.prepare_luau_panel_transition(&mut panel, was_visible, visible) {
                self.panels.insert(panel_id.to_owned(), panel);
                self.finish_visibility_side_effects(false, false);
                return;
            }
        } else if was_visible != visible {
            self.reset_panel_transition(&mut panel);
        }

        let dismiss_tooltip = !visible && self.prepare_hide(panel_id, &panel);
        panel.driver.set_visible(visible);
        let compacted = !visible && self.finish_hide_transition(panel_id, &mut panel, was_visible);
        let rect = self.visibility_rect(&panel, visible);
        let ctx = self.build_context(&panel, visible);
        let _ = guard_panel_call(panel_id, "on_context", || {
            panel.driver.on_context(&ctx);
        });
        self.sync_panel_properties(&mut panel, rect);
        let panel_protected = panel.protected;
        self.panels.insert(panel_id.to_owned(), panel);
        self.revoke_if_now_protected(visible, panel_protected);
        self.finish_visibility_side_effects(compacted, dismiss_tooltip);
    }

    fn finish_hide_transition(
        &self,
        panel_id: &str,
        panel: &mut MountedPanel,
        was_visible: bool,
    ) -> bool {
        if let Some(bridge) = &mut panel.a11y {
            bridge.blank();
        }
        let compacted = was_visible
            && guard_panel_call(panel_id, "compact_when_hidden", || {
                panel.driver.compact_when_hidden()
            })
            .unwrap_or(false);
        if compacted && panel.driver.take_ring_reattach() {
            panel
                .wayland
                .attach_ring(panel.driver.ring_fd(), panel.driver.ring_byte_size());
        }
        compacted
    }

    fn prepare_hide(&mut self, panel_id: &str, panel: &MountedPanel) -> bool {
        let surface_key = panel.wayland.surface_key();
        self.clear_held_repeat_for_surface(&surface_key);
        let cleared_hover = self.clear_hover(panel_id);
        let matched_tooltip_source = self.tooltip_source_panel_id.as_deref() == Some(panel_id);
        if panel_id == LUAU_PANEL_SURFACE_ID {
            let _ = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .dismiss();
        } else if panel_id == HDR_POPOVER_SURFACE_ID {
            self.clear_hdr_ab_bypass();
        }
        panel_id != TOOLTIP_SURFACE_ID && (cleared_hover || matched_tooltip_source)
    }

    fn visibility_rect(&self, panel: &MountedPanel, visible: bool) -> LogicalRect {
        if let (false, TOOLTIP_SURFACE_ID, Some((x, y, w, h))) =
            (visible, panel.panel_id.as_str(), panel.last_geometry)
        {
            return LogicalRect {
                x: x as f32,
                y: y as f32,
                width: w as f32,
                height: h as f32,
            };
        }
        let output_size = panel.output.as_ref().map_or(
            (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
            OutputInfo::logical_size,
        );
        let floating = self.latest_snapshot.config.bar.floating;
        self.compute_panel_rect(
            &*panel.driver,
            panel.output.as_ref(),
            PanelLayout {
                output_size,
                floating,
            },
        )
    }

    pub(super) fn refresh_bar_popout_owners(&mut self) {
        let owner = self.effective_active_popout_owner();
        let bar_ids: Vec<String> = self
            .panels
            .iter()
            .filter(|(_, p)| p.driver.spec().role == PanelRole::Bar)
            .map(|(id, _)| id.clone())
            .collect();
        for id in bar_ids {
            if let Some(panel) = self.panels.get_mut(&id) {
                let mut ctx = SurfaceContext::new(
                    id.clone(),
                    Arc::clone(&self.latest_snapshot),
                    panel.output.clone(),
                    panel.logical_size,
                    panel.scale,
                    panel.driver.is_visible(),
                );
                ctx.active_popout_owner = owner.clone();
                let _ = guard_panel_call(&id, "on_context", || {
                    panel.driver.on_context(&ctx);
                });
            }
        }
    }
}
