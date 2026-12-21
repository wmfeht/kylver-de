// SPDX-License-Identifier: MIT

//! Standard `zwlr_output_management_v1` (v4) protocol server for runtime multi-monitor discovery,
//! validation (`test`), and atomic reconfiguration (`apply`) by tools such as `wlr-randr`,
//! `kanshi`, and `nwg-displays`.
//!
//! This module is 100% safe Rust (zero `unsafe`).

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use kylver_core::OutputId;
use kylver_protocol::ipc::OutputSummary;
use smithay::reexports::{
    wayland_protocols_wlr::output_management::v1::server::{
        zwlr_output_configuration_head_v1::{
            self, Error as ConfigHeadError, ZwlrOutputConfigurationHeadV1,
        },
        zwlr_output_configuration_v1::{self, Error as ConfigError, ZwlrOutputConfigurationV1},
        zwlr_output_head_v1::{self, AdaptiveSyncState, ZwlrOutputHeadV1},
        zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
        zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
    },
    wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
        backend::ClientId, protocol::wl_output,
    },
};

use crate::{monitors::PendingOutputChange, output_registry::OutputRegistry, state::KylverState};

/// Optional backend dry-run validator callback invoked during `zwlr_output_configuration_v1::test`
/// and prior to committing `apply` (e.g. DRM atomic `TEST_ONLY` verification on bare metal).
pub type OutputConfigValidator = Box<dyn Fn(&[PendingOutputChange]) -> Result<(), String>>;

/// Monotonic identifier for a bound `zwlr_output_manager_v1` client instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OutputManagerId(u64);

/// Monotonic identifier for an active `zwlr_output_configuration_v1` transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OutputConfigId(u64);

/// Wayland resource user data attached to each `zwlr_output_head_v1`.
#[derive(Clone, Debug)]
pub struct OutputHeadData {
    /// Owning manager instance.
    pub manager_id: OutputManagerId,
    /// Stable compositor output identifier represented by this head.
    pub output_id: OutputId,
    /// Monotonic generation uniquely identifying this head instance even if `output_id` is
    /// recreated after an identity change.
    pub head_generation: u64,
    /// Set to `true` once `zwlr_output_head_v1::finished` has been emitted for this head.
    finished: Arc<AtomicBool>,
}

/// Canonical `(width, height, refresh_mhz)` tuple identifying a single `zwlr_output_mode_v1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModeSpec {
    /// Physical mode width in pixels.
    pub width: u32,
    /// Physical mode height in pixels.
    pub height: u32,
    /// Refresh rate in millihertz.
    pub refresh_mhz: u32,
}

/// Wayland resource user data attached to each `zwlr_output_mode_v1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputModeData {
    /// Owning manager instance.
    pub manager_id: OutputManagerId,
    /// Stable compositor output identifier owning this mode.
    pub output_id: OutputId,
    /// Head generation owning this mode resource.
    pub head_generation: u64,
    /// Physical mode dimensions and refresh rate.
    pub spec: ModeSpec,
}

/// Wayland resource user data attached to each `zwlr_output_configuration_head_v1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputConfigHeadData {
    /// Owning configuration transaction identifier.
    pub config_id: OutputConfigId,
    /// Owning manager identifier (for validating `set_mode` ownership).
    pub manager_id: OutputManagerId,
    /// Target compositor output identifier.
    pub output_id: OutputId,
    /// Target head generation (for validating `set_mode` ownership).
    pub head_generation: u64,
}

/// Converts a positive Wayland fixed-point output scale into Kylver's 1/120th `scale_120` unit
/// (`scale_120 = (scale * 120.0).round().clamp(60.0, 480.0) as u32`).
///
/// Returns `None` for non-finite, zero, or negative scales (which trigger protocol error
/// `invalid_scale`).
#[must_use]
pub fn scale_to_scale_120(scale: f64) -> Option<u32> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let scaled = (scale * 120.0).round().clamp(60.0, 480.0);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "scaled is finite, rounded, and explicitly clamped to [60.0, 480.0]"
    )]
    let value = scaled as u32;
    Some(value)
}

/// Converts Kylver's quarter-turn rotation (`0..=3`) to `wl_output::Transform`.
#[must_use]
pub const fn quarter_turns_to_wl_transform(turns: u8) -> wl_output::Transform {
    match turns % 4 {
        1 => wl_output::Transform::_90,
        2 => wl_output::Transform::_180,
        3 => wl_output::Transform::_270,
        _ => wl_output::Transform::Normal,
    }
}

