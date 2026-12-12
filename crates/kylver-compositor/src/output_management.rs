//! Standard `zwlr_output_management_v1` (v4) protocol server for runtime multi-monitor discovery,
//! validation (`test`), and atomic reconfiguration (`apply`) by tools such as `wlr-randr`,
//! `kanshi`, and `nwg-displays`.
//!
//! This module is 100% safe Rust (zero `unsafe`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use kylver_core::OutputId;
use kylver_protocol::ipc::{OutputModeSummary, OutputSummary};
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
use tracing::{debug, warn};

use crate::{
    monitors::{PendingOutputChange, SavedMonitorConfig},
    output_registry::OutputRegistry,
    state::KylverState,
};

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputHeadData {
    /// Owning manager instance.
    pub manager_id: OutputManagerId,
    /// Stable compositor output identifier represented by this head.
    pub output_id: OutputId,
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
}

impl OutputHeadSnapshot {
    fn from_summary(info: &OutputSummary) -> Self {
        let current_mode = ModeSpec {
            width: info.width.max(1),
            height: info.height.max(1),
            refresh_mhz: info.refresh_mhz.max(1_000),
        };
        let modes = effective_modes(info, current_mode);
        let description = if info.description.trim().is_empty() {
            info.name.clone()
        } else {
            info.description.clone()
        };
        Self {
            identity: HeadIdentity {
                name: info.name.clone(),
                description,
                physical_width_mm: info.physical_width_mm,
                physical_height_mm: info.physical_height_mm,
                make: info.make.clone(),
                model: info.model.clone(),
                serial: info.serial.clone(),
            },
            modes,
            enabled: info.enabled,
            current_mode,
            x: info.x,
            y: info.y,
            transform: info.transform % 4,
            scale_120: info.scale_120.clamp(60, 480),
        }
    }
}

fn effective_modes(info: &OutputSummary, current_mode: ModeSpec) -> Vec<ModeSpec> {
    let mut modes = Vec::with_capacity(info.available_modes.len() + 1);
    for m in &info.available_modes {
        let spec = ModeSpec {
            width: m.width.max(1),
            height: m.height.max(1),
            refresh_mhz: m.refresh_mhz.max(1_000),
        };
        if !modes.contains(&spec) {
            modes.push(spec);
        }
    }
    if !modes.contains(&current_mode) {
        modes.push(current_mode);
    }
    modes
}

fn snapshot_registry(outputs: &OutputRegistry) -> BTreeMap<OutputId, OutputHeadSnapshot> {
    outputs
        .iter()
        .map(|managed| (managed.id, OutputHeadSnapshot::from_summary(&managed.info)))
        .collect()
}

struct BoundMode {
    spec: ModeSpec,
    resource: ZwlrOutputModeV1,
}

struct BoundHead {
    resource: ZwlrOutputHeadV1,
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
    heads: BTreeMap<OutputId, ConfiguredHead>,
}

/// Compositor-side server state for `zwlr_output_management_v1` (v4).
pub struct OutputManagementState {
    serial: u32,
    next_manager_id: u64,
    next_config_id: u64,
    suppress_sync: bool,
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

