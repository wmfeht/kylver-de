//! Standard `zwlr_output_management_v1` (v4) protocol server for runtime multi-monitor discovery,
//! validation (`test`), and atomic reconfiguration (`apply`) by tools such as `wlr-randr`,
//! `kanshi`, and `nwg-displays`.
//!
//! This module is 100% safe Rust (zero `unsafe`).

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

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
        let adaptive_sync = if info.vrr_capable && info.vrr != crate::monitors::VrrMode::Off {
            AdaptiveSyncState::Enabled
        } else {
            AdaptiveSyncState::Disabled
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
            adaptive_sync,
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

        sync_single_manager(
            manager_id,
            bound,
            &current,
            &dhandle,
            &client,
            serial,
            &mut next_head_gen,
        );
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

fn sync_single_manager(
    manager_id: OutputManagerId,
    bound: &mut BoundManager,
    current: &BTreeMap<OutputId, OutputHeadSnapshot>,
    dhandle: &DisplayHandle,
    client: &Client,
    serial: u32,
    next_head_gen: &mut u64,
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
            existing.finished.store(true, Ordering::Relaxed);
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
        } else {
            let head_generation = *next_head_gen;
            *next_head_gen = next_head_gen.wrapping_add(1).max(1);
            if let Some(new_head) = create_bound_head(
                manager_id,
                out_id,
                head_generation,
                &bound.resource,
                snap,
                dhandle,
                client,
            ) {
                bound.heads.insert(out_id, new_head);
                changed = true;
            }
        }
    }

    if changed {
        bound.resource.done(serial);
    }
}