/// Converts a supported `wl_output::Transform` into Kylver's quarter-turn rotation (`0..=3`).
///
/// Returns `None` for flipped transforms, which are valid `wl_output::Transform` enum members but
/// not currently supported by Kylver's scanout pipeline (causing `test`/`apply` to emit `failed`
/// rather than disconnecting the client with a protocol error).
#[must_use]
pub const fn wl_transform_to_quarter_turns(transform: wl_output::Transform) -> Option<u8> {
    match transform {
        wl_output::Transform::Normal => Some(0),
        wl_output::Transform::_90 => Some(1),
        wl_output::Transform::_180 => Some(2),
        wl_output::Transform::_270 => Some(3),
        _ => None,
    }
}

/// Immutable per-head identity fields that per `zwlr_output_head_v1` spec are sent once at head
/// creation and never mutated over a head object's lifetime.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HeadIdentity {
    name: String,
    description: String,
    physical_width_mm: u32,
    physical_height_mm: u32,
    make: String,
    model: String,
    serial: String,
}

/// Complete observable state snapshot of one head for diffing against bound clients.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OutputHeadSnapshot {
    identity: HeadIdentity,
    modes: Vec<ModeSpec>,
    enabled: bool,
    current_mode: ModeSpec,
    x: i32,
    y: i32,
    transform: u8,
    scale_120: u32,
    adaptive_sync: AdaptiveSyncState,
}

struct BoundMode {
    spec: ModeSpec,
    resource: ZwlrOutputModeV1,
}

struct BoundHead {
    version: u32,
    resource: ZwlrOutputHeadV1,
    head_generation: u64,
    finished: Arc<AtomicBool>,
    modes: Vec<BoundMode>,
    last_sent: OutputHeadSnapshot,
}

struct BoundManager {
    resource: ZwlrOutputManagerV1,
    heads: BTreeMap<OutputId, BoundHead>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RequestedMode {
    Listed(ModeSpec),
    Custom {
        width: u32,
        height: u32,
        refresh_mhz: u32,
    },
}

#[derive(Clone, Copy, Debug, Default)]
struct HeadConfigEdits {
    mode: Option<RequestedMode>,
    position: Option<(i32, i32)>,
    transform: Option<wl_output::Transform>,
    scale_120: Option<u32>,
    adaptive_sync: Option<AdaptiveSyncState>,
}

#[derive(Clone, Copy, Debug)]
enum ConfiguredHead {
    Enabled(HeadConfigEdits),
    Disabled,
}

struct PendingConfiguration {
    manager_id: OutputManagerId,
    resource: ZwlrOutputConfigurationV1,
    serial: u32,
    used: bool,
    foreign_head_error: bool,
    stale_head_error: bool,
    heads: BTreeMap<OutputId, ConfiguredHead>,
}

/// Compositor-side server state for `zwlr_output_management_v1` (v4).
pub struct OutputManagementState {
    serial: u32,
    next_manager_id: u64,
    next_config_id: u64,
    next_head_generation: u64,
    pub(crate) suppress_sync: bool,
    last_snapshot: BTreeMap<OutputId, OutputHeadSnapshot>,
    managers: HashMap<OutputManagerId, BoundManager>,
    configs: HashMap<OutputConfigId, PendingConfiguration>,
    validator: Option<OutputConfigValidator>,
}

impl Default for OutputManagementState {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputManagementState {
    /// Creates an empty [`OutputManagementState`] starting at serial `1`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            serial: 1,
            next_manager_id: 1,
            next_config_id: 1,
            next_head_generation: 1,
            suppress_sync: false,
            last_snapshot: BTreeMap::new(),
            managers: HashMap::new(),
            configs: HashMap::new(),
            validator: None,
        }
    }

    /// Creates an [`OutputManagementState`] pre-seeded with the initial [`OutputRegistry`]
    /// snapshot so the initial topology starts cleanly at serial `1`.
    #[must_use]
    pub fn from_registry(outputs: &OutputRegistry) -> Self {
        Self {
            last_snapshot: snapshot_registry(outputs),
            ..Self::new()
        }
    }

    /// Returns the current monotonic configuration serial advertised via `done(serial)`.
    #[must_use]
    pub const fn serial(&self) -> u32 {
        self.serial
    }

    /// Installs or clears the optional backend dry-run validator callback consulted on
    /// `zwlr_output_configuration_v1::test` and before committing `apply`.
    pub fn set_validator(&mut self, validator: Option<OutputConfigValidator>) {
        self.validator = validator;
    }

    /// Runs the installed backend dry-run validator against `changes`, returning `Ok(())` when no
    /// validator is registered.
    ///
    /// # Errors
    /// Propagates the backend validator's error message when the proposed configuration fails.
    pub(crate) fn validate_changes(&self, changes: &[PendingOutputChange]) -> Result<(), String> {
        match self.validator.as_ref() {
            Some(validator) => validator(changes),
            None => Ok(()),
        }
    }

    /// Returns the number of currently bound live `zwlr_output_manager_v1` clients.
    #[must_use]
    pub fn bound_manager_count(&self) -> usize {
        self.managers.len()
    }