    /// Returns the number of currently bound live `zwlr_output_manager_v1` clients.
    #[must_use]
    pub fn bound_manager_count(&self) -> usize {
        self.managers.len()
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

    let mut disconnected = Vec::new();
    for (&manager_id, bound) in &mut state.output_management.managers {
        let Some(client) = bound.resource.client() else {
            disconnected.push(manager_id);
            continue;
        };

        sync_single_manager(manager_id, bound, &current, &dhandle, &client, serial);
    }

    for manager_id in disconnected {
        state.output_management.managers.remove(&manager_id);
        state
            .output_management
            .configs
            .retain(|_, cfg| cfg.manager_id != manager_id);
    }
}

fn sync_single_manager(
    manager_id: OutputManagerId,
    bound: &mut BoundManager,
    current: &BTreeMap<OutputId, OutputHeadSnapshot>,
    dhandle: &DisplayHandle,
    client: &Client,
    serial: u32,
) {
    let mut changed = false;

    // 1. Finish heads that disappeared or whose immutable identity changed.
    let to_remove: Vec<OutputId> = bound
        .heads
        .iter()
        .filter(|(out_id, existing)| {
            current
                .get(out_id)
                .is_none_or(|snap| snap.identity != existing.last_sent.identity)
        })
        .map(|(&out_id, _)| out_id)
        .collect();

    for out_id in to_remove {
        if let Some(existing) = bound.heads.remove(&out_id) {
            for mode in existing.modes {
                mode.resource.finished();
            }
            existing.resource.finished();
            changed = true;
        }
    }

    // 2. Create newly added heads or emit diffs for existing heads.
    for (&out_id, snap) in current {
        if let Some(existing) = bound.heads.get_mut(&out_id) {
            if update_bound_head(manager_id, out_id, existing, snap, dhandle, client) {
                changed = true;
            }
        } else if let Some(new_head) =
            create_bound_head(manager_id, out_id, &bound.resource, snap, dhandle, client)
        {
            bound.heads.insert(out_id, new_head);
            changed = true;
        }
    }

    if changed {
        bound.resource.done(serial);
    }
}

fn create_bound_head(
    manager_id: OutputManagerId,
    output_id: OutputId,
    manager: &ZwlrOutputManagerV1,
    snap: &OutputHeadSnapshot,
    dhandle: &DisplayHandle,
    client: &Client,
) -> Option<BoundHead> {
    let head_version = manager.version();
    let head_res = client
        .create_resource::<ZwlrOutputHeadV1, OutputHeadData, KylverState>(
            dhandle,
            head_version,
            OutputHeadData {
                manager_id,
                output_id,
            },
        )
        .ok()?;
    manager.head(&head_res);

    head_res.name(snap.identity.name.clone());
    head_res.description(snap.identity.description.clone());
    if snap.identity.physical_width_mm > 0 && snap.identity.physical_height_mm > 0 {
        let pw = i32::try_from(snap.identity.physical_width_mm).unwrap_or(i32::MAX);
        let ph = i32::try_from(snap.identity.physical_height_mm).unwrap_or(i32::MAX);
        head_res.physical_size(pw, ph);
    }
    if head_version >= 2 {
        if !snap.identity.make.is_empty() {
            head_res.make(snap.identity.make.clone());
        }
        if !snap.identity.model.is_empty() {
            head_res.model(snap.identity.model.clone());
        }
        if !snap.identity.serial.is_empty() {
            head_res.serial_number(snap.identity.serial.clone());
        }
    }

    let mode_version = head_version.min(3);
    let mut bound_modes = Vec::with_capacity(snap.modes.len());
    for (idx, &spec) in snap.modes.iter().enumerate() {
        if let Some(bm) = create_bound_mode(
            manager_id,
            output_id,
            &head_res,
            spec,
            idx == 0,
            mode_version,
            dhandle,
            client,
        ) {
            bound_modes.push(bm);
        }
    }

    head_res.enabled(i32::from(snap.enabled));
    if snap.enabled {
        if let Some(cur) = bound_modes.iter().find(|m| m.spec == snap.current_mode) {
            head_res.current_mode(&cur.resource);
        }
        head_res.position(snap.x, snap.y);
        head_res.transform(quarter_turns_to_wl_transform(snap.transform));
        head_res.scale(f64::from(snap.scale_120) / 120.0);
        if head_version >= 4 {
            head_res.adaptive_sync(AdaptiveSyncState::Disabled);
        }
    }

    Some(BoundHead {
        resource: head_res,
        modes: bound_modes,
        last_sent: snap.clone(),
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal mode resource factory passes protocol context directly without wrapper allocation"
)]
fn create_bound_mode(
    manager_id: OutputManagerId,
    output_id: OutputId,
    head_res: &ZwlrOutputHeadV1,
    spec: ModeSpec,
    preferred: bool,
    mode_version: u32,
    dhandle: &DisplayHandle,
    client: &Client,
) -> Option<BoundMode> {
    let mode_res = client
        .create_resource::<ZwlrOutputModeV1, OutputModeData, KylverState>(
            dhandle,
            mode_version,
            OutputModeData {
                manager_id,
                output_id,
                spec,
            },
        )
        .ok()?;
    head_res.mode(&mode_res);
    let w = i32::try_from(spec.width).unwrap_or(i32::MAX);
    let h = i32::try_from(spec.height).unwrap_or(i32::MAX);
    mode_res.size(w, h);
    if spec.refresh_mhz > 0 {
        let hz = i32::try_from(spec.refresh_mhz).unwrap_or(i32::MAX);
        mode_res.refresh(hz);
    }
    if preferred {
        mode_res.preferred();
    }
    Some(BoundMode {
        spec,
        resource: mode_res,
    })
}

fn update_bound_head(
    manager_id: OutputManagerId,
    output_id: OutputId,
    existing: &mut BoundHead,
    next: &OutputHeadSnapshot,
    dhandle: &DisplayHandle,
    client: &Client,
) -> bool {
    if existing.last_sent == *next {
        return false;
    }

    let head_version = existing.resource.version();
    let mode_version = head_version.min(3);
    let mut mode_recreated_current = false;

    if existing.last_sent.modes != next.modes {
        let next_set: BTreeSet<ModeSpec> = next.modes.iter().copied().collect();
        let mut retained = Vec::with_capacity(next.modes.len());
        for mode in existing.modes.drain(..) {
            if next_set.contains(&mode.spec) {
                retained.push(mode);
            } else {
                mode.resource.finished();
            }
        }
        existing.modes = retained;

        for (idx, &spec) in next.modes.iter().enumerate() {
            if !existing.modes.iter().any(|m| m.spec == spec)
                && let Some(bm) = create_bound_mode(
                    manager_id,
                    output_id,
                    &existing.resource,
                    spec,
                    idx == 0,
                    mode_version,
                    dhandle,
                    client,
                )
            {
                if spec == next.current_mode {
                    mode_recreated_current = true;
                }
                existing.modes.push(bm);
            }
        }
    }

    let newly_enabled = !existing.last_sent.enabled && next.enabled;
    if existing.last_sent.enabled != next.enabled {
        existing.resource.enabled(i32::from(next.enabled));
    }

    if next.enabled {
        if (newly_enabled
            || mode_recreated_current
            || existing.last_sent.current_mode != next.current_mode)
            && let Some(cur) = existing.modes.iter().find(|m| m.spec == next.current_mode)
        {
            existing.resource.current_mode(&cur.resource);
        }
        if newly_enabled || existing.last_sent.x != next.x || existing.last_sent.y != next.y {
            existing.resource.position(next.x, next.y);
        }
        if newly_enabled || existing.last_sent.transform != next.transform {
            existing
                .resource
                .transform(quarter_turns_to_wl_transform(next.transform));
        }
        if newly_enabled || existing.last_sent.scale_120 != next.scale_120 {
            existing.resource.scale(f64::from(next.scale_120) / 120.0);
        }
        if newly_enabled && head_version >= 4 {
            existing.resource.adaptive_sync(AdaptiveSyncState::Disabled);
        }
    }

    existing.last_sent = next.clone();
    true
}

struct PlannedHeadUpdate {
    output_id: OutputId,
    next_summary: OutputSummary,
    pending_change: PendingOutputChange,
}

enum ValidationOutcome {
    Cancelled,
    ProtocolError(ConfigError, String),
    Failed(String),
    Valid(Vec<PlannedHeadUpdate>),
}

fn validate_configuration(state: &KylverState, config: &PendingConfiguration) -> ValidationOutcome {
    if config.serial != state.output_management.serial {
        return ValidationOutcome::Cancelled;
    }

    // Spec: omitting any currently known head is a protocol error (`unconfigured_head`).
    for managed in state.outputs.iter() {
        if !config.heads.contains_key(&managed.id) {
            return ValidationOutcome::ProtocolError(
                ConfigError::UnconfiguredHead,
                format!(
                    "output `{}` was omitted from configuration",
                    managed.info.name
                ),
            );
        }
    }

    if config.foreign_head_error {
        return ValidationOutcome::Failed(
            "configuration referenced a head belonging to another manager".to_owned(),
        );
    }

    // Reject disabling all outputs.
    let enabled_ids: BTreeSet<OutputId> = config
        .heads
        .iter()
        .filter_map(|(&out_id, cfg)| matches!(cfg, ConfiguredHead::Enabled(_)).then_some(out_id))
        .collect();
    if enabled_ids.is_empty() {
        return ValidationOutcome::Failed("cannot disable all outputs".to_owned());
    }

    // Determine connector names of outputs that will be disabled so any surviving mirrors
    // targeting them are cleared cleanly.
    let disabled_names: BTreeSet<String> = config
        .heads
        .iter()
        .filter_map(|(&out_id, cfg)| {
            matches!(cfg, ConfiguredHead::Disabled)
                .then(|| state.outputs.get(out_id).map(|m| m.info.name.clone()))
                .flatten()
        })
        .collect();

    let mut planned = Vec::with_capacity(config.heads.len());

    for (&output_id, head_cfg) in &config.heads {
        let Some(managed) = state.outputs.get(output_id) else {
            return ValidationOutcome::Cancelled;
        };

        let mut next = managed.info.clone();
        match head_cfg {
            ConfiguredHead::Disabled => {
                next.enabled = false;
                next.mirror_of = None;
            }
            ConfiguredHead::Enabled(edits) => {
                next.enabled = true;
                if let Some(ref target) = next.mirror_of
                    && disabled_names.contains(target)
                {
                    next.mirror_of = None;
                }

                if let Some(mode_req) = edits.mode {
                    match mode_req {
                        RequestedMode::Listed(spec) => {
                            let current = ModeSpec {
                                width: managed.info.width.max(1),
                                height: managed.info.height.max(1),
                                refresh_mhz: managed.info.refresh_mhz.max(1_000),
                            };
                            let supported = effective_modes(&managed.info, current);
                            if !supported.contains(&spec) {
                                return ValidationOutcome::Failed(format!(
                                    "requested mode {}x{}@{}mHz is not available on `{}`",
                                    spec.width, spec.height, spec.refresh_mhz, managed.info.name
                                ));
                            }
                            next.width = spec.width;
                            next.height = spec.height;
                            next.refresh_mhz = spec.refresh_mhz;
                        }
                        RequestedMode::Custom {
                            width,
                            height,
                            refresh_mhz,
                        } => {
                            if width == 0 || height == 0 {
                                return ValidationOutcome::Failed(
                                    "custom mode dimensions must be positive".to_owned(),
                                );
                            }
                            let resolved_refresh = if refresh_mhz == 0 {
                                managed
                                    .info
                                    .available_modes
                                    .iter()
                                    .filter(|m| m.width == width && m.height == height)
                                    .map(|m| m.refresh_mhz)
                                    .max()
                                    .unwrap_or_else(|| managed.info.refresh_mhz.max(60_000))
                            } else if refresh_mhz < 1_000 {
                                return ValidationOutcome::Failed(format!(
                                    "custom mode refresh {refresh_mhz}mHz must be >= 1000mHz"
                                ));
                            } else {
                                refresh_mhz
                            };
                            next.width = width;
                            next.height = height;
                            next.refresh_mhz = resolved_refresh;
                            let custom_summary = OutputModeSummary {
                                width,
                                height,
                                refresh_mhz: resolved_refresh,
                            };
                            if !next.available_modes.contains(&custom_summary) {
                                next.available_modes.push(custom_summary);
                            }
                        }
                    }
                }

                if let Some((x, y)) = edits.position {
                    next.x = x;
                    next.y = y;
                }

                if let Some(wl_transform) = edits.transform {
                    let Some(turns) = wl_transform_to_quarter_turns(wl_transform) else {
                        return ValidationOutcome::Failed(format!(
                            "transform {wl_transform:?} is not supported on `{}`",
                            managed.info.name
                        ));
                    };
                    next.transform = turns;
                }

                if let Some(scale_120) = edits.scale_120 {
                    next.scale_120 = scale_120;
                }

                if let Some(AdaptiveSyncState::Enabled) = edits.adaptive_sync {
                    return ValidationOutcome::Failed(format!(
                        "adaptive sync is not supported on `{}`",
                        managed.info.name
                    ));
                }
            }
        }

        let pending_change = PendingOutputChange {
            name: next.name.clone(),
            width: next.width,
            height: next.height,
            refresh_mhz: next.refresh_mhz,
            scale_120: next.scale_120,
            transform: next.transform,
            x: next.x,
            y: next.y,
            enabled: next.enabled,
            mirror_of: next.mirror_of.clone(),
        };

        planned.push(PlannedHeadUpdate {
            output_id,
            next_summary: next,
            pending_change,
        });
    }

    // Ensure at least one independent (enabled and non-mirrored) output remains.
    let independent_count = planned
        .iter()
        .filter(|p| p.next_summary.enabled && p.next_summary.mirror_of.is_none())
        .count();
    if independent_count == 0 {
        return ValidationOutcome::Failed(
            "configuration leaves zero independent enabled outputs".to_owned(),
        );
    }

    if let Some(validator) = state.output_management.validator.as_ref() {
        let changes: Vec<PendingOutputChange> =
            planned.iter().map(|p| p.pending_change.clone()).collect();
        if let Err(reason) = validator(&changes) {
            return ValidationOutcome::Failed(reason);
        }
    }

    ValidationOutcome::Valid(planned)
}

fn handle_config_commit(
    state: &mut KylverState,
    resource: &ZwlrOutputConfigurationV1,
    config_id: OutputConfigId,
    apply: bool,
) {
    let Some(cfg) = state.output_management.configs.get_mut(&config_id) else {
        return;
    };
    if cfg.used {
        resource.post_error(
            ConfigError::AlreadyUsed,
            "configuration has already been tested or applied",
        );
        return;
    }
    cfg.used = true;

    let outcome = {
        let Some(cfg_ref) = state.output_management.configs.get(&config_id) else {
            return;
        };
        validate_configuration(state, cfg_ref)
    };

    match outcome {
        ValidationOutcome::Cancelled => {
            debug!(
                ?config_id,
                apply, "zwlr_output_configuration_v1 cancelled due to stale serial"
            );
            resource.cancelled();
        }
        ValidationOutcome::ProtocolError(err, msg) => {
            warn!(?config_id, ?err, %msg, "zwlr_output_configuration_v1 protocol error");
            resource.post_error(err, msg);
        }
        ValidationOutcome::Failed(reason) => {
            debug!(?config_id, apply, %reason, "zwlr_output_configuration_v1 failed");
            resource.failed();
        }
        ValidationOutcome::Valid(mut planned) => {
            if !apply {
                resource.succeeded();
                return;
            }

            // Apply enabled heads first, then disabled heads so swapping the sole active monitor
            // never trips the "cannot disable last active monitor" guard mid-batch.
            planned.sort_by_key(|p| !p.next_summary.enabled);

            let rollback: Vec<(OutputId, OutputSummary)> = planned
                .iter()
                .filter_map(|p| {
                    state
                        .outputs
                        .get(p.output_id)
                        .map(|m| (p.output_id, m.info.clone()))
                })
                .collect();

            state.output_management.suppress_sync = true;
            let mut apply_err: Option<String> = None;
            let mut applied_count = 0usize;

            for item in &planned {
                if let Err(err) =
                    state.reconfigure_output(item.output_id, item.next_summary.clone())
                {
                    apply_err = Some(err);
                    break;
                }
                applied_count += 1;
            }

            if let Some(err) = apply_err {
                warn!(error = %err, "atomic zwlr_output_configuration_v1::apply failed; rolling back");
                for (out_id, prev_summary) in rollback.into_iter().take(applied_count) {
                    let _ = state.reconfigure_output(out_id, prev_summary);
                }
                state.output_management.suppress_sync = false;
                resource.failed();
                return;
            }

            for item in &planned {
                let changed = rollback
                    .iter()
                    .find(|(id, _)| *id == item.output_id)
                    .is_none_or(|(_, prev)| {
                        prev.width != item.next_summary.width
                            || prev.height != item.next_summary.height
                            || prev.refresh_mhz != item.next_summary.refresh_mhz
                            || prev.scale_120 != item.next_summary.scale_120
                            || prev.transform != item.next_summary.transform
                            || prev.x != item.next_summary.x
                            || prev.y != item.next_summary.y
                            || prev.enabled != item.next_summary.enabled
                            || prev.mirror_of != item.next_summary.mirror_of
                    });
                if !changed {
                    continue;
                }
                if let Some(managed) = state.outputs.get_mut(item.output_id) {
                    managed.pending_change = Some(item.pending_change.clone());
                }
                let saved = SavedMonitorConfig {
                    name: item.next_summary.name.clone(),
                    width: Some(item.next_summary.width),
                    height: Some(item.next_summary.height),
                    refresh_mhz: Some(item.next_summary.refresh_mhz),
                    scale_120: Some(item.next_summary.scale_120),
                    transform: Some(item.next_summary.transform),
                    x: Some(item.next_summary.x),
                    y: Some(item.next_summary.y),
                    mirror_of: item.next_summary.mirror_of.clone(),
                    enabled: Some(item.next_summary.enabled),
                    serial: (!item.next_summary.serial.trim().is_empty())
                        .then(|| item.next_summary.serial.clone()),
                };
                if let Err(err) = state.monitor_store.upsert_and_save(saved) {
                    warn!(error = %err, "failed to persist monitors.toml during zwlr_output_management apply");
                }
            }

            state.output_management.suppress_sync = false;
            resource.succeeded();
            sync_outputs(state);
        }
    }
}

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
        let manager_id = state.output_management.allocate_manager_id();
        let manager_res = data_init.init(resource, manager_id);

        let current = snapshot_registry(&state.outputs);
        state.output_management.last_snapshot = current.clone();
        let serial = state.output_management.serial;

        let mut heads = BTreeMap::new();
        for (&out_id, snap) in &current {
            if let Some(bound_head) =
                create_bound_head(manager_id, out_id, &manager_res, snap, handle, client)
            {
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
        state.output_management.managers.remove(manager_id);
        state
            .output_management
            .configs
            .retain(|_, cfg| cfg.manager_id != *manager_id);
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
        if matches!(request, zwlr_output_head_v1::Request::Release)
            && let Some(bound) = state.output_management.managers.get_mut(&data.manager_id)
            && bound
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
        if matches!(request, zwlr_output_mode_v1::Request::Release)
            && let Some(bound) = state.output_management.managers.get_mut(&data.manager_id)
            && let Some(head) = bound.heads.get_mut(&data.output_id)
        {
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
        match request {
            zwlr_output_configuration_v1::Request::EnableHead { id, head } => {
                let head_data = head
                    .data::<OutputHeadData>()
                    .copied()
                    .unwrap_or(OutputHeadData {
                        manager_id: OutputManagerId(0),
                        output_id: OutputId(0),
                    });
                let _cfg_head = data_init.init(
                    id,
                    OutputConfigHeadData {
                        config_id: *config_id,
                        manager_id: head_data.manager_id,
                        output_id: head_data.output_id,
                    },
                );

                let Some(cfg) = state.output_management.configs.get_mut(config_id) else {
                    return;
                };
                if cfg.used {
                    resource.post_error(
                        ConfigError::AlreadyUsed,
                        "enable_head sent after configuration was tested or applied",
                    );
                    return;
                }
                if head_data.manager_id != cfg.manager_id {
                    cfg.foreign_head_error = true;
                    return;
                }
                if cfg.heads.contains_key(&head_data.output_id) {
                    resource.post_error(
                        ConfigError::AlreadyConfiguredHead,
                        format!("head {:?} was already configured", head_data.output_id),
                    );
                    return;
                }
                cfg.heads.insert(
                    head_data.output_id,
                    ConfiguredHead::Enabled(HeadConfigEdits::default()),
                );
            }
            zwlr_output_configuration_v1::Request::DisableHead { head } => {
                let Some(head_data) = head.data::<OutputHeadData>().copied() else {
                    return;
                };
                let Some(cfg) = state.output_management.configs.get_mut(config_id) else {
                    return;
                };
                if cfg.used {
                    resource.post_error(
                        ConfigError::AlreadyUsed,
                        "disable_head sent after configuration was tested or applied",
                    );
                    return;
                }
                if head_data.manager_id != cfg.manager_id {
                    cfg.foreign_head_error = true;
                    return;
                }
                if cfg.heads.contains_key(&head_data.output_id) {
                    resource.post_error(
                        ConfigError::AlreadyConfiguredHead,
                        format!("head {:?} was already configured", head_data.output_id),
                    );
                    return;
                }
                cfg.heads
                    .insert(head_data.output_id, ConfiguredHead::Disabled);
            }
            zwlr_output_configuration_v1::Request::Test => {
                handle_config_commit(state, resource, *config_id, false);
            }
            zwlr_output_configuration_v1::Request::Apply => {
                handle_config_commit(state, resource, *config_id, true);
            }
            zwlr_output_configuration_v1::Request::Destroy => {
                state.output_management.configs.remove(config_id);
            }
            _ => {}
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

        match request {
            zwlr_output_configuration_head_v1::Request::SetMode { mode } => {
                if edits.mode.is_some() {
                    resource.post_error(
                        ConfigHeadError::AlreadySet,
                        "mode has already been set on this head configuration",
                    );
                    return;
                }
                let Some(mode_data) = mode.data::<OutputModeData>().copied() else {
                    resource.post_error(ConfigHeadError::InvalidMode, "mode resource is unknown");
                    return;
                };
                if mode_data.manager_id != data.manager_id || mode_data.output_id != data.output_id
                {
                    resource.post_error(
                        ConfigHeadError::InvalidMode,
                        "mode does not belong to the configured head",
                    );
                    return;
                }
                edits.mode = Some(RequestedMode::Listed(mode_data.spec));
            }
            zwlr_output_configuration_head_v1::Request::SetCustomMode {
                width,
                height,
                refresh,
            } => {
                if edits.mode.is_some() {
                    resource.post_error(
                        ConfigHeadError::AlreadySet,
                        "mode has already been set on this head configuration",
                    );
                    return;
                }
                if width <= 0 || height <= 0 || refresh < 0 {
                    resource.post_error(
                        ConfigHeadError::InvalidCustomMode,
                        format!("invalid custom mode {width}x{height}@{refresh}mHz"),
                    );
                    return;
                }
                edits.mode = Some(RequestedMode::Custom {
                    width: u32::try_from(width).unwrap_or(1),
                    height: u32::try_from(height).unwrap_or(1),
                    refresh_mhz: u32::try_from(refresh).unwrap_or(0),
                });
            }
            zwlr_output_configuration_head_v1::Request::SetPosition { x, y } => {
                if edits.position.is_some() {
                    resource.post_error(
                        ConfigHeadError::AlreadySet,
                        "position has already been set on this head configuration",
                    );
                    return;
                }
                edits.position = Some((x, y));
            }
            zwlr_output_configuration_head_v1::Request::SetTransform { transform } => {
                if edits.transform.is_some() {
                    resource.post_error(
                        ConfigHeadError::AlreadySet,
                        "transform has already been set on this head configuration",
                    );
                    return;
                }
                match transform {
                    WEnum::Value(val) => {
                        edits.transform = Some(val);
                    }
                    WEnum::Unknown(raw) => {
                        resource.post_error(
                            ConfigHeadError::InvalidTransform,
                            format!("unknown wl_output.transform value {raw}"),
                        );
                    }
                }
            }
            zwlr_output_configuration_head_v1::Request::SetScale { scale } => {
                if edits.scale_120.is_some() {
                    resource.post_error(
                        ConfigHeadError::AlreadySet,
                        "scale has already been set on this head configuration",
                    );
                    return;
                }
                let Some(scale_120) = scale_to_scale_120(scale) else {
                    resource.post_error(
                        ConfigHeadError::InvalidScale,
                        format!("scale must be positive and finite, got {scale}"),
                    );
                    return;
                };
                edits.scale_120 = Some(scale_120);
            }
            zwlr_output_configuration_head_v1::Request::SetAdaptiveSync { state: vrr } => {
                if edits.adaptive_sync.is_some() {
                    resource.post_error(
                        ConfigHeadError::AlreadySet,
                        "adaptive_sync has already been set on this head configuration",
                    );
                    return;
                }
                match vrr {
                    WEnum::Value(val) => {
                        edits.adaptive_sync = Some(val);
                    }
                    WEnum::Unknown(raw) => {
                        resource.post_error(
                            ConfigHeadError::InvalidAdaptiveSyncState,
                            format!("unknown adaptive_sync_state value {raw}"),
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        ffi::CString,
        os::{fd::OwnedFd, unix::net::UnixStream},
        sync::{Arc, Mutex},
    };

    use kylver_core::Size;
    use kylver_protocol::ipc::{OutputModeSummary, OutputSummary};
    use smithay::reexports::{
        wayland_protocols_wlr::output_management::v1::server::{
            zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1 as ServerCfgHead,
            zwlr_output_configuration_v1::ZwlrOutputConfigurationV1 as ServerCfg,
            zwlr_output_head_v1::ZwlrOutputHeadV1 as ServerHead,
            zwlr_output_manager_v1::ZwlrOutputManagerV1 as ServerMgr,
            zwlr_output_mode_v1::ZwlrOutputModeV1 as ServerMode,
        },
        wayland_server::{Display, Resource},
    };
    use tempfile::TempDir;
    use wayland_client::{
        Connection, Dispatch, Proxy, QueueHandle,
        backend::{
            Backend, ObjectData, ObjectId as ClientObjectId,
            protocol::{Argument, Message},
        },
        protocol::wl_registry,
    };

    use super::{quarter_turns_to_wl_transform, scale_to_scale_120, wl_transform_to_quarter_turns};
    use crate::{
        monitors::MonitorConfigStore,
        state::{ClientState, KylverState},
    };

    #[derive(Clone, Debug, Default)]
    struct ClientModeRecord {
        id: Option<ClientObjectId>,
        width: i32,
        height: i32,
        refresh: i32,
        preferred: bool,
        finished: bool,
    }

    #[derive(Clone, Debug, Default)]
    struct ClientHeadRecord {
        id: Option<ClientObjectId>,
        name: String,
        description: String,
        physical_size: Option<(i32, i32)>,
        make: String,
        model: String,
        serial_number: String,
        enabled: bool,
        position: (i32, i32),
        transform: i32,
        scale_fixed: i32,
        current_mode: Option<ClientObjectId>,
        modes: Vec<ClientObjectId>,
        finished: bool,
    }

    #[derive(Default)]
    struct ManagerLog {
        heads: HashMap<ClientObjectId, ClientHeadRecord>,
        modes: HashMap<ClientObjectId, ClientModeRecord>,
        done_serials: Vec<u32>,
        finished: bool,
    }

    #[derive(Default)]
    struct ConfigResultLog {
        succeeded: bool,
        failed: bool,
        cancelled: bool,
    }

    struct ModeObjData {
        log: Arc<Mutex<ManagerLog>>,
        mode_id: ClientObjectId,
    }

    impl ObjectData for ModeObjData {
        fn event(
            self: Arc<Self>,
            _backend: &Backend,
            msg: Message<ClientObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            let mut log = self.log.lock().expect("lock manager log");
            let entry = log.modes.entry(self.mode_id.clone()).or_default();
            entry.id = Some(self.mode_id.clone());
            match msg.opcode {
                0 => {
                    if let [Argument::Int(w), Argument::Int(h)] = msg.args.as_slice() {
                        entry.width = *w;
                        entry.height = *h;
                    }
                }
                1 => {
                    if let [Argument::Int(r)] = msg.args.as_slice() {
                        entry.refresh = *r;
                    }
                }
                2 => entry.preferred = true,
                3 => entry.finished = true,
                _ => {}
            }
            None
        }
        fn destroyed(&self, _: ClientObjectId) {}
    }

    struct HeadObjData {
        log: Arc<Mutex<ManagerLog>>,
        head_id: ClientObjectId,
    }

    impl ObjectData for HeadObjData {
        fn event(
            self: Arc<Self>,
            _backend: &Backend,
            msg: Message<ClientObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            let mut log = self.log.lock().expect("lock manager log");
            let entry = log.heads.entry(self.head_id.clone()).or_default();
            entry.id = Some(self.head_id.clone());
            match msg.opcode {
                0 => {
                    if let [Argument::Str(Some(s))] = msg.args.as_slice() {
                        entry.name = s.to_string_lossy().into_owned();
                    }
                }
                1 => {
                    if let [Argument::Str(Some(s))] = msg.args.as_slice() {
                        entry.description = s.to_string_lossy().into_owned();
                    }
                }
                2 => {
                    if let [Argument::Int(w), Argument::Int(h)] = msg.args.as_slice() {
                        entry.physical_size = Some((*w, *h));
                    }
                }
                3 => {
                    if let [Argument::NewId(mode_id)] = msg.args.as_slice() {
                        let mid = mode_id.clone();
                        entry.modes.push(mid.clone());
                        log.modes.entry(mid.clone()).or_default().id = Some(mid.clone());
                        return Some(Arc::new(ModeObjData {
                            log: Arc::clone(&self.log),
                            mode_id: mid,
                        }));
                    }
                }
                4 => {
                    if let [Argument::Int(en)] = msg.args.as_slice() {
                        entry.enabled = *en != 0;
                    }
                }
                5 => {
                    if let [Argument::Object(mid)] = msg.args.as_slice() {
                        entry.current_mode = Some(mid.clone());
                    }
                }
                6 => {
                    if let [Argument::Int(x), Argument::Int(y)] = msg.args.as_slice() {
                        entry.position = (*x, *y);
                    }
                }
                7 => {
                    if let [Argument::Int(t)] = msg.args.as_slice() {
                        entry.transform = *t;
                    }
                }
                8 => {
                    if let [Argument::Fixed(s)] = msg.args.as_slice() {
                        entry.scale_fixed = *s;
                    }
                }
                9 => entry.finished = true,
                10 => {
                    if let [Argument::Str(Some(s))] = msg.args.as_slice() {
                        entry.make = s.to_string_lossy().into_owned();
                    }
                }
                11 => {
                    if let [Argument::Str(Some(s))] = msg.args.as_slice() {
                        entry.model = s.to_string_lossy().into_owned();
                    }
                }
                12 => {
                    if let [Argument::Str(Some(s))] = msg.args.as_slice() {
                        entry.serial_number = s.to_string_lossy().into_owned();
                    }
                }
                _ => {}
            }
            None
        }
        fn destroyed(&self, _: ClientObjectId) {}
    }

    struct ManagerObjData(Arc<Mutex<ManagerLog>>);

    impl ObjectData for ManagerObjData {
        fn event(
            self: Arc<Self>,
            _backend: &Backend,
            msg: Message<ClientObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            let mut log = self.0.lock().expect("lock manager log");
            match msg.opcode {
                0 => {
                    if let [Argument::NewId(head_id)] = msg.args.as_slice() {
                        let hid = head_id.clone();
                        log.heads.entry(hid.clone()).or_default().id = Some(hid.clone());
                        return Some(Arc::new(HeadObjData {
                            log: Arc::clone(&self.0),
                            head_id: hid,
                        }));
                    }
                }
                1 => {
                    if let [Argument::Uint(serial)] = msg.args.as_slice() {
                        log.done_serials.push(*serial);
                    }
                }
                2 => log.finished = true,
                _ => {}
            }
            None
        }
        fn destroyed(&self, _: ClientObjectId) {}
    }

    struct ConfigObjData(Arc<Mutex<ConfigResultLog>>);

    impl ObjectData for ConfigObjData {
        fn event(
            self: Arc<Self>,
            _backend: &Backend,
            msg: Message<ClientObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            let mut log = self.0.lock().expect("lock config log");
            match msg.opcode {
                0 => log.succeeded = true,
                1 => log.failed = true,
                2 => log.cancelled = true,
                _ => {}
            }
            None
        }
        fn destroyed(&self, _: ClientObjectId) {}
    }

    struct NoopObjData;
    impl ObjectData for NoopObjData {
        fn event(
            self: Arc<Self>,
            _: &Backend,
            _: Message<ClientObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            None
        }
        fn destroyed(&self, _: ClientObjectId) {}
    }

    #[derive(Default)]
    struct RegClient {
        om_global: Option<(u32, u32)>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for RegClient {
        fn event(
            s: &mut Self,
            _: &wl_registry::WlRegistry,
            ev: wl_registry::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = ev
                && interface == "zwlr_output_manager_v1"
            {
                s.om_global = Some((name, version.min(4)));
            }
        }
    }

    struct OmHarness {
        conn: Connection,
        queue: wayland_client::EventQueue<RegClient>,
        state: RegClient,
        registry: wl_registry::WlRegistry,
    }

    impl OmHarness {
        fn connect(display: &mut Display<KylverState>) -> Self {
            let (server_sock, client_sock) = UnixStream::pair().expect("pair");
            display
                .handle()
                .insert_client(server_sock, Arc::new(ClientState::default()))
                .expect("insert client");
            let conn = Connection::from_socket(client_sock).expect("conn");
            let queue = conn.new_event_queue::<RegClient>();
            let qh = queue.handle();
            let registry = conn.display().get_registry(&qh, ());
            Self {
                conn,
                queue,
                state: RegClient::default(),
                registry,
            }
        }

        fn pump(&mut self, display: &mut Display<KylverState>, comp: &mut KylverState) {
            for _ in 0..8 {
                let _ = self.conn.flush();
                display.dispatch_clients(comp).expect("server dispatch");
                display.flush_clients().expect("server flush");
                if let Some(guard) = self.conn.prepare_read() {
                    let _ = guard.read();
                }
                self.queue
                    .dispatch_pending(&mut self.state)
                    .expect("client dispatch");
            }
        }

        fn bind_manager(&self) -> (ClientObjectId, Arc<Mutex<ManagerLog>>) {
            let (name, ver) = self
                .state
                .om_global
                .expect("zwlr_output_manager_v1 advertised");
            let log = Arc::new(Mutex::new(ManagerLog::default()));
            let mgr_id = self
                .conn
                .backend()
                .send_request(
                    Message {
                        sender_id: self.registry.id(),
                        opcode: 0,
                        args: [
                            Argument::Uint(name),
                            Argument::Str(Some(Box::new(
                                CString::new("zwlr_output_manager_v1").expect("cstring"),
                            ))),
                            Argument::Uint(ver),
                            Argument::NewId(ClientObjectId::null()),
                        ]
                        .into_iter()
                        .collect(),
                    },
                    Some(Arc::new(ManagerObjData(Arc::clone(&log)))),
                    Some((ServerMgr::interface(), ver)),
                )
                .expect("bind zwlr_output_manager_v1");
            // Keep reference to ServerHead/ServerMode so protocol interfaces are linked.
            let _ = (ServerHead::interface(), ServerMode::interface());
            (mgr_id, log)
        }

        fn create_config(
            &self,
            mgr_id: &ClientObjectId,
            serial: u32,
        ) -> (ClientObjectId, Arc<Mutex<ConfigResultLog>>) {
            let log = Arc::new(Mutex::new(ConfigResultLog::default()));
            let cfg_id = self
                .conn
                .backend()
                .send_request(
                    Message {
                        sender_id: mgr_id.clone(),
                        opcode: 0, // create_configuration(id, serial)
                        args: [
                            Argument::NewId(ClientObjectId::null()),
                            Argument::Uint(serial),
                        ]
                        .into_iter()
                        .collect(),
                    },
                    Some(Arc::new(ConfigObjData(Arc::clone(&log)))),
                    Some((ServerCfg::interface(), 4)),
                )
                .expect("create_configuration");
            (cfg_id, log)
        }

        fn enable_head(&self, cfg_id: &ClientObjectId, head_id: &ClientObjectId) -> ClientObjectId {
            self.conn
                .backend()
                .send_request(
                    Message {
                        sender_id: cfg_id.clone(),
                        opcode: 0, // enable_head(id, head)
                        args: [
                            Argument::NewId(ClientObjectId::null()),
                            Argument::Object(head_id.clone()),
                        ]
                        .into_iter()
                        .collect(),
                    },
                    Some(Arc::new(NoopObjData)),
                    Some((ServerCfgHead::interface(), 4)),
                )
                .expect("enable_head")
        }

        fn disable_head(&self, cfg_id: &ClientObjectId, head_id: &ClientObjectId) {
            let _ = self
                .conn
                .backend()
                .send_request(
                    Message {
                        sender_id: cfg_id.clone(),
                        opcode: 1, // disable_head(head)
                        args: [Argument::Object(head_id.clone())].into_iter().collect(),
                    },
                    None,
                    None,
                )
                .expect("disable_head");
        }
    }

    #[test]
    fn scale_and_transform_conversion_helpers() {
        assert_eq!(scale_to_scale_120(1.0), Some(120));
        assert_eq!(scale_to_scale_120(1.25), Some(150));
        assert_eq!(scale_to_scale_120(1.5), Some(180));
        assert_eq!(scale_to_scale_120(2.0), Some(240));
        assert_eq!(scale_to_scale_120(0.1), Some(60));
        assert_eq!(scale_to_scale_120(10.0), Some(480));
        assert_eq!(scale_to_scale_120(0.0), None);
        assert_eq!(scale_to_scale_120(-1.0), None);
        assert_eq!(scale_to_scale_120(f64::NAN), None);
        assert_eq!(scale_to_scale_120(f64::INFINITY), None);

        for turns in 0..4u8 {
            assert_eq!(
                wl_transform_to_quarter_turns(quarter_turns_to_wl_transform(turns)),
                Some(turns)
            );
        }
        assert_eq!(
            wl_transform_to_quarter_turns(
                smithay::reexports::wayland_server::protocol::wl_output::Transform::Flipped
            ),
            None
        );
    }

    #[test]
    fn wayland_output_management_enumerates_tests_applies_persists_and_rejects_stale_serial() {
        let tmp = TempDir::new().expect("tempdir");
        let monitors_path = tmp.path().join("monitors.toml");

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut comp = KylverState::new(
            display.handle(),
            "kylver-om-wire-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        comp.monitor_store = MonitorConfigStore::load_from_path(&monitors_path);

        // Configure primary output as `DP-1` and add a second virtual output `DP-2`.
        comp.configure_primary_output(OutputSummary {
            name: "DP-1".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 0,
            y: 0,
            transform: 0,
            physical_width_mm: 527,
            physical_height_mm: 296,
            make: "Dell".to_owned(),
            model: "U2419H".to_owned(),
            serial: "SER-DP1".to_owned(),
            description: "Dell U2419H".to_owned(),
            available_modes: vec![OutputModeSummary {
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
            }],
            enabled: true,
            ..OutputSummary::default()
        });
        let _dp2_id = comp.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 2560,
            height: 1440,
            refresh_mhz: 144_000,
            scale_120: 120,
            x: 1920,
            y: 0,
            transform: 0,
            physical_width_mm: 597,
            physical_height_mm: 336,
            make: "LG".to_owned(),
            model: "27GL850".to_owned(),
            serial: "SER-DP2".to_owned(),
            description: "LG 27GL850".to_owned(),
            available_modes: vec![
                OutputModeSummary {
                    width: 2560,
                    height: 1440,
                    refresh_mhz: 144_000,
                },
                OutputModeSummary {
                    width: 2560,
                    height: 1440,
                    refresh_mhz: 60_000,
                },
            ],
            enabled: true,
            ..OutputSummary::default()
        });

        let mut client = OmHarness::connect(&mut display);
        client.pump(&mut display, &mut comp);

        let (mgr_id, mgr_log) = client.bind_manager();
        client.pump(&mut display, &mut comp);

        let (initial_serial, dp1_head_id, dp2_head_id, dp2_60hz_mode_id) = {
            let log = mgr_log.lock().expect("lock log");
            assert_eq!(log.done_serials.len(), 1);
            assert_eq!(log.heads.len(), 2, "must enumerate 2 virtual heads");
            let dp1 = log
                .heads
                .values()
                .find(|h| h.name == "DP-1")
                .expect("DP-1 head");
            let dp2 = log
                .heads
                .values()
                .find(|h| h.name == "DP-2")
                .expect("DP-2 head");
            assert_eq!(dp1.make, "Dell");
            assert_eq!(dp1.physical_size, Some((527, 296)));
            assert_eq!(dp2.model, "27GL850");
            assert_eq!(dp2.serial_number, "SER-DP2");
            assert_eq!(dp2.modes.len(), 2);
            let mode_60 = dp2
                .modes
                .iter()
                .find(|mid| log.modes.get(*mid).is_some_and(|m| m.refresh == 60_000))
                .expect("60Hz mode on DP-2")
                .clone();
            (
                log.done_serials[0],
                dp1.id.clone().expect("dp1 id"),
                dp2.id.clone().expect("dp2 id"),
                mode_60,
            )
        };

        // 1. Run `test` to reposition & rescale DP-2 to 1.5x + Rotate90 + 60Hz.
        let (test_cfg, test_res) = client.create_config(&mgr_id, initial_serial);
        let _ch1 = client.enable_head(&test_cfg, &dp1_head_id);
        let ch2 = client.enable_head(&test_cfg, &dp2_head_id);
        let backend = client.conn.backend();
        let _ = backend
            .send_request(
                Message {
                    sender_id: ch2.clone(),
                    opcode: 0, // set_mode
                    args: [Argument::Object(dp2_60hz_mode_id.clone())]
                        .into_iter()
                        .collect(),
                },
                None,
                None,
            )
            .expect("set_mode");
        let _ = backend
            .send_request(
                Message {
                    sender_id: ch2.clone(),
                    opcode: 2, // set_position
                    args: [Argument::Int(1920), Argument::Int(120)]
                        .into_iter()
                        .collect(),
                },
                None,
                None,
            )
            .expect("set_position");
        let _ = backend
            .send_request(
                Message {
                    sender_id: ch2.clone(),
                    opcode: 3, // set_transform (wl_output::Transform::_90 = 1)
                    args: [Argument::Int(1)].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("set_transform");
        let _ = backend
            .send_request(
                Message {
                    sender_id: ch2,
                    opcode: 4, // set_scale (1.5 in wl_fixed 24.8 = 384)
                    args: [Argument::Fixed(384)].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("set_scale");
        let _ = backend
            .send_request(
                Message {
                    sender_id: test_cfg.clone(),
                    opcode: 3, // test
                    args: Default::default(),
                },
                None,
                None,
            )
            .expect("test");
        client.pump(&mut display, &mut comp);
        assert!(
            test_res.lock().expect("lock").succeeded,
            "test must emit succeeded"
        );
        // `test` must NOT mutate live output state or bump serial.
        assert_eq!(mgr_log.lock().expect("lock").done_serials.len(), 1);
        assert_eq!(
            comp.outputs
                .output_by_name("DP-2")
                .expect("DP-2")
                .info
                .scale_120,
            120
        );

        // 2. Run `apply` with the same changes.
        let (apply_cfg, apply_res) = client.create_config(&mgr_id, initial_serial);
        let _ah1 = client.enable_head(&apply_cfg, &dp1_head_id);
        let ah2 = client.enable_head(&apply_cfg, &dp2_head_id);
        let _ = backend
            .send_request(
                Message {
                    sender_id: ah2.clone(),
                    opcode: 0, // set_mode
                    args: [Argument::Object(dp2_60hz_mode_id)].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("set_mode");
        let _ = backend
            .send_request(
                Message {
                    sender_id: ah2.clone(),
                    opcode: 2, // set_position
                    args: [Argument::Int(1920), Argument::Int(120)]
                        .into_iter()
                        .collect(),
                },
                None,
                None,
            )
            .expect("set_position");
        let _ = backend
            .send_request(
                Message {
                    sender_id: ah2.clone(),
                    opcode: 3, // set_transform (_90 = 1)
                    args: [Argument::Int(1)].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("set_transform");
        let _ = backend
            .send_request(
                Message {
                    sender_id: ah2,
                    opcode: 4, // set_scale (1.5 -> 384 fixed -> 180/120)
                    args: [Argument::Fixed(384)].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("set_scale");
        let _ = backend
            .send_request(
                Message {
                    sender_id: apply_cfg,
                    opcode: 2, // apply
                    args: Default::default(),
                },
                None,
                None,
            )
            .expect("apply");
        client.pump(&mut display, &mut comp);

        assert!(
            apply_res.lock().expect("lock").succeeded,
            "apply must emit succeeded"
        );
        {
            let log = mgr_log.lock().expect("lock");
            assert_eq!(
                log.done_serials.len(),
                2,
                "apply must broadcast updated heads + new done(serial)"
            );
            assert!(log.done_serials[1] > initial_serial);
            let dp2 = log
                .heads
                .values()
                .find(|h| h.name == "DP-2")
                .expect("DP-2 updated");
            assert_eq!(dp2.position, (1920, 120));
            assert_eq!(dp2.transform, 1);
            assert_eq!(dp2.scale_fixed, 384);
        }

        // Verify CompositorSnapshot & persisted monitors.toml reflect the applied DP-2 settings!
        let snap = comp.compositor_snapshot();
        let snap_dp2 = snap
            .outputs
            .iter()
            .find(|o| o.name == "DP-2")
            .expect("DP-2 in snapshot");
        assert_eq!(snap_dp2.scale_120, 180);
        assert_eq!(snap_dp2.transform, 1);
        assert_eq!((snap_dp2.x, snap_dp2.y), (1920, 120));
        assert_eq!(snap_dp2.refresh_mhz, 60_000);

        let reloaded = MonitorConfigStore::load_from_path(&monitors_path);
        let saved_dp2 = reloaded.get("DP-2").expect("DP-2 saved in monitors.toml");
        assert_eq!(saved_dp2.scale_120, Some(180));
        assert_eq!(saved_dp2.transform, Some(1));
        assert_eq!(saved_dp2.x, Some(1920));
        assert_eq!(saved_dp2.y, Some(120));
        assert_eq!(saved_dp2.refresh_mhz, Some(60_000));

        // 3. Stale serial configuration must immediately receive `cancelled`!
        let (stale_cfg, stale_res) = client.create_config(&mgr_id, initial_serial);
        let _ = client.enable_head(&stale_cfg, &dp1_head_id);
        let _ = client.enable_head(&stale_cfg, &dp2_head_id);
        let _ = backend
            .send_request(
                Message {
                    sender_id: stale_cfg,
                    opcode: 2, // apply
                    args: Default::default(),
                },
                None,
                None,
            )
            .expect("stale apply");
        client.pump(&mut display, &mut comp);
        assert!(
            stale_res.lock().expect("lock").cancelled,
            "stale serial must receive cancelled"
        );

        // 4. Disabling all outputs must receive `failed`!
        let latest_serial = *mgr_log
            .lock()
            .expect("lock")
            .done_serials
            .last()
            .expect("latest serial");
        let (disable_all_cfg, disable_all_res) = client.create_config(&mgr_id, latest_serial);
        client.disable_head(&disable_all_cfg, &dp1_head_id);
        client.disable_head(&disable_all_cfg, &dp2_head_id);
        let _ = backend
            .send_request(
                Message {
                    sender_id: disable_all_cfg,
                    opcode: 3, // test
                    args: Default::default(),
                },
                None,
                None,
            )
            .expect("test disable all");
        client.pump(&mut display, &mut comp);
        assert!(
            disable_all_res.lock().expect("lock").failed,
            "disabling all outputs must emit failed"
        );

        // 5. Optional backend dry-run validator rejection causes `test` to emit `failed`.
        comp.output_management
            .set_validator(Some(Box::new(|_changes| {
                Err("simulated DRM TEST_ONLY bandwidth exceeded".to_owned())
            })));
        let (val_cfg, val_res) = client.create_config(&mgr_id, latest_serial);
        let _ = client.enable_head(&val_cfg, &dp1_head_id);
        let _ = client.enable_head(&val_cfg, &dp2_head_id);
        let _ = backend
            .send_request(
                Message {
                    sender_id: val_cfg,
                    opcode: 3, // test
                    args: Default::default(),
                },
                None,
                None,
            )
            .expect("test validator reject");
        client.pump(&mut display, &mut comp);
        assert!(
            val_res.lock().expect("lock").failed,
            "backend validator Err must emit failed"
        );
    }

    #[test]
    fn wayland_output_management_hotplug_broadcasts_and_stop_finishes_manager() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut comp = KylverState::new(
            display.handle(),
            "kylver-om-hotplug-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let mut client = OmHarness::connect(&mut display);
        client.pump(&mut display, &mut comp);
        let (mgr_id, mgr_log) = client.bind_manager();
        client.pump(&mut display, &mut comp);

        let serial0 = mgr_log.lock().expect("lock").done_serials[0];
        assert_eq!(mgr_log.lock().expect("lock").heads.len(), 1);

        // Hotplug a second monitor -> client receives new head + bumped serial.
        let hdmi_id = comp.add_output(OutputSummary {
            name: "HDMI-A-1".to_owned(),
            width: 3840,
            height: 2160,
            refresh_mhz: 60_000,
            scale_120: 240,
            x: 1920,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        });
        client.pump(&mut display, &mut comp);
        let serial1 = {
            let log = mgr_log.lock().expect("lock");
            assert_eq!(log.heads.len(), 2);
            assert!(
                log.heads
                    .values()
                    .any(|h| h.name == "HDMI-A-1" && !h.finished)
            );
            let s = *log.done_serials.last().expect("serial1");
            assert!(s > serial0);
            s
        };

        // Unplug HDMI-A-1 -> head receives `finished` + bumped serial.
        let _ = comp.remove_output(hdmi_id);
        client.pump(&mut display, &mut comp);
        {
            let log = mgr_log.lock().expect("lock");
            let hdmi = log
                .heads
                .values()
                .find(|h| h.name == "HDMI-A-1")
                .expect("HDMI head");
            assert!(hdmi.finished, "unplugged head must emit finished");
            assert!(*log.done_serials.last().expect("serial2") > serial1);
        }

        // Sending `stop` (opcode 1) emits `finished` on manager and unregisters it.
        let _ = client
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: mgr_id,
                    opcode: 1, // stop
                    args: Default::default(),
                },
                None,
                None,
            )
            .expect("stop");
        client.pump(&mut display, &mut comp);
        assert!(mgr_log.lock().expect("lock").finished);
        assert_eq!(comp.output_management.bound_manager_count(), 0);
    }

    #[test]
    fn wayland_output_management_posts_protocol_errors_on_duplicate_head_and_invalid_scale() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut comp = KylverState::new(
            display.handle(),
            "kylver-om-err-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        // 1. Duplicate enable_head triggers protocol error `already_configured_head`.
        let mut c1 = OmHarness::connect(&mut display);
        c1.pump(&mut display, &mut comp);
        let (mgr1, log1) = c1.bind_manager();
        c1.pump(&mut display, &mut comp);
        let (serial1, head1) = {
            let log = log1.lock().expect("lock");
            (
                log.done_serials[0],
                log.heads.keys().next().expect("head").clone(),
            )
        };
        let (cfg1, _res1) = c1.create_config(&mgr1, serial1);
        let _ = c1.enable_head(&cfg1, &head1);
        let _ = c1.enable_head(&cfg1, &head1);
        let _ = c1.conn.flush();
        display.dispatch_clients(&mut comp).expect("dispatch");
        display.flush_clients().expect("flush");
        if let Some(g) = c1.conn.prepare_read() {
            let _ = g.read();
        }
        assert!(
            c1.conn.protocol_error().is_some(),
            "duplicate enable_head must post protocol error"
        );

        // 2. Non-positive scale triggers protocol error `invalid_scale`.
        let mut c2 = OmHarness::connect(&mut display);
        c2.pump(&mut display, &mut comp);
        let (mgr2, log2) = c2.bind_manager();
        c2.pump(&mut display, &mut comp);
        let (serial2, head2) = {
            let log = log2.lock().expect("lock");
            (
                log.done_serials[0],
                log.heads.keys().next().expect("head").clone(),
            )
        };
        let (cfg2, _res2) = c2.create_config(&mgr2, serial2);
        let ch2 = c2.enable_head(&cfg2, &head2);
        let _ = c2
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: ch2,
                    opcode: 4, // set_scale(0.0)
                    args: [Argument::Fixed(0)].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("set_scale 0");
        let _ = c2.conn.flush();
        display.dispatch_clients(&mut comp).expect("dispatch");
        display.flush_clients().expect("flush");
        if let Some(g) = c2.conn.prepare_read() {
            let _ = g.read();
        }
        assert!(
            c2.conn.protocol_error().is_some(),
            "scale <= 0 must post protocol error invalid_scale"
        );
    }
}
