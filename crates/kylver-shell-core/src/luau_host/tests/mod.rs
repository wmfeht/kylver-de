// SPDX-License-Identifier: MIT

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use kylver_luau::{
    BUILTIN_KEYBINDS, ExtensionManager, ExtensionStatus, HostBridge, HostError, KeybindOverrides,
    MAX_TIMERS_PER_EXT, ModalCtx, ServiceDomain, TimerSpec, UiCommand,
};
use kylver_protocol::ipc::KeyboardLayoutSnapshot;
use kylver_services::idle::LockStatusSnapshot;
use kylver_services::{ExtensionsConfig, ServiceHub, ServiceSlice, SessionPowerAction};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{
    LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID, MAX_FS_READ_BYTES, RealHostBridge,
    WORKSPACES_EXTENSION_ID, discover_bundled_extensions_dir_with,
    discover_user_extensions_dir_with, service_event_topic, slice_to_domain,
    snapshot_domain_to_json, sync_extensions_config, sync_shell_config_to_extensions,
    wire_service_events_to_extensions,
};
use crate::overlay_host::{BarAnchorRegistry, BarSection, LogicalRect, PopupCoordinator};
use crate::surface::{ShellAction, ShellDispatcher};

fn make_bridge() -> (RealHostBridge, ServiceHub, mpsc::Receiver<ShellAction>) {
    let hub = ServiceHub::offline();
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bridge = RealHostBridge::new(hub.clone(), dispatcher, popups).with_offline_io_sandbox(true);
    (bridge, hub, rx)
}

mod audio;
mod brightness;
mod desktop;
mod extensions;
mod input_method;
mod isolation;
mod keybinds;
mod keyboard;
mod layout_events;
mod monitor;
mod overlays;
mod paths;
mod power;
mod prompts;
mod routing;
mod session;
mod stay_awake;