    /// Returns the number of currently tracked live `zwlr_output_configuration_v1` objects.
    #[must_use]
    pub fn active_config_count(&self) -> usize {
        self.configs.len()
    }

    fn bump_serial(&mut self) -> u32 {
        let next = self.serial.wrapping_add(1);
        self.serial = if next == 0 { 1 } else { next };
        self.serial
    }

    fn allocate_manager_id(&mut self) -> OutputManagerId {
        let id = OutputManagerId(self.next_manager_id);
        self.next_manager_id = self.next_manager_id.wrapping_add(1).max(1);
        id
    }

    fn allocate_config_id(&mut self) -> OutputConfigId {
        let id = OutputConfigId(self.next_config_id);
        self.next_config_id = self.next_config_id.wrapping_add(1).max(1);
        id
    }

    fn allocate_head_generation(&mut self) -> u64 {
        let gen_id = self.next_head_generation;
        self.next_head_generation = self.next_head_generation.wrapping_add(1).max(1);
        gen_id
    }
}

/// Synchronizes `zwlr_output_management_v1` clients with the current [`OutputRegistry`].
///
/// If any head was added, removed, or modified since the last sync, increments the monotonic
/// configuration serial and broadcasts exact head/mode updates plus `done(serial)` to every live
/// bound `zwlr_output_manager_v1`.
pub fn sync_outputs(state: &mut KylverState) {
    if state.output_management.suppress_sync {
        return;
    }

    let current = snapshot_registry(&state.outputs);
    if current == state.output_management.last_snapshot {
        return;
    }

    let serial = state.output_management.bump_serial();
    state.output_management.last_snapshot = current.clone();
    let dhandle = state.display_handle.clone();
    let mut next_head_gen = state.output_management.next_head_generation;

    let mut disconnected = Vec::new();
    for (&manager_id, bound) in &mut state.output_management.managers {
        let Some(client) = bound.resource.client() else {
            disconnected.push(manager_id);
            continue;
        };

        let peer = ManagerClient {
            manager_id,
            manager: &bound.resource,
            display: &dhandle,
            client: &client,
        };
        if peer.sync(&mut bound.heads, &current, &mut next_head_gen) {
            bound.resource.done(serial);
        }
    }
    state.output_management.next_head_generation = next_head_gen;

    for manager_id in disconnected {
        state.output_management.managers.remove(&manager_id);
    }
    // Only drop configurations whose client actually disconnected; configurations created before
    // `zwlr_output_manager_v1::stop` remain live until tested/applied/destroyed.
    state
        .output_management
        .configs
        .retain(|_, cfg| cfg.resource.client().is_some());
}

struct PlannedHeadUpdate {
    output_id: OutputId,
    next_summary: OutputSummary,
    pending_change: PendingOutputChange,
}

mod advertisement;
use advertisement::{ManagerClient, effective_modes, snapshot_registry};
mod application;
mod configuration;
mod validation;
#[cfg(test)]
use application::apply_planned_outputs;
use application::handle_config_commit;
pub(crate) use application::restoration_order_rank;
// ============================================================================
// Standard `zwlr_output_management_v1` (v4) Wayland Global & Dispatch
// ============================================================================

impl GlobalDispatch<ZwlrOutputManagerV1, ()> for KylverState {
    fn bind(
        state: &mut Self,
        handle: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrOutputManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        // Flush any pending output changes to already-bound managers before binding the new
        // manager so existing clients are never starved.
        sync_outputs(state);

        let manager_id = state.output_management.allocate_manager_id();
        let manager_res = data_init.init(resource, manager_id);

        let current = snapshot_registry(&state.outputs);
        state.output_management.last_snapshot = current.clone();
        let serial = state.output_management.serial;

        let peer = ManagerClient {
            manager_id,
            manager: &manager_res,
            display: handle,
            client,
        };
        let mut heads = BTreeMap::new();
        for (&out_id, snap) in &current {
            let head_generation = state.output_management.allocate_head_generation();
            if let Some(bound_head) = peer.create_head(out_id, head_generation, snap) {
                heads.insert(out_id, bound_head);
            }
        }
        manager_res.done(serial);

        state.output_management.managers.insert(
            manager_id,
            BoundManager {
                resource: manager_res,
                heads,
            },
        );
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::security_context::can_view_privileged_desktop(&client)
    }
}

