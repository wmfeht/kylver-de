// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_luau::desktop::DesktopContext;
use kylver_protocol::desktop_widgets::DesktopCapabilities;

use crate::desktop_permissions::{ActivationToken, TimerDeliveryToken, TimerTokenParams};

use super::config::{DesktopWidgetsConfig, load_config};
use super::coordinator_commands::handle_control_command;
use super::coordinator_lifecycle::{
    compute_output_input_region, enter_focus, exit_focus_restore_prior, reconcile_output_surfaces,
    record_instance_fault, restore_after_unlock, retry_placement, schedule_hot_reload,
    swap_candidate_generation, take_due_hot_reloads,
};
use super::coordinator_types::{
    ControlCommand, CoordinatorPaths, CoordinatorState, DesktopPlaneMode, ResourceFootprint,
    SwapCandidate, SwapOutcome, WidgetHealthRecord,
};
use super::discovery::discover_desktop_packages;
use super::placement_reducer::reduce_placement_editor;
use super::placement_types::{LogicalOutput, PlacementEditorAction, PlacementEditorEffect};

pub struct DesktopWidgetCoordinator {
    state: CoordinatorState,
}

impl DesktopWidgetCoordinator {
    #[must_use]
    pub fn new(
        disabled_by_flag: bool,
        config: DesktopWidgetsConfig,
        base_digest: String,
        paths: CoordinatorPaths,
    ) -> Self {
        let mut state = CoordinatorState::new(disabled_by_flag, config, base_digest, paths);
        reconcile_output_surfaces(&mut state);
        Self { state }
    }

    #[must_use]
    pub fn disabled() -> Self {
        Self::new(
            true,
            DesktopWidgetsConfig::default(),
            String::new(),
            CoordinatorPaths {
                config_path: None,
                grants_path: None,
                bundled_dir: None,
                user_dir: None,
            },
        )
    }

    pub fn from_paths(disabled_by_flag: bool, paths: CoordinatorPaths) -> Self {
        if disabled_by_flag {
            return Self::disabled();
        }
        let loaded = paths
            .config_path
            .as_deref()
            .and_then(|p| load_config(p).ok());
        let (config, digest) = match loaded {
            Some(l) => (l.config, l.digest),
            None => (DesktopWidgetsConfig::default(), String::new()),
        };
        let mut coord = Self::new(false, config, digest, paths);
        if coord.state.editor.live_config.enabled
            && !coord.state.editor.live_config.widgets.is_empty()
        {
            coord.refresh_catalog();
        }
        coord
    }

    #[must_use]
    pub fn is_zero_cost(&self) -> bool {
        self.footprint().is_zero_cost()
    }

    #[must_use]
    pub fn footprint(&self) -> ResourceFootprint {
        let recurring_timers = self
            .state
            .instances
            .values()
            .map(|inst| inst.instance.live_timer_count())
            .sum();
        ResourceFootprint {
            mounted_surfaces: self.state.mounted_output_surfaces.len(),
            live_vms: self.state.instances.len(),
            recurring_timers,
        }
    }

    #[must_use]
    pub const fn plane_mode(&self) -> DesktopPlaneMode {
        self.state.plane_mode
    }

    pub fn negotiate_capabilities(&mut self, caps: Option<DesktopCapabilities>) {
        if self.state.disabled_by_flag {
            self.state.plane_mode = DesktopPlaneMode::Disabled;
            return;
        }
        self.state.plane_mode = DesktopPlaneMode::from_capabilities(caps);
    }

    pub fn refresh_catalog(&mut self) {
        if self.state.disabled_by_flag {
            return;
        }
        self.state.catalog = discover_desktop_packages(
            self.state.paths.bundled_dir.as_deref(),
            self.state.paths.user_dir.as_deref(),
        );
    }

    pub fn update_outputs(&mut self, outputs: Vec<LogicalOutput>) {
        let prev = std::mem::take(&mut self.state.editor);
        let (next, _) =
            reduce_placement_editor(prev, PlacementEditorAction::UpdateOutputs(outputs));
        self.state.editor = next;
        reconcile_output_surfaces(&mut self.state);
    }

    pub fn set_locked(&mut self, locked: bool) {
        self.state.locked = locked;
        if locked {
            self.state.focus = None;
            self.state.policy.set_locked(true);
            let ids: Vec<String> = self.state.instances.keys().cloned().collect();
            for id in ids {
                self.state.inbound.unregister_placement(&id);
            }
        } else {
            restore_after_unlock(&mut self.state);
        }
        reconcile_output_surfaces(&mut self.state);
    }

    pub fn enter_focus(
        &mut self,
        output_identity: &str,
        prior_focus_panel: Option<String>,
    ) -> Option<String> {
        enter_focus(&mut self.state, output_identity, prior_focus_panel)
    }

    pub fn exit_focus_restore_prior(&mut self) -> Option<String> {
        exit_focus_restore_prior(&mut self.state)
    }

    #[must_use]
    pub fn focused_widget_id(&self) -> Option<&str> {
        self.state
            .focus
            .as_ref()
            .and_then(|f| f.focused_widget_id.as_deref())
    }