fn create_bound_head(
    manager_id: OutputManagerId,
    output_id: OutputId,
    head_generation: u64,
    manager: &ZwlrOutputManagerV1,
    snap: &OutputHeadSnapshot,
    dhandle: &DisplayHandle,
    client: &Client,
) -> Option<BoundHead> {
    let head_version = manager.version();
    let finished = Arc::new(AtomicBool::new(false));
    let head_res = client
        .create_resource::<ZwlrOutputHeadV1, OutputHeadData, KylverState>(
            dhandle,
            head_version,
            OutputHeadData {
                manager_id,
                output_id,
                head_generation,
                finished: Arc::clone(&finished),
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
            head_generation,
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
            head_res.adaptive_sync(snap.adaptive_sync);
        }
    }

    Some(BoundHead {
        resource: head_res,
        head_generation,
        finished,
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
    head_generation: u64,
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
                head_generation,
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
                    existing.head_generation,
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
        if (newly_enabled || existing.last_sent.adaptive_sync != next.adaptive_sync)
            && head_version >= 4
        {
            existing.resource.adaptive_sync(next.adaptive_sync);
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

    if config.stale_head_error {
        return ValidationOutcome::Failed(
            "configuration referenced a finished or stale head".to_owned(),
        );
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
                next.vrr_active = false;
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

                if let Some(adaptive_sync) = edits.adaptive_sync {
                    match adaptive_sync {
                        AdaptiveSyncState::Enabled => {
                            if !managed.info.vrr_capable {
                                return ValidationOutcome::Failed(format!(
                                    "adaptive sync is not supported on `{}`",
                                    managed.info.name
                                ));
                            }
                            next.vrr = crate::monitors::VrrMode::On;
                        }
                        AdaptiveSyncState::Disabled => {
                            next.vrr = crate::monitors::VrrMode::Off;
                            next.vrr_active = false;
                        }
                        _ => {
                            return ValidationOutcome::Failed(format!(
                                "unsupported adaptive sync state {adaptive_sync:?} on `{}`",
                                managed.info.name
                            ));
                        }
                    }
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
            vrr: next.vrr,
            tearing: next.tearing,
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

/// Returns the dependency-safe ordering rank for applying or rolling back an output summary:
/// 1. `0`: independent enabled heads (`enabled && mirror_of.is_none()`),
/// 2. `1`: mirrored enabled heads (`enabled && mirror_of.is_some()`),
/// 3. `2`: disabled heads (`!enabled`).
///
/// Applying or restoring heads in ascending rank guarantees that independent outputs are always
/// active before mirrors attach to them and before other outputs are disabled, avoiding transient
/// "cannot disable the last active monitor" or "cannot mirror disabled monitor" errors mid-batch.
fn restoration_order_rank(summary: &OutputSummary) -> u8 {
    if summary.enabled && summary.mirror_of.is_none() {
        0
    } else if summary.enabled {
        1
    } else {
        2
    }
}

/// Applies `planned` output reconfigurations atomically in dependency order, rolling back any
/// already-applied heads in dependency-safe [`restoration_order_rank`] order on partial failure.
///
/// Returns the pre-apply `(OutputId, OutputSummary)` snapshots on success so the caller can diff
/// which outputs changed.
fn apply_planned_outputs(
    state: &mut KylverState,
    planned: &mut [PlannedHeadUpdate],
) -> Result<Vec<(OutputId, OutputSummary)>, String> {
    planned.sort_by_key(|p| restoration_order_rank(&p.next_summary));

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
    let mut applied_ids: Vec<OutputId> = Vec::with_capacity(planned.len());

    for item in planned.iter() {
        if let Err(err) = state.reconfigure_output(item.output_id, item.next_summary.clone()) {
            apply_err = Some(err);
            break;
        }
        applied_ids.push(item.output_id);
    }

    if let Some(err) = apply_err {
        warn!(error = %err, "atomic zwlr_output_configuration_v1::apply failed; rolling back");
        let applied_set: BTreeSet<OutputId> = applied_ids.into_iter().collect();
        let mut to_restore: Vec<(OutputId, OutputSummary)> = rollback
            .into_iter()
            .filter(|(id, _)| applied_set.contains(id))
            .collect();
        to_restore.sort_by_key(|(_, prev)| restoration_order_rank(prev));
        for (out_id, prev_summary) in to_restore {
            if let Err(rb_err) = state.reconfigure_output(out_id, prev_summary) {
                warn!(
                    ?out_id,
                    error = %rb_err,
                    "unexpected failure while rolling back output during zwlr_output_configuration_v1::apply"
                );
            }
        }
        state.output_management.suppress_sync = false;
        return Err(err);
    }

    state.output_management.suppress_sync = false;
    Ok(rollback)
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

            let rollback = match apply_planned_outputs(state, &mut planned) {
                Ok(rollback) => rollback,
                Err(_) => {
                    resource.failed();
                    return;
                }
            };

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
                            || prev.vrr != item.next_summary.vrr
                    });
                if !changed {
                    continue;
                }
                let preserved_tearing =
                    if item.next_summary.tearing != crate::monitors::TearingPolicy::Off {
                        item.next_summary.tearing
                    } else {
                        state
                            .monitor_store
                            .get_for_output(
                                &item.next_summary.name,
                                (!item.next_summary.serial.trim().is_empty())
                                    .then_some(item.next_summary.serial.as_str()),
                            )
                            .map_or(crate::monitors::TearingPolicy::Off, |cfg| cfg.tearing)
                    };
                if let Some(managed) = state.outputs.get_mut(item.output_id) {
                    let mut pending = item.pending_change.clone();
                    pending.tearing = preserved_tearing;
                    managed.info.tearing = preserved_tearing;
                    managed.pending_change = Some(pending);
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
                    tearing: preserved_tearing,
                    vrr: item.next_summary.vrr,
                };
                if let Err(err) = state.monitor_store.upsert_and_save(saved) {
                    warn!(error = %err, "failed to persist monitors.toml during zwlr_output_management apply");
                }
            }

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
        // Flush any pending output changes to already-bound managers before binding the new
        // manager so existing clients are never starved.
        sync_outputs(state);

        let manager_id = state.output_management.allocate_manager_id();
        let manager_res = data_init.init(resource, manager_id);

        let current = snapshot_registry(&state.outputs);
        state.output_management.last_snapshot = current.clone();
        let serial = state.output_management.serial;

        let mut heads = BTreeMap::new();
        for (&out_id, snap) in &current {
            let head_generation = state.output_management.allocate_head_generation();
            if let Some(bound_head) = create_bound_head(
                manager_id,
                out_id,
                head_generation,
                &manager_res,
                snap,
                handle,
                client,
            ) {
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
            && head.head_generation == data.head_generation
        {
            head.modes.retain(|m| m.resource.id() != resource.id());
        }
    }
}

fn is_head_stale(
    state: &KylverState,
    manager_id: OutputManagerId,
    head: &ZwlrOutputHeadV1,
    head_data: &OutputHeadData,
) -> bool {
    if head_data.finished.load(Ordering::Relaxed) {
        return true;
    }
    if let Some(bound) = state.output_management.managers.get(&manager_id) {
        return !bound.heads.get(&head_data.output_id).is_some_and(|h| {
            h.resource.id() == head.id() && h.head_generation == head_data.head_generation
        });
    }
    false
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

                let Some(cfg_manager_id) = state
                    .output_management
                    .configs
                    .get(config_id)
                    .map(|c| c.manager_id)
                else {
                    return;
                };
                let stale_head = is_head_stale(state, cfg_manager_id, &head, &head_data);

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
                if stale_head {
                    cfg.stale_head_error = true;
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
                let Some(head_data) = head.data::<OutputHeadData>().cloned() else {
                    return;
                };
                let Some(cfg_manager_id) = state
                    .output_management
                    .configs
                    .get(config_id)
                    .map(|c| c.manager_id)
                else {
                    return;
                };
                let stale_head = is_head_stale(state, cfg_manager_id, &head, &head_data);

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
                if stale_head {
                    cfg.stale_head_error = true;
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
                if mode_data.manager_id != data.manager_id
                    || mode_data.output_id != data.output_id
                    || mode_data.head_generation != data.head_generation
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

    #[test]
    fn apply_planned_outputs_rolls_back_multi_head_enable_disable_swap_in_dependency_order() {
        use kylver_core::OutputId;

        use super::{PlannedHeadUpdate, apply_planned_outputs};
        use crate::monitors::PendingOutputChange;

        let display: Display<KylverState> = Display::new().expect("display");
        let mut comp = KylverState::new(
            display.handle(),
            "kylver-om-rollback-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        // Initial state:
        // - DP-1: enabled, independent
        // - DP-2: disabled
        // - DP-3: enabled, mirroring DP-1
        comp.configure_primary_output(OutputSummary {
            name: "DP-1".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            enabled: true,
            ..OutputSummary::default()
        });
        let dp1_id = comp.outputs.output_by_name("DP-1").expect("DP-1").id;
        let dp2_id = comp.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 2560,
            height: 1440,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1920,
            y: 0,
            enabled: false,
            ..OutputSummary::default()
        });
        let dp3_id = comp.add_output(OutputSummary {
            name: "DP-3".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            enabled: true,
            mirror_of: Some("DP-1".to_owned()),
            ..OutputSummary::default()
        });

        // Build a batch that swaps DP-2 -> enabled (rank 0), DP-3 -> independent enabled (rank 0),
        // DP-1 -> disabled (rank 2), and then injects a failing step (unknown OutputId(999), rank 2)
        // AFTER DP-2, DP-3, and DP-1 have already been mutated!
        let mut next_dp2 = comp.outputs.get(dp2_id).expect("DP-2").info.clone();
        next_dp2.enabled = true;
        let mut next_dp3 = comp.outputs.get(dp3_id).expect("DP-3").info.clone();
        next_dp3.mirror_of = None;
        let mut next_dp1 = comp.outputs.get(dp1_id).expect("DP-1").info.clone();
        next_dp1.enabled = false;
        let failing_unknown = OutputSummary {
            name: "BOGUS-1".to_owned(),
            width: 1280,
            height: 720,
            refresh_mhz: 60_000,
            enabled: false,
            ..OutputSummary::default()
        };

        let make_update = |output_id: OutputId, next_summary: OutputSummary| PlannedHeadUpdate {
            output_id,
            pending_change: PendingOutputChange {
                name: next_summary.name.clone(),
                width: next_summary.width,
                height: next_summary.height,
                refresh_mhz: next_summary.refresh_mhz,
                scale_120: next_summary.scale_120,
                transform: next_summary.transform,
                x: next_summary.x,
                y: next_summary.y,
                enabled: next_summary.enabled,
                mirror_of: next_summary.mirror_of.clone(),
                vrr: next_summary.vrr,
                tearing: next_summary.tearing,
            },
            next_summary,
        };

        let mut planned = vec![
            make_update(dp2_id, next_dp2),
            make_update(dp3_id, next_dp3),
            make_update(dp1_id, next_dp1),
            make_update(OutputId(999), failing_unknown),
        ];

        let err = apply_planned_outputs(&mut comp, &mut planned)
            .expect_err("unknown OutputId must fail mid-batch and trigger rollback");
        assert!(err.contains("unknown output id"));

        // Verify rollback restored exact prior state in dependency order:
        // DP-1 independent enabled first, DP-3 mirroring DP-1 second, DP-2 disabled last.
        let dp1_after = comp.outputs.get(dp1_id).expect("DP-1");
        let dp2_after = comp.outputs.get(dp2_id).expect("DP-2");
        let dp3_after = comp.outputs.get(dp3_id).expect("DP-3");
        assert!(dp1_after.enabled && dp1_after.mirror_of.is_none());
        assert!(!dp2_after.enabled);
        assert!(dp3_after.enabled && dp3_after.mirror_of == Some(dp1_id));
        assert_eq!(dp3_after.info.mirror_of.as_deref(), Some("DP-1"));
    }

    #[test]
    fn wayland_output_management_config_survives_manager_stop_and_disconnect_leaks_zero_state() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut comp = KylverState::new(
            display.handle(),
            "kylver-om-stop-cfg-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        // 1. Client creates configuration, calls `manager.stop()`, and STILL completes `apply`!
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

        let (cfg1, res1) = c1.create_config(&mgr1, serial1);
        let ch1 = c1.enable_head(&cfg1, &head1);
        let backend1 = c1.conn.backend();
        let _ = backend1
            .send_request(
                Message {
                    sender_id: ch1,
                    opcode: 4, // set_scale(1.5 -> 384 fixed)
                    args: [Argument::Fixed(384)].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("set_scale");
        // Stop manager BEFORE sending `apply` on the already-created configuration!
        let _ = backend1
            .send_request(
                Message {
                    sender_id: mgr1,
                    opcode: 1, // stop
                    args: Default::default(),
                },
                None,
                None,
            )
            .expect("stop");
        c1.pump(&mut display, &mut comp);
        assert!(log1.lock().expect("lock").finished);
        assert_eq!(comp.output_management.bound_manager_count(), 0);
        assert_eq!(comp.output_management.active_config_count(), 1);

        let _ = backend1
            .send_request(
                Message {
                    sender_id: cfg1.clone(),
                    opcode: 2, // apply
                    args: Default::default(),
                },
                None,
                None,
            )
            .expect("apply after stop");
        c1.pump(&mut display, &mut comp);
        assert!(
            res1.lock().expect("lock").succeeded,
            "config created before manager.stop() must still complete apply with succeeded"
        );
        assert_eq!(comp.primary_output().expect("primary").info.scale_120, 180);

        let _ = backend1
            .send_request(
                Message {
                    sender_id: cfg1,
                    opcode: 4, // destroy
                    args: Default::default(),
                },
                None,
                None,
            )
            .expect("destroy config");
        c1.pump(&mut display, &mut comp);
        assert_eq!(comp.output_management.active_config_count(), 0);

        // 2. Abrupt client disconnect while holding both manager and config leaks zero entries.
        let mut c2 = OmHarness::connect(&mut display);
        c2.pump(&mut display, &mut comp);
        let (mgr2, log2) = c2.bind_manager();
        c2.pump(&mut display, &mut comp);
        let serial2 = log2.lock().expect("lock").done_serials[0];
        let (_cfg2, _res2) = c2.create_config(&mgr2, serial2);
        c2.pump(&mut display, &mut comp);
        assert_eq!(comp.output_management.bound_manager_count(), 1);
        assert_eq!(comp.output_management.active_config_count(), 1);

        drop(c2);
        for _ in 0..4 {
            display.dispatch_clients(&mut comp).expect("dispatch");
            display.flush_clients().expect("flush");
        }
        assert_eq!(comp.output_management.bound_manager_count(), 0);
        assert_eq!(comp.output_management.active_config_count(), 0);
    }

    #[test]
    fn wayland_output_management_rejects_stale_finished_head_and_old_generation_mode() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut comp = KylverState::new(
            display.handle(),
            "kylver-om-head-gen-test".to_owned(),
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

        let (old_head_id, old_mode_id) = {
            let log = mgr_log.lock().expect("lock");
            let head = log.heads.values().next().expect("initial head");
            (head.id.clone().expect("old head id"), head.modes[0].clone())
        };

        // Rename output ("kylver-0" -> "DP-1"): same OutputId, but immutable identity changed,
        // so server emits `finished` on old head/mode and creates a new head generation!
        comp.configure_primary_output(OutputSummary {
            name: "DP-1".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            enabled: true,
            ..OutputSummary::default()
        });
        client.pump(&mut display, &mut comp);

        let (new_serial, new_head_id) = {
            let log = mgr_log.lock().expect("lock");
            assert!(
                log.heads.get(&old_head_id).expect("old head").finished,
                "old head must be marked finished after identity change"
            );
            let new_head = log
                .heads
                .values()
                .find(|h| h.name == "DP-1" && !h.finished)
                .expect("recreated DP-1 head");
            (
                *log.done_serials.last().expect("new serial"),
                new_head.id.clone().expect("new head id"),
            )
        };

        // 1. Passing the OLD finished head on the NEW serial must fail cleanly (not match DP-1).
        let (stale_head_cfg, stale_head_res) = client.create_config(&mgr_id, new_serial);
        let _ = client.enable_head(&stale_head_cfg, &old_head_id);
        let backend = client.conn.backend();
        let _ = backend
            .send_request(
                Message {
                    sender_id: stale_head_cfg,
                    opcode: 3, // test
                    args: Default::default(),
                },
                None,
                None,
            )
            .expect("test stale head");
        client.pump(&mut display, &mut comp);
        assert!(
            stale_head_res.lock().expect("lock").failed,
            "stale finished head on fresh serial must emit failed"
        );

        // 2. Passing an OLD-generation mode to the NEW head on the same OutputId must post InvalidMode.
        let (bad_mode_cfg, _bad_mode_res) = client.create_config(&mgr_id, new_serial);
        let ch = client.enable_head(&bad_mode_cfg, &new_head_id);
        let _ = backend
            .send_request(
                Message {
                    sender_id: ch,
                    opcode: 0, // set_mode(old_mode_id)
                    args: [Argument::Object(old_mode_id)].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("set_mode old generation");
        let _ = client.conn.flush();
        display.dispatch_clients(&mut comp).expect("dispatch");
        display.flush_clients().expect("flush");
        if let Some(g) = client.conn.prepare_read() {
            let _ = g.read();
        }
        assert!(
            client.conn.protocol_error().is_some(),
            "mode from finished head generation must trigger protocol error InvalidMode"
        );
    }

    #[test]
    fn adaptive_sync_validates_capability_updates_vrr_and_disabling_clears_vrr_active() {
        use crate::monitors::VrrMode;

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut comp = KylverState::new(
            display.handle(),
            "kylver-om-vrr-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        comp.configure_primary_output(OutputSummary {
            name: "DP-1".to_owned(),
            width: 2560,
            height: 1440,
            refresh_mhz: 144_000,
            scale_120: 120,
            enabled: true,
            ..OutputSummary::default()
        });
        let dp1_id = comp.outputs.output_by_name("DP-1").expect("DP-1").id;
        let _hdmi_id = comp.add_output(OutputSummary {
            name: "HDMI-A-1".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 2560,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        });
        // Mark DP-1 VRR-capable while leaving HDMI-A-1 non-capable.
        assert!(comp.set_output_vrr_state(dp1_id, true, false));

        let mut client = OmHarness::connect(&mut display);
        client.pump(&mut display, &mut comp);
        let (mgr_id, mgr_log) = client.bind_manager();
        client.pump(&mut display, &mut comp);

        let (serial, dp1_head, hdmi_head) = {
            let log = mgr_log.lock().expect("lock");
            let dp1 = log
                .heads
                .values()
                .find(|h| h.name == "DP-1" && !h.finished)
                .and_then(|h| h.id.clone())
                .expect("DP-1 head");
            let hdmi = log
                .heads
                .values()
                .find(|h| h.name == "HDMI-A-1" && !h.finished)
                .and_then(|h| h.id.clone())
                .expect("HDMI-A-1 head");
            (*log.done_serials.last().expect("serial"), dp1, hdmi)
        };

        let backend = client.conn.backend();

        // 1. Enabling adaptive_sync on non-capable HDMI-A-1 emits `failed`.
        let (bad_cfg, bad_res) = client.create_config(&mgr_id, serial);
        let _ = client.enable_head(&bad_cfg, &dp1_head);
        let ch_hdmi = client.enable_head(&bad_cfg, &hdmi_head);
        let _ = backend
            .send_request(
                Message {
                    sender_id: ch_hdmi,
                    opcode: 5, // set_adaptive_sync(Enabled = 1)
                    args: [Argument::Uint(1)].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("set_adaptive_sync");
        let _ = backend
            .send_request(
                Message {
                    sender_id: bad_cfg,
                    opcode: 3, // test
                    args: Default::default(),
                },
                None,
                None,
            )
            .expect("test bad_cfg");
        client.pump(&mut display, &mut comp);
        assert!(
            bad_res.lock().expect("lock").failed,
            "enabling adaptive_sync on non-VRR-capable HDMI-A-1 must fail"
        );

        // 2. Enabling adaptive_sync on capable DP-1 succeeds and updates OutputSummary + PendingOutputChange.
        let (good_cfg, good_res) = client.create_config(&mgr_id, serial);
        let ch_dp1 = client.enable_head(&good_cfg, &dp1_head);
        let _ = client.enable_head(&good_cfg, &hdmi_head);
        let _ = backend
            .send_request(
                Message {
                    sender_id: ch_dp1,
                    opcode: 5, // set_adaptive_sync(Enabled = 1)
                    args: [Argument::Uint(1)].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("set_adaptive_sync DP-1");
        let _ = backend
            .send_request(
                Message {
                    sender_id: good_cfg,
                    opcode: 2, // apply
                    args: Default::default(),
                },
                None,
                None,
            )
            .expect("apply good_cfg");
        client.pump(&mut display, &mut comp);
        assert!(
            good_res.lock().expect("lock").succeeded,
            "enabling adaptive_sync on VRR-capable DP-1 must succeed"
        );
        assert_eq!(
            comp.outputs.get(dp1_id).expect("DP-1").info.vrr,
            VrrMode::On
        );
        let pending = comp
            .take_pending_output_change()
            .expect("pending output change for DP-1");
        assert_eq!(pending.vrr, VrrMode::On);

        // 3. Disabling DP-1 while vrr_active is true clears vrr_active cleanly.
        assert!(comp.set_output_vrr_state(dp1_id, true, true));
        let serial_after = *mgr_log
            .lock()
            .expect("lock")
            .done_serials
            .last()
            .expect("serial after apply");
        let (dis_cfg, dis_res) = client.create_config(&mgr_id, serial_after);
        client.disable_head(&dis_cfg, &dp1_head);
        let _ = client.enable_head(&dis_cfg, &hdmi_head);
        let _ = backend
            .send_request(
                Message {
                    sender_id: dis_cfg,
                    opcode: 2, // apply
                    args: Default::default(),
                },
                None,
                None,
            )
            .expect("apply disable DP-1");
        client.pump(&mut display, &mut comp);
        assert!(
            dis_res.lock().expect("lock").succeeded,
            "disabling DP-1 while HDMI-A-1 stays active must succeed"
        );
        let dp1_after = &comp.outputs.get(dp1_id).expect("DP-1").info;
        assert!(!dp1_after.enabled);
        assert!(!dp1_after.vrr_active);
    }

    #[test]
    fn zwlr_output_management_apply_preserves_tearing_policy() {
        use tempfile::TempDir;

        use crate::monitors::{MonitorConfigStore, TearingPolicy};

        let tmp = TempDir::new().expect("tempdir");
        let monitors_path = tmp.path().join("monitors.toml");
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut comp = KylverState::new(
            display.handle(),
            "kylver-om-tearing-test".to_owned(),
            Size::new(2560, 1440),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        comp.monitor_store = MonitorConfigStore::load_from_path(&monitors_path);

        let dp1_id = comp.primary_output().expect("primary").id;
        let dp1_name = comp.primary_output().expect("primary").info.name.clone();
        comp.outputs
            .get_mut(dp1_id)
            .expect("dp1 mut")
            .info
            .async_flip_capable = true;
        let _ = comp
            .apply_monitor_set(
                &dp1_name,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(TearingPolicy::Fullscreen),
            )
            .expect("seed fullscreen tearing");
        let _ = comp.take_pending_output_change();

        let mut client = OmHarness::connect(&mut display);
        client.pump(&mut display, &mut comp);
        let (mgr, log) = client.bind_manager();
        client.pump(&mut display, &mut comp);

        let (serial, head_id) = {
            let guard = log.lock().expect("lock");
            let head = guard
                .heads
                .values()
                .find(|h| h.name == dp1_name && !h.finished)
                .expect("dp1 head");
            (
                *guard.done_serials.last().expect("serial"),
                head.id.clone().expect("head id"),
            )
        };

        let (cfg, res) = client.create_config(&mgr, serial);
        let ch = client.enable_head(&cfg, &head_id);
        let backend = client.conn.backend();
        // Change scale to 1.5x (384 / 256) via zwlr_output_management_v1.
        let _ = backend
            .send_request(
                Message {
                    sender_id: ch,
                    opcode: 4, // set_scale
                    args: [Argument::Fixed(384)].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("set_scale");
        let _ = backend
            .send_request(
                Message {
                    sender_id: cfg,
                    opcode: 2, // apply
                    args: Default::default(),
                },
                None,
                None,
            )
            .expect("apply");
        client.pump(&mut display, &mut comp);

        assert!(res.lock().expect("lock").succeeded);
        let updated = &comp.outputs.get(dp1_id).expect("dp1").info;
        assert_eq!(updated.scale_120, 180);
        assert_eq!(updated.tearing, TearingPolicy::Fullscreen);
        assert!(updated.async_flip_capable);

        let pending = comp
            .take_pending_output_change()
            .expect("pending change after wlr-output-management apply");
        assert_eq!(pending.tearing, TearingPolicy::Fullscreen);

        let reloaded = MonitorConfigStore::load_from_path(&monitors_path);
        assert_eq!(
            reloaded.get(&dp1_name).expect("persisted dp1").tearing,
            TearingPolicy::Fullscreen
        );
    }
}