impl Dispatch<ZwlrOutputManagerV1, OutputManagerId> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputManagerV1,
        request: zwlr_output_manager_v1::Request,
        manager_id: &OutputManagerId,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_output_manager_v1::Request::CreateConfiguration { id, serial } => {
                let config_id = state.output_management.allocate_config_id();
                let config_res = data_init.init(id, config_id);
                state.output_management.configs.insert(
                    config_id,
                    PendingConfiguration {
                        manager_id: *manager_id,
                        resource: config_res,
                        serial,
                        used: false,
                        foreign_head_error: false,
                        stale_head_error: false,
                        heads: BTreeMap::new(),
                    },
                );
            }
            zwlr_output_manager_v1::Request::Stop => {
                state.output_management.managers.remove(manager_id);
                resource.finished();
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        _resource: &ZwlrOutputManagerV1,
        manager_id: &OutputManagerId,
    ) {
        // Keep live `zwlr_output_configuration_v1` objects created prior to `stop()`; each
        // configuration cleans up via `ZwlrOutputConfigurationV1::destroyed` / `Request::Destroy`.
        state.output_management.managers.remove(manager_id);
    }
}

impl Dispatch<ZwlrOutputHeadV1, OutputHeadData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputHeadV1,
        request: zwlr_output_head_v1::Request,
        data: &OutputHeadData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if !matches!(request, zwlr_output_head_v1::Request::Release) {
            return;
        }
        let Some(bound) = state.output_management.managers.get_mut(&data.manager_id) else {
            return;
        };
        if bound
            .heads
            .get(&data.output_id)
            .is_some_and(|h| h.resource.id() == resource.id())
        {
            bound.heads.remove(&data.output_id);
        }
    }
}

impl Dispatch<ZwlrOutputModeV1, OutputModeData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputModeV1,
        request: zwlr_output_mode_v1::Request,
        data: &OutputModeData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if !matches!(request, zwlr_output_mode_v1::Request::Release) {
            return;
        }
        let Some(head) = state
            .output_management
            .managers
            .get_mut(&data.manager_id)
            .and_then(|bound| bound.heads.get_mut(&data.output_id))
        else {
            return;
        };
        if head.head_generation == data.head_generation {
            head.modes.retain(|m| m.resource.id() != resource.id());
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, OutputConfigId> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputConfigurationV1,
        request: zwlr_output_configuration_v1::Request,
        config_id: &OutputConfigId,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let (head, data, setting) = match request {
            zwlr_output_configuration_v1::Request::EnableHead { id, head } => {
                let head_data =
                    head.data::<OutputHeadData>()
                        .cloned()
                        .unwrap_or_else(|| OutputHeadData {
                            manager_id: OutputManagerId(0),
                            output_id: OutputId(0),
                            head_generation: 0,
                            finished: Arc::new(AtomicBool::new(true)),
                        });
                let _cfg_head = data_init.init(
                    id,
                    OutputConfigHeadData {
                        config_id: *config_id,
                        manager_id: head_data.manager_id,
                        output_id: head_data.output_id,
                        head_generation: head_data.head_generation,
                    },
                );

                (
                    head,
                    head_data,
                    ConfiguredHead::Enabled(HeadConfigEdits::default()),
                )
            }
            zwlr_output_configuration_v1::Request::DisableHead { head } => {
                let Some(head_data) = head.data::<OutputHeadData>().cloned() else {
                    return;
                };
                (head, head_data, ConfiguredHead::Disabled)
            }
            zwlr_output_configuration_v1::Request::Test => {
                handle_config_commit(state, resource, *config_id, false);
                return;
            }
            zwlr_output_configuration_v1::Request::Apply => {
                handle_config_commit(state, resource, *config_id, true);
                return;
            }
            zwlr_output_configuration_v1::Request::Destroy => {
                state.output_management.configs.remove(config_id);
                return;
            }
            _ => return,
        };
        let Some(cfg) = state.output_management.configs.get(config_id) else {
            return;
        };
        let stale = configuration::is_head_stale(state, cfg.manager_id, &head, &data);
        let Some(cfg) = state.output_management.configs.get_mut(config_id) else {
            return;
        };
        if let Err((error, message)) = cfg.record(&data, stale, setting) {
            resource.post_error(error, message);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        _resource: &ZwlrOutputConfigurationV1,
        config_id: &OutputConfigId,
    ) {
        state.output_management.configs.remove(config_id);
    }
}

impl Dispatch<ZwlrOutputConfigurationHeadV1, OutputConfigHeadData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputConfigurationHeadV1,
        request: zwlr_output_configuration_head_v1::Request,
        data: &OutputConfigHeadData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(cfg) = state.output_management.configs.get_mut(&data.config_id) else {
            return;
        };
        if cfg.used {
            cfg.resource.post_error(
                ConfigError::AlreadyUsed,
                "head configuration request sent after configuration was tested or applied",
            );
            return;
        }
        let Some(ConfiguredHead::Enabled(edits)) = cfg.heads.get_mut(&data.output_id) else {
            return;
        };

        edits.set(resource, data, request);
    }
}

#[cfg(test)]
mod tests;