    pub fn issue_activation_token(
        &mut self,
        placement_id: &str,
        generation: u64,
        node_key: &str,
    ) -> Option<ActivationToken> {
        self.state
            .policy
            .issue_activation_token(placement_id, generation, node_key)
    }

    pub fn issue_timer_token(
        &mut self,
        params: TimerTokenParams<'_>,
    ) -> Option<TimerDeliveryToken> {
        self.state.policy.issue_timer_token(params)
    }

    pub fn schedule_hot_reload(&mut self, plugin_id: &str, now_ms: u64) {
        schedule_hot_reload(&mut self.state, plugin_id, now_ms);
    }

    pub fn take_due_hot_reloads(&mut self, now_ms: u64) -> Vec<String> {
        take_due_hot_reloads(&mut self.state, now_ms)
    }

    pub fn record_instance_fault(
        &mut self,
        placement_id: &str,
        message: &str,
        now_ms: u64,
    ) -> bool {
        record_instance_fault(&mut self.state, placement_id, message, now_ms)
    }

    pub fn retry_placement(&mut self, placement_id: &str) -> bool {
        retry_placement(&mut self.state, placement_id)
    }

    pub fn disable_placement(&mut self, placement_id: &str) -> bool {
        if let Some(w) = self
            .state
            .editor
            .live_config
            .widgets
            .iter_mut()
            .find(|w| w.id == placement_id)
        {
            w.enabled = false;
        }
        self.state.policy.disable_placement(placement_id);
        self.state.inbound.unregister_placement(placement_id);
        let removed = self.state.instances.remove(placement_id).is_some();
        reconcile_output_surfaces(&mut self.state);
        removed
    }

    pub fn swap_candidate_generation(
        &mut self,
        candidate: SwapCandidate<'_>,
        context: DesktopContext,
        now_ms: u64,
    ) -> SwapOutcome {
        swap_candidate_generation(&mut self.state, candidate, context, now_ms)
    }

    pub fn dispatch_editor_action(
        &mut self,
        action: PlacementEditorAction,
    ) -> Vec<PlacementEditorEffect> {
        let prev = std::mem::take(&mut self.state.editor);
        let (next, effects) = reduce_placement_editor(prev, action);
        self.state.editor = next;
        for effect in &effects {
            match effect {
                PlacementEditorEffect::ZeroGrantsForPlacement { placement_id } => {
                    let _ = self
                        .state
                        .grants
                        .duplicate_placement_grants("", placement_id);
                }
                PlacementEditorEffect::RemoveGrantsForPlacement { placement_id } => {
                    self.state.policy.disable_placement(placement_id);
                    self.state.inbound.unregister_placement(placement_id);
                    self.state.grants.remove_placement(placement_id);
                }
                PlacementEditorEffect::RecomputeLayout
                | PlacementEditorEffect::RestoreLiveArrangement => {
                    reconcile_output_surfaces(&mut self.state);
                }
                _ => {}
            }
        }
        effects
    }

    #[must_use]
    pub fn output_input_region(&self, output_identity: &str) -> Vec<(i32, i32, i32, i32)> {
        compute_output_input_region(&self.state, output_identity)
    }

    pub fn handle_control_command(
        &mut self,
        cmd: ControlCommand<'_>,
    ) -> Result<serde_json::Value, String> {
        handle_control_command(&mut self.state, cmd)
    }

    #[must_use]
    pub fn health_record(&self, placement_id: &str) -> Option<&WidgetHealthRecord> {
        self.state.health_records.get(placement_id)
    }

    #[must_use]
    pub fn package_dir(&self, plugin_id: &str) -> Option<PathBuf> {
        self.state
            .catalog
            .packages
            .get(plugin_id)
            .map(|p| p.dir.clone())
    }

    #[cfg(test)]
    pub(crate) fn insert_live_instance_for_test(
        &mut self,
        inst: super::coordinator_types::LiveWidgetInstance,
    ) {
        let id = inst.placement_id.clone();
        let gen_id = inst.generation;
        self.state.policy.activate_placement(&id, gen_id);
        self.state.instances.insert(id, inst);
    }

    #[cfg(test)]
    pub(crate) fn grant_record_for_test(
        &self,
        placement_id: &str,
        rule_id: &str,
    ) -> Option<&crate::desktop_permissions::GrantRecord> {
        self.state.grants.record(placement_id, rule_id)
    }

    #[cfg(test)]
    pub(crate) fn queued_len_for_test(&self, placement_id: &str) -> Option<usize> {
        self.state
            .instances
            .get(placement_id)
            .map(|i| i.instance.queued_len())
    }

    #[cfg(test)]
    pub(crate) fn needs_fresh_snapshot_for_test(&self, placement_id: &str) -> bool {
        self.state
            .instances
            .get(placement_id)
            .is_some_and(|i| i.needs_fresh_snapshot)
    }

    #[cfg(test)]
    pub(crate) fn has_inbound_action_for_test(&self, placement_id: &str, action: &str) -> bool {
        self.state.inbound.has_action(placement_id, action)
    }
}
