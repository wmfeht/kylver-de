// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

use kylver_luau::ManifestSource;
use kylver_luau::desktop::{
    DesktopModuleBundle, DesktopScene, DesktopWidgetInstance, FAULT_QUARANTINE_LIMIT,
    FAULT_QUARANTINE_WINDOW_MS,
};
use kylver_luau::ext_manifest::IpcReceiveRule;
use kylver_protocol::desktop_widgets::DesktopCapabilities;

use crate::desktop_permissions::{AuditLog, GrantStore, InboundIpcRegistry, PolicyEnforcer};

use super::config::DesktopWidgetsConfig;
use super::discovery::DesktopCatalog;
use super::placement_types::{LogicalOutput, PlacementEditorState};

pub const HOT_RELOAD_DEBOUNCE_MS: u64 = 150;
pub const DESKTOP_PLANE_PANEL_PREFIX: &str = "desktop-widgets:";
pub const DESKTOP_INBOUND_TARGET_PREFIX: &str = "desktop.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopPlaneMode {
    Disabled,
    Accelerated(DesktopCapabilities),
    StaticCompat { max_tile_px: u32 },
}

impl DesktopPlaneMode {
    #[must_use]
    pub const fn from_capabilities(caps: Option<DesktopCapabilities>) -> Self {
        match caps {
            Some(c) => Self::Accelerated(c),
            None => Self::StaticCompat { max_tile_px: 512 },
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Accelerated(_) => "accelerated",
            Self::StaticCompat { .. } => "static-compat",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WidgetHealthStatus {
    Healthy,
    Faulted { message: String },
    Quarantined { message: String },
    Disabled,
    MissingPackage,
}

impl WidgetHealthStatus {
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Faulted { .. } => "faulted",
            Self::Quarantined { .. } => "quarantined",
            Self::Disabled => "disabled",
            Self::MissingPackage => "missing-package",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WidgetHealthRecord {
    pub status: WidgetHealthStatus,
    pub fault_timestamps_ms: VecDeque<u64>,
    pub last_error: Option<String>,
}

impl Default for WidgetHealthRecord {
    fn default() -> Self {
        Self {
            status: WidgetHealthStatus::Healthy,
            fault_timestamps_ms: VecDeque::new(),
            last_error: None,
        }
    }
}

impl WidgetHealthRecord {
    pub fn record_fault(&mut self, message: impl Into<String>, now_ms: u64) -> bool {
        let msg = message.into();
        let cutoff = now_ms.saturating_sub(FAULT_QUARANTINE_WINDOW_MS);
        while self
            .fault_timestamps_ms
            .front()
            .is_some_and(|&ts| ts < cutoff)
        {
            self.fault_timestamps_ms.pop_front();
        }
        self.fault_timestamps_ms.push_back(now_ms);
        self.last_error = Some(msg.clone());
        if self.fault_timestamps_ms.len() >= FAULT_QUARANTINE_LIMIT {
            self.status = WidgetHealthStatus::Quarantined { message: msg };
            true
        } else {
            self.status = WidgetHealthStatus::Faulted { message: msg };
            false
        }
    }

    pub fn clear_for_retry(&mut self) {
        self.fault_timestamps_ms.clear();
        self.last_error = None;
        self.status = WidgetHealthStatus::Healthy;
    }
}

pub struct LiveWidgetInstance {
    pub placement_id: String,
    pub plugin_id: String,
    pub output_identity: String,
    pub generation: u64,
    pub source: ManifestSource,
    pub package_digest: String,
    pub permissions_fingerprint: String,
    pub rule_fingerprints: BTreeMap<String, String>,
    pub inbound_rules: Vec<IpcReceiveRule>,
    pub instance: DesktopWidgetInstance,
    pub last_safe_scene: DesktopScene,
    pub health: WidgetHealthRecord,
    pub fading_out: bool,
    pub needs_fresh_snapshot: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingHotReload {
    pub plugin_id: String,
    pub due_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusSession {
    pub output_identity: String,
    pub focused_widget_id: Option<String>,
    pub prior_focus_panel: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceFootprint {
    pub mounted_surfaces: usize,
    pub live_vms: usize,
    pub recurring_timers: usize,
}

impl ResourceFootprint {
    #[must_use]
    pub const fn is_zero_cost(&self) -> bool {
        self.mounted_surfaces == 0 && self.live_vms == 0 && self.recurring_timers == 0
    }
}

pub struct CoordinatorPaths {
    pub config_path: Option<PathBuf>,
    pub grants_path: Option<PathBuf>,
    pub bundled_dir: Option<PathBuf>,
    pub user_dir: Option<PathBuf>,
}

pub struct SwapCandidate<'a> {
    pub placement_id: &'a str,
    pub bundle: DesktopModuleBundle,
    pub new_source: ManifestSource,
    pub new_package_digest: &'a str,
    pub new_permissions_fingerprint: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct ControlCommand<'a> {
    pub target: &'a str,
    pub action: &'a str,
    pub args: &'a [String],
    pub now_ms: u64,
    pub peer_authenticated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwapOutcome {
    Swapped {
        generation: u64,
        stopped_old_first: bool,
    },
    RejectedKeepPrevious {
        error: String,
    },
    StoppedTrustChangedMountFailed {
        error: String,
    },
    MissingInstance,
}

pub(crate) struct CoordinatorState {
    pub disabled_by_flag: bool,
    pub locked: bool,
    pub plane_mode: DesktopPlaneMode,
    pub paths: CoordinatorPaths,
    pub catalog: DesktopCatalog,
    pub editor: PlacementEditorState,
    pub grants: GrantStore,
    pub policy: PolicyEnforcer,
    pub inbound: InboundIpcRegistry,
    pub audit: AuditLog,
    pub instances: BTreeMap<String, LiveWidgetInstance>,
    pub mounted_output_surfaces: BTreeMap<String, String>,
    pub health_records: BTreeMap<String, WidgetHealthRecord>,
    pub pending_reloads: BTreeMap<String, PendingHotReload>,
    pub focus: Option<FocusSession>,
    pub next_generation: u64,
}

impl CoordinatorState {
    pub fn new(
        disabled_by_flag: bool,
        config: DesktopWidgetsConfig,
        base_digest: String,
        paths: CoordinatorPaths,
    ) -> Self {
        let mut editor = PlacementEditorState::new(config, base_digest);
        editor.outputs = Vec::<LogicalOutput>::new();
        Self {
            disabled_by_flag,
            locked: false,
            plane_mode: if disabled_by_flag {
                DesktopPlaneMode::Disabled
            } else {
                DesktopPlaneMode::StaticCompat { max_tile_px: 512 }
            },
            paths,
            catalog: DesktopCatalog::default(),
            editor,
            grants: GrantStore::new(),
            policy: PolicyEnforcer::default(),
            inbound: InboundIpcRegistry::default(),
            audit: AuditLog::default(),
            instances: BTreeMap::new(),
            mounted_output_surfaces: BTreeMap::new(),
            health_records: BTreeMap::new(),
            pending_reloads: BTreeMap::new(),
            focus: None,
            next_generation: 1,
        }
    }

    pub fn alloc_generation(&mut self) -> u64 {
        let generation = self.next_generation.max(1);
        self.next_generation = generation.saturating_add(1);
        generation
    }
}
