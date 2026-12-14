//! Server-side `kylver_shell_v1` Wayland protocol implementation for privileged out-of-process
//! `kylver-shell` panels, compositor control actions, and state/theme broadcasts.

use std::{
    collections::BTreeMap,
    ffi::CStr,
    fs::File,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::{fs::FileExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::Child,
    sync::Arc,
    time::Instant,
};

use anyhow::Context;
use kylver_core::{Action, DpmsMode, OutputId, OutputInsets, WindowId};
use kylver_gpu::PanelId;
use kylver_protocol::{
    ipc::{ActivitySnapshot, AppCatalogWireEntry, CaptureEventPayload, PanelSummary},
    shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingReader},
    wayland::{
        server::{
            kylver_shell_manager_v1::{
                self, DpmsMode as WireDpmsMode, Edge, KeyboardInteractivity, KylverShellManagerV1,
                PanelLayer, PanelRole,
            },
            kylver_shell_panel_v1::{self, KylverShellPanelV1},
        },
        unpack_u64,
    },
};
use rustix::{
    fs::{MemfdFlags, memfd_create},
    net::sockopt::socket_peercred,
    process::{Uid, getuid},
};
use smithay::{
    output::Output,
    reexports::{
        rustix::io::{FdFlags, fcntl_setfd},
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::ClientId, protocol::wl_surface::WlSurface,
        },
    },
};
use tracing::{debug, info, warn};

use crate::{
    shell_supervisor::ShellOwnershipMode,
    state::{ClientState, KylverState},
};

/// Maximum byte length accepted for a `kylver_shell_manager_v1.shell_reply_fd` payload (4 MiB).
const MAX_SHELL_REPLY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum byte length accepted for a `kylver_shell_manager_v1.sync_app_catalog_fd` payload (2 MiB).
const MAX_APP_CATALOG_BYTES: usize = 2 * 1024 * 1024;
/// Conservative byte ceiling for inline Wayland string events (`state_snapshot`, `theme_changed`).
/// `wayland-backend`'s server socket uses a fixed 4096-byte outgoing buffer (`DEFAULT_MAX_BUFFER_SIZE`)
/// and silently disconnects the client (`DisconnectReason::ConnectionClosed`) on any message that
/// exceeds it. Larger payloads automatically stream over a `memfd` via `*_fd` events.
const MAX_INLINE_SHELL_EVENT_BYTES: usize = 3072;

fn write_shell_event_memfd(name: &CStr, bytes: &[u8]) -> std::io::Result<(File, u32)> {
    let byte_size = u32::try_from(bytes.len()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "shell event payload exceeds u32 byte length",
        )
    })?;
    let fd = memfd_create(name, MemfdFlags::CLOEXEC).map_err(std::io::Error::from)?;
    let file = File::from(fd);
    file.set_len(u64::from(byte_size))?;
    file.write_all_at(bytes, 0)?;
    Ok((file, byte_size))
}

fn send_state_snapshot(manager: &KylverShellManagerV1, json: &str) {
    let bytes = json.as_bytes();
    if bytes.len() <= MAX_INLINE_SHELL_EVENT_BYTES {
        manager.state_snapshot(json.to_owned());
        return;
    }
    match write_shell_event_memfd(c"kylver-state-snapshot", bytes) {
        Ok((file, byte_size)) => {
            manager.state_snapshot_fd(file.as_fd(), byte_size);
        }
        Err(err) => {
            warn!(
                bytes = bytes.len(),
                error = %err,
                "failed to allocate memfd for large state_snapshot; dropping update to protect shell connection"
            );
        }
    }
}

fn send_theme_changed(manager: &KylverShellManagerV1, toml_payload: &str) {
    let bytes = toml_payload.as_bytes();
    if bytes.len() <= MAX_INLINE_SHELL_EVENT_BYTES {
        manager.theme_changed(toml_payload.to_owned());
        return;
    }
    match write_shell_event_memfd(c"kylver-theme-changed", bytes) {
        Ok((file, byte_size)) => {
            manager.theme_changed_fd(file.as_fd(), byte_size);
        }
        Err(err) => {
            warn!(
                bytes = bytes.len(),
                error = %err,
                "failed to allocate memfd for large theme_changed; dropping update to protect shell connection"
            );
        }
    }
}

fn read_bounded_memfd(
    memfd: OwnedFd,
    byte_size: u32,
    max_bytes: usize,
    label: &str,
) -> anyhow::Result<String> {
    let size =
        usize::try_from(byte_size).with_context(|| format!("{label} byte_size overflows usize"))?;
    if size > max_bytes {
        anyhow::bail!("{label} payload size {size} exceeds cap {max_bytes} bytes");
    }
    let file = File::from(memfd);
    let mut buf = vec![0_u8; size];
    if size > 0 {
        file.read_exact_at(&mut buf, 0)
            .with_context(|| format!("failed to read {label} memfd bytes"))?;
    }
    String::from_utf8(buf).with_context(|| format!("{label} payload is not valid UTF-8"))
}

fn read_shell_reply_memfd(memfd: OwnedFd, byte_size: u32) -> anyhow::Result<String> {
    read_bounded_memfd(memfd, byte_size, MAX_SHELL_REPLY_BYTES, "shell_reply_fd")
}

/// Logical output-local bounding rectangle of an out-of-process `kylver-shell` panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PanelGeometry {
    /// Logical X offset relative to the output origin.
    pub x: i32,
    /// Logical Y offset relative to the output origin.
    pub y: i32,
    /// Logical panel width in pixels.
    pub width: u32,
    /// Logical panel height in pixels.
    pub height: u32,
}

impl PanelGeometry {
    /// Returns `true` if logical point `(px, py)` falls inside this panel's non-empty bounds.
    #[must_use]
    pub fn contains(&self, px: f64, py: f64) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let x0 = f64::from(self.x);
        let y0 = f64::from(self.y);
        let x1 = x0 + f64::from(self.width);
        let y1 = y0 + f64::from(self.height);
        px >= x0 && py >= y0 && px < x1 && py < y1
    }
}

/// Relayed shell command reply received via `kylver_shell_manager_v1.shell_reply`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCommandReply {
    /// Correlation sequence number from the originating `shell_command`.
    pub seq: u32,
    /// Whether the shell command succeeded.
    pub ok: bool,
    /// JSON-encoded response payload or human-readable error message.
    pub json_payload: String,
}

/// Server-side state tracked for a single `kylver_shell_panel_v1` surface.
pub struct ShellPanelRecord {
    /// Compositor-assigned numeric panel identifier (also used as `MemfdPanelHost` key).
    pub id: PanelId,
    /// Stable symbolic panel identifier declared by `kylver-shell` (e.g. `"bar:DP-1"`).
    pub panel_key: String,
    /// Wayland surface receiving native seat pointer/keyboard/touch events.
    pub surface: WlSurface,
    /// Protocol resource handle for emitting `configure`, `frame_done`, and `closed`.
    pub resource: KylverShellPanelV1,
    /// Owning trusted Wayland client ID.
    pub client_id: ClientId,
    /// Semantic desktop chrome role (`Bar`, `Launcher`, `Panel`, `Modal`, `Hud`, `Notification`).
    pub role: PanelRole,
    /// Compositor Z-order layer (`Background`..`Overlay`).
    pub layer: PanelLayer,
    /// Pinned compositor output identifier (`None` for unpinned panels such as launchers/modals
    /// that track the focused output).
    pub output_id: Option<OutputId>,
    /// Target output connector name, if known.
    pub output_name: Option<String>,
    /// Logical output-local geometry set via `set_geometry`.
    pub geometry: PanelGeometry,
    /// Reserved output edge set via `set_exclusive_zone`.
    pub exclusive_edge: Edge,
    /// Reserved edge thickness in logical pixels.
    pub exclusive_size: i32,
    /// Keyboard focus policy (`None`, `OnDemand`, `Exclusive`).
    pub keyboard_interactivity: KeyboardInteractivity,
    /// Whether the panel is currently visible and eligible for compositing & input.
    pub visible: bool,
    /// Validated ring layout of the currently attached `memfd` ring, if any.
    pub ring_layout: Option<RingLayout>,
    /// Duplicated `memfd` handle + byte length retained so `MemfdPanelHost` can cleanly fall back
    /// from DMA-BUF to `Offscreen` pixel rendering and re-attach rings at runtime.
    pub ring_fd: Option<(OwnedFd, usize)>,
    /// Newly attached `ShmRingReader` awaiting handoff to `MemfdPanelHost`.
    pub pending_ring: Option<ShmRingReader>,
    /// Latest `commit_frame` awaiting consumption by `MemfdPanelHost` in GPU-backed backends.
    pub pending_commit: Option<FrameCommitMeta>,
    /// Superseded unconsumed commits whose incremental dirty `R8` glyph atlas rows still reside in
    /// untouched ring slots and must be synced into `MemfdPanelHost`'s `MirrorAtlas` ahead of
    /// [`Self::pending_commit`].
    pub superseded_atlas_commits: Vec<FrameCommitMeta>,
    /// Frosted-glass backdrop blur and opacity metadata from the latest commit.
    pub last_glass: PanelGlassSpec,
    /// Whether the panel requested another animation frame on its latest commit.
    pub wants_next_frame: bool,
    /// Sequence number of the last acknowledged frame.
    pub last_frame_seq: Option<u32>,
}

impl ShellPanelRecord {
    /// Builds a serializable [`PanelSummary`] for `CompositorSnapshot` and `kylverctl shell list`.
    #[must_use]
    pub fn to_summary(&self) -> PanelSummary {
        PanelSummary {
            panel_id: self.panel_key.clone(),
            role: panel_role_name(self.role).to_owned(),
            layer: panel_layer_name(self.layer).to_owned(),
            output_name: self.output_name.clone(),
            visible: self.visible,
            width: self.geometry.width,
            height: self.geometry.height,
        }
    }

    /// Re-opens a fresh [`ShmRingReader`] from the retained `memfd` descriptor (used when
    /// `MemfdPanelHost` switches to `Offscreen` RGBA8 fallback after a runtime DMA-BUF import
    /// failure).
    #[must_use]
    pub fn reopen_ring_reader(&self) -> Option<ShmRingReader> {
        let (fd, byte_size) = self.ring_fd.as_ref()?;
        let cloned = fd.try_clone().ok()?;
        ShmRingReader::from_fd(cloned, *byte_size).ok()
    }
}

/// Compositor-side state for the privileged `kylver_shell_v1` protocol.
pub struct ShellProtocolState {
    next_panel_id: u64,
    next_command_seq: u32,
    managers: Vec<(ClientId, KylverShellManagerV1)>,
    panels: BTreeMap<PanelId, ShellPanelRecord>,
    removed_panel_ids: Vec<PanelId>,
    pending_frame_dones: Vec<(PanelId, u32, u32)>,
    completed_replies: Vec<ShellCommandReply>,
    last_snapshot_json: Option<String>,
    last_app_catalog_json: Option<String>,
}

impl Default for ShellProtocolState {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellProtocolState {
    /// Creates an empty `kylver_shell_v1` state tracker.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_panel_id: 1,
            next_command_seq: 1,
            managers: Vec::new(),
            panels: BTreeMap::new(),
            removed_panel_ids: Vec::new(),
            pending_frame_dones: Vec::new(),
            completed_replies: Vec::new(),
            last_snapshot_json: None,
            last_app_catalog_json: None,
        }
    }

    /// Returns the most recently synced Start Menu application catalog JSON payload received via
    /// `kylver_shell_manager_v1.sync_app_catalog_fd` (protocol v6), if any.
    #[must_use]
    pub fn app_catalog_json(&self) -> Option<&str> {
        self.last_app_catalog_json.as_deref()
    }

    fn set_app_catalog_json(&mut self, json: String) {
        self.last_app_catalog_json = Some(json);
    }

    /// Returns `true` when at least one trusted `kylver-shell` manager is bound and alive.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.managers.iter().any(|(_, mgr)| mgr.is_alive())
    }

    /// Returns `true` when a connected `kylver-shell` client has mounted at least one panel.
    #[must_use]
    pub fn has_mounted_panels(&self) -> bool {
        self.is_connected() && !self.panels.is_empty()
    }

    /// Returns `true` if any visible panel requested another animation frame on its latest commit.
    #[must_use]
    pub fn any_wants_next_frame(&self) -> bool {
        self.panels
            .values()
            .any(|panel| panel.visible && panel.wants_next_frame)
    }

    /// Returns `true` if any registered panel has an unconsumed `commit_frame` waiting for GPU
    /// synchronization.
    #[must_use]
    pub fn has_pending_commits(&self) -> bool {
        self.panels
            .values()
            .any(|panel| panel.pending_commit.is_some())
    }

    /// Queues a `kylver_shell_panel_v1.frame_done(slot_idx, frame_seq)` acknowledgement to be
    /// emitted once the compositor presents the current frame (VBlank on DRM / submit on nested).
    pub fn queue_frame_done(&mut self, panel_id: PanelId, slot_idx: u32, frame_seq: u32) {
        self.pending_frame_dones
            .push((panel_id, slot_idx, frame_seq));
    }

    /// Returns `true` if any deferred `frame_done` acknowledgements are awaiting emission.
    #[must_use]
    pub fn has_pending_frame_dones(&self) -> bool {
        !self.pending_frame_dones.is_empty()
    }

    /// Emits all deferred `kylver_shell_panel_v1.frame_done` acknowledgements for still-alive
    /// panels and clears the queue.
    pub fn flush_frame_dones(&mut self) {
        for (panel_id, slot_idx, frame_seq) in std::mem::take(&mut self.pending_frame_dones) {
            if let Some(panel) = self.panels.get(&panel_id)
                && panel.resource.is_alive()
            {
                panel.resource.frame_done(slot_idx, frame_seq);
            }
        }
    }

    /// Returns `true` if any visible panel has role [`PanelRole::Launcher`] or holds exclusive
    /// keyboard interactivity (used to keep the software pointer cursor visible on TTY DRM).
    #[must_use]
    pub fn has_visible_overlay_or_launcher(&self) -> bool {
        self.panels.values().any(|panel| {
            panel.visible
                && (panel.role == PanelRole::Launcher
                    || panel.keyboard_interactivity == KeyboardInteractivity::Exclusive)
        })
    }

    /// Returns `true` if the interactive screen/video capture overlay (`capture-overlay`) is
    /// currently visible.
    #[must_use]
    pub fn is_capture_overlay_visible(&self) -> bool {
        self.panels.values().any(|panel| {
            panel.visible && panel.panel_key == crate::capture::CAPTURE_OVERLAY_PANEL_KEY
        })
    }

    /// Allocates the next monotonic [`PanelId`].
    pub fn allocate_panel_id(&mut self) -> PanelId {
        let id = PanelId(self.next_panel_id);
        self.next_panel_id = self.next_panel_id.saturating_add(1);
        id
    }

    /// Allocates the next monotonic non-zero `shell_command` sequence number.
    pub fn next_command_seq(&mut self) -> u32 {
        let seq = self.next_command_seq;
        self.next_command_seq = self.next_command_seq.wrapping_add(1).max(1);
        seq
    }

    /// Returns an iterator over all registered shell panels.
    pub fn panels(&self) -> impl Iterator<Item = &ShellPanelRecord> {
        self.panels.values()
    }

    /// Returns a mutable iterator over all registered shell panels.
    pub fn panels_mut(&mut self) -> impl Iterator<Item = &mut ShellPanelRecord> {
        self.panels.values_mut()
    }

    /// Looks up a shell panel by numeric [`PanelId`].
    #[must_use]
    pub fn panel(&self, id: PanelId) -> Option<&ShellPanelRecord> {
        self.panels.get(&id)
    }

    /// Looks up a mutable shell panel by numeric [`PanelId`].
    #[must_use]
    pub fn panel_mut(&mut self, id: PanelId) -> Option<&mut ShellPanelRecord> {
        self.panels.get_mut(&id)
    }

    /// Returns summaries of all registered panels in deterministic ID order.
    #[must_use]
    pub fn panel_summaries(&self) -> Vec<PanelSummary> {
        self.panels
            .values()
            .map(ShellPanelRecord::to_summary)
            .collect()
    }

    /// Drains panel IDs that were destroyed or pruned since the previous GPU host sync.
    pub fn take_removed_panel_ids(&mut self) -> Vec<PanelId> {
        std::mem::take(&mut self.removed_panel_ids)
    }

    /// Drains completed `shell_reply` payloads received from `kylver-shell`.
    pub fn take_shell_replies(&mut self) -> Vec<ShellCommandReply> {
        std::mem::take(&mut self.completed_replies)
    }

    /// Computes the top-edge exclusive zone thickness across all currently visible panels.
    #[must_use]
    pub fn top_exclusive_inset(&self) -> i32 {
        self.panels
            .values()
            .filter(|panel| panel.visible && panel.exclusive_edge == Edge::Top)
            .map(|panel| panel.exclusive_size.max(0))
            .max()
            .unwrap_or(0)
    }

    /// Computes the per-edge exclusive zone [`OutputInsets`] contributed by visible panels bound
    /// to `output_id` (plus unpinned `output_id == None` panels when `output_id == focused_output`).
    #[must_use]
    pub fn exclusive_insets_for_output(
        &self,
        output_id: OutputId,
        focused_output: OutputId,
    ) -> OutputInsets {
        let mut top = 0_i32;
        let mut bottom = 0_i32;
        let mut left = 0_i32;
        let mut right = 0_i32;

        for panel in self.panels.values() {
            if !panel.visible {
                continue;
            }
            let effective_output = panel.output_id.unwrap_or(focused_output);
            if effective_output != output_id {
                continue;
            }
            let size = panel.exclusive_size.max(0);
            match panel.exclusive_edge {
                Edge::Top => top = top.max(size),
                Edge::Bottom => bottom = bottom.max(size),
                Edge::Left => left = left.max(size),
                Edge::Right => right = right.max(size),
                _ => {}
            }
        }

        OutputInsets::new(top, bottom, left, right)
    }

    /// Returns the topmost visible panel requesting [`KeyboardInteractivity::Exclusive`], if any.
    #[must_use]
    pub fn exclusive_keyboard_surface(&self) -> Option<WlSurface> {
        self.panels
            .values()
            .filter(|panel| {
                panel.visible && panel.keyboard_interactivity == KeyboardInteractivity::Exclusive
            })
            .max_by_key(|panel| panel_stacking_key(panel))
            .map(|panel| panel.surface.clone())
    }

    /// Returns visible panels ordered front-to-back (highest [`PanelLayer`] first, capture UI
    /// above regular panels within the same layer, then newest [`PanelId`] first).
    #[must_use]
    pub fn visible_panels_front_to_back(&self) -> Vec<&ShellPanelRecord> {
        let mut list: Vec<&ShellPanelRecord> =
            self.panels.values().filter(|panel| panel.visible).collect();
        list.sort_by_key(|panel| panel_stacking_key(panel));
        list.reverse();
        list
    }

    /// Finds the panel owning `surface`, if any.
    #[must_use]
    pub fn panel_for_surface(&self, surface: &WlSurface) -> Option<&ShellPanelRecord> {
        self.panels.values().find(|panel| panel.surface == *surface)
    }

    /// Broadcasts `state_snapshot(json)` to all live shell managers if `json` differs from the
    /// previously pushed snapshot.
    pub fn broadcast_state_snapshot(&mut self, json: String) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        if self.managers.is_empty() {
            self.last_snapshot_json = None;
            return;
        }
        if self.last_snapshot_json.as_deref() == Some(json.as_str()) {
            return;
        }
        for (_, manager) in &self.managers {
            send_state_snapshot(manager, &json);
        }
        self.last_snapshot_json = Some(json);
    }

    /// Broadcasts `theme_changed(toml_payload)` (or `theme_changed_fd` via `memfd` when large) to
    /// all live shell managers.
    pub fn broadcast_theme_changed(&mut self, toml_payload: &str) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        for (_, manager) in &self.managers {
            send_theme_changed(manager, toml_payload);
        }
    }

    /// Sends `launcher_command(action, route)` to all live shell managers.
    pub fn send_launcher_command(&mut self, action: &str, route: &str) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        for (_, manager) in &self.managers {
            manager.launcher_command(action.to_owned(), route.to_owned());
        }
    }

    /// Sends `bar_command(action)` to all live shell managers.
    pub fn send_bar_command(&mut self, action: &str) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        for (_, manager) in &self.managers {
            manager.bar_command(action.to_owned());
        }
    }

    /// Sends `shell_command(seq, target, action, args_json)` to all live shell managers.
    pub fn send_shell_command(&mut self, seq: u32, target: &str, action: &str, args_json: &str) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        for (_, manager) in &self.managers {
            manager.shell_command(
                seq,
                target.to_owned(),
                action.to_owned(),
                args_json.to_owned(),
            );
        }
    }

    /// Sends a fire-and-forget hardware or shell-modal command (`seq = 0`) to all live shell
    /// managers over `kylver_shell_manager_v1.shell_command`.
    ///
    /// Using `seq = 0` instructs `kylver-shell` to execute the action natively without emitting a
    /// `shell_reply` round-trip.
    pub fn send_hardware_command(&mut self, target: &str, action: &str, args_json: &str) {
        self.send_shell_command(0, target, action, args_json);
    }

    /// Sends `gpu_reset()` to all live shell managers after host GPU recovery.
    pub fn send_gpu_reset(&mut self) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        for (_, manager) in &self.managers {
            manager.gpu_reset();
        }
    }

    /// Sends `capture_command(action, args_json)` to all live shell managers.
    pub fn send_capture_command(&mut self, action: &str, args_json: &str) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        for (_, manager) in &self.managers {
            manager.capture_command(action.to_owned(), args_json.to_owned());
        }
    }

    /// Sends `capture_event(event_json)` to all live shell managers.
    pub fn send_capture_event(&mut self, event: &CaptureEventPayload) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        if self.managers.is_empty() {
            return;
        }
        if let Ok(json) = serde_json::to_string(event) {
            for (_, manager) in &self.managers {
                manager.capture_event(json.clone());
            }
        }
    }

    /// Broadcasts `kylver_shell_manager_v1.dpms_changed(output_name, powered)` to all live shell
    /// managers bound at protocol version `>= 4`.
    pub fn broadcast_dpms_changed(&mut self, output_name: &str, powered: bool) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        let powered_u32 = u32::from(powered);
        for (_, manager) in &self.managers {
            if manager.version() >= 4 {
                manager.dpms_changed(output_name.to_owned(), powered_u32);
            }
        }
    }

    /// Broadcasts `kylver_shell_manager_v1.lock_state_changed(locked, secure)` to all live shell
    /// managers bound at protocol version `>= 4`.
    pub fn broadcast_lock_state_changed(&mut self, locked: bool, secure: bool) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        let locked_u32 = u32::from(locked);
        let secure_u32 = u32::from(secure);
        for (_, manager) in &self.managers {
            if manager.version() >= 4 {
                manager.lock_state_changed(locked_u32, secure_u32);
            }
        }
    }

    /// Sends `kylver_shell_manager_v1.launch_desktop_app(desktop_id, target_workspace)` to all
    /// live shell managers bound at protocol version `>= 6`. Returns `true` if delivered to at
    /// least one manager.
    pub fn send_launch_desktop_app(&mut self, desktop_id: &str, target_workspace: u32) -> bool {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        let mut sent = false;
        for (_, manager) in &self.managers {
            if manager.version() >= 6 {
                manager.launch_desktop_app(desktop_id.to_owned(), target_workspace.max(1));
                sent = true;
            }
        }
        sent
    }

    /// Sends updated `configure(width, height, scale_120, output_name)` events to all panels
    /// pinned to `output_id` (and optionally to unpinned `output_id == None` panels when
    /// `include_unpinned` is `true`, e.g. when the focused output is resized or re-scaled).
    pub fn configure_panels_for_output(
        &mut self,
        output_id: OutputId,
        width: u32,
        height: u32,
        scale_120: u32,
        output_name: &str,
        include_unpinned: bool,
    ) {
        let clamped_scale = scale_120.max(60);
        for panel in self.panels.values_mut() {
            let matches = panel.output_id == Some(output_id)
                || (include_unpinned && panel.output_id.is_none());
            if !matches {
                continue;
            }
            panel.output_name = Some(output_name.to_owned());
            if panel.resource.is_alive() {
                panel
                    .resource
                    .configure(width, height, clamped_scale, output_name.to_owned());
            }
        }
    }

    /// Closes and removes all panels explicitly pinned to `output_id` (emitting
    /// `kylver_shell_panel_v1.closed` for every live panel resource), returning the removed
    /// [`PanelId`]s. Unpinned panels (`output_id == None`) are left untouched so they can be
    /// re-anchored to the newly focused output via [`Self::reanchor_unpinned_panels`].
    pub fn close_panels_for_output(&mut self, output_id: OutputId) -> Vec<PanelId> {
        let doomed: Vec<PanelId> = self
            .panels
            .iter()
            .filter_map(|(&id, panel)| (panel.output_id == Some(output_id)).then_some(id))
            .collect();
        for &id in &doomed {
            if let Some(panel) = self.panels.remove(&id) {
                if panel.resource.is_alive() {
                    panel.resource.closed();
                }
                self.removed_panel_ids.push(id);
            }
        }
        doomed
    }

    /// Re-anchors all unpinned (`output_id == None`) panels (such as launcher/modal overlays) onto
    /// `target_output`, updating `wl_surface` enter/leave membership and emitting a fresh
    /// `configure` event with `target_output`'s logical dimensions and `scale_120`.
    pub fn reanchor_unpinned_panels(
        &mut self,
        target_output: &Output,
        width: u32,
        height: u32,
        scale_120: u32,
        output_name: &str,
        all_outputs: &[&Output],
    ) {
        let clamped_scale = scale_120.max(60);
        for panel in self.panels.values_mut() {
            if panel.output_id.is_some() {
                continue;
            }
            for &out in all_outputs {
                if out != target_output {
                    out.leave(&panel.surface);
                }
            }
            target_output.enter(&panel.surface);
            panel.output_name = Some(output_name.to_owned());
            if panel.resource.is_alive() {
                panel
                    .resource
                    .configure(width, height, clamped_scale, output_name.to_owned());
            }
        }
    }

    fn register_manager(&mut self, client_id: ClientId, manager: KylverShellManagerV1) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        self.managers.push((client_id, manager));
        self.last_snapshot_json = None;
    }

    fn remove_manager(&mut self, manager: &KylverShellManagerV1) {
        self.managers
            .retain(|(_, existing)| existing != manager && existing.is_alive());
        if self.managers.is_empty() {
            self.last_snapshot_json = None;
        }
    }

    fn remove_panels_for_client(&mut self, client_id: &ClientId) -> Vec<ShellPanelRecord> {
        let stale: Vec<PanelId> = self
            .panels
            .iter()
            .filter_map(|(&id, panel)| (&panel.client_id == client_id).then_some(id))
            .collect();
        let mut removed = Vec::with_capacity(stale.len());
        for id in stale {
            if let Some(record) = self.panels.remove(&id) {
                self.removed_panel_ids.push(id);
                removed.push(record);
            }
        }
        removed
    }

    fn insert_panel(&mut self, record: ShellPanelRecord) {
        self.panels.insert(record.id, record);
    }

    pub(crate) fn remove_panel(&mut self, id: PanelId) -> Option<ShellPanelRecord> {
        let removed = self.panels.remove(&id)?;
        self.removed_panel_ids.push(id);
        Some(removed)
    }

    fn record_shell_reply(&mut self, seq: u32, ok: bool, json_payload: String) {
        if seq == 0 {
            return;
        }
        self.completed_replies.push(ShellCommandReply {
            seq,
            ok,
            json_payload,
        });
    }
}

/// Verification policy used to authenticate an externally supervised `kylver-shell.service`
/// connection accepted on `WAYLAND_DISPLAY` in [`ShellOwnershipMode::ExternalSystemd`] mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalShellTrustConfig {
    /// Required Linux peer UID (must equal the compositor's own UID).
    pub expected_uid: Uid,
    /// Expected `kylver-shell` binary path (resolved & canonicalized for comparison against
    /// `/proc/<pid>/exe`).
    pub expected_exe: PathBuf,
    /// Optional systemd user unit name (e.g. `"kylver-shell.service"`) checked in
    /// `/proc/<pid>/cgroup`. Mismatches log a warning while UID + canonical executable equality
    /// remains mandatory.
    pub require_systemd_unit: Option<String>,
}

impl ExternalShellTrustConfig {
    /// Builds an [`ExternalShellTrustConfig`] for the current user's UID and resolved
    /// `kylver-shell` executable path.
    ///
    /// When `INVOCATION_ID` is present in the environment (running under `systemd --user`),
    /// enables advisory `/proc/<pid>/cgroup` checking for `"kylver-shell.service"`.
    #[must_use]
    pub fn for_current_user(binary_hint: Option<&Path>) -> Self {
        let require_systemd_unit = std::env::var_os("INVOCATION_ID")
            .filter(|v| !v.is_empty())
            .map(|_| "kylver-shell.service".to_owned());
        Self {
            expected_uid: getuid(),
            expected_exe: resolve_shell_binary(binary_hint),
            require_systemd_unit,
        }
    }
}

/// Structured reason an incoming Wayland peer was not granted trusted `kylver-shell` privileges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustRejectionReason {
    /// Failed to query `SO_PEERCRED` on the accepted Unix domain socket.
    PeerCredUnavailable,
    /// Kernel reported a non-positive peer PID in `SO_PEERCRED`.
    MissingPeerPid,
    /// Peer UID did not match the compositor's expected UID.
    UidMismatch {
        /// Peer UID reported by `SO_PEERCRED`.
        actual: u32,
        /// Required UID configured on the compositor.
        expected: u32,
    },
    /// Failed to read `/proc/<pid>/exe` for the connecting peer process.
    ProcExeUnavailable {
        /// Peer PID whose `/proc/<pid>/exe` symlink could not be read.
        pid: i32,
    },
    /// Peer executable was replaced or unlinked on disk (`/proc/<pid>/exe` ends with ` (deleted)`).
    DeletedExecutable {
        /// Raw symlink target read from `/proc/<pid>/exe`.
        exe: PathBuf,
    },
    /// Canonicalizing either the peer executable or expected `kylver-shell` path failed.
    CanonicalizationFailed {
        /// Path that failed canonicalization.
        path: PathBuf,
    },
    /// Canonical peer executable did not match the canonical expected `kylver-shell` binary.
    ExecutableMismatch {
        /// Canonical peer executable path.
        actual: PathBuf,
        /// Canonical expected `kylver-shell` path.
        expected: PathBuf,
    },
}

/// Result of authenticating an externally connecting Wayland client against
/// [`ExternalShellTrustConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustDecision {
    /// Client matched peer UID and canonical `kylver-shell` executable identity.
    TrustedShell {
        /// Verified OS process ID from `SO_PEERCRED`.
        pid: i32,
        /// Canonical executable path verified against `expected_exe`.
        exe: PathBuf,
    },
    /// Client did not satisfy external trusted-shell verification and remains unprivileged.
    Untrusted {
        /// Structured reason explaining why trust was not granted.
        reason: TrustRejectionReason,
    },
}

/// Pure identity verification helper comparing a peer's `SO_PEERCRED` UID and `/proc/<pid>/exe`
/// symlink target against the canonical expected `kylver-shell` binary path.
///
/// Rejects UID mismatches, unlinked/upgraded binaries whose `/proc/<pid>/exe` target ends with
/// `" (deleted)"`, unreadable/dangling paths, and any executable whose canonical path differs from
/// `expected_exe_canon`.
#[must_use]
pub fn verify_peer_identity(
    pid: i32,
    uid: Uid,
    expected_uid: Uid,
    peer_exe_link: &Path,
    expected_exe_canon: &Path,
) -> TrustDecision {
    if uid != expected_uid {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::UidMismatch {
                actual: uid.as_raw(),
                expected: expected_uid.as_raw(),
            },
        };
    }

    if is_deleted_proc_exe(peer_exe_link) {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::DeletedExecutable {
                exe: peer_exe_link.to_path_buf(),
            },
        };
    }

    let Ok(peer_canon) = std::fs::canonicalize(peer_exe_link) else {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::CanonicalizationFailed {
                path: peer_exe_link.to_path_buf(),
            },
        };
    };

    if peer_canon != expected_exe_canon {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::ExecutableMismatch {
                actual: peer_canon,
                expected: expected_exe_canon.to_path_buf(),
            },
        };
    }

    TrustDecision::TrustedShell {
        pid,
        exe: peer_canon,
    }
}

/// Verifies whether an accepted Unix domain socket peer is the expected external
/// `kylver-shell.service` process using safe `rustix::net::sockopt::socket_peercred`,
/// `/proc/<pid>/exe` canonical path equality, and an advisory `/proc/<pid>/cgroup` unit check.
#[must_use]
pub fn verify_external_shell_peer(
    stream: &UnixStream,
    trust: &ExternalShellTrustConfig,
) -> TrustDecision {
    let Ok(ucred) = socket_peercred(stream) else {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::PeerCredUnavailable,
        };
    };

    let pid = ucred.pid.as_raw_pid();
    if pid <= 0 {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::MissingPeerPid,
        };
    }

    if ucred.uid != trust.expected_uid {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::UidMismatch {
                actual: ucred.uid.as_raw(),
                expected: trust.expected_uid.as_raw(),
            },
        };
    }

    let Ok(expected_exe_canon) = canonicalize_expected_exe(&trust.expected_exe) else {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::CanonicalizationFailed {
                path: trust.expected_exe.clone(),
            },
        };
    };

    let proc_exe_path = PathBuf::from(format!("/proc/{pid}/exe"));
    let Ok(peer_exe_link) = std::fs::read_link(&proc_exe_path) else {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::ProcExeUnavailable { pid },
        };
    };

    let decision = verify_peer_identity(
        pid,
        ucred.uid,
        trust.expected_uid,
        &peer_exe_link,
        &expected_exe_canon,
    );

    if let TrustDecision::TrustedShell { pid, .. } = &decision
        && let Some(expected_unit) = trust.require_systemd_unit.as_deref()
    {
        let cgroup_path = PathBuf::from(format!("/proc/{pid}/cgroup"));
        match std::fs::read_to_string(&cgroup_path) {
            Ok(contents) if cgroup_mentions_unit(&contents, expected_unit) => {}
            Ok(_) => {
                warn!(
                    pid,
                    expected_unit,
                    "external kylver-shell peer matched UID and binary but cgroup did not contain expected systemd unit"
                );
            }
            Err(err) => {
                warn!(
                    pid,
                    expected_unit,
                    error = %err,
                    "failed to inspect /proc/<pid>/cgroup for external kylver-shell peer"
                );
            }
        }
    }

    decision
}

/// Classifies an incoming Wayland client accepted on `WAYLAND_DISPLAY` according to the active
/// [`ShellOwnershipMode`] and optional [`ExternalShellTrustConfig`].
///
/// - In [`ShellOwnershipMode::CompositorOwned`] and [`ShellOwnershipMode::Disabled`], regular
///   `ListeningSocket` connections ALWAYS receive `ClientState::default()` (`is_trusted_shell =
///   false`).
/// - In [`ShellOwnershipMode::ExternalSystemd`], peers authenticated by
///   [`verify_external_shell_peer`] receive [`ClientState::trusted_external_shell`]; all other
///   clients receive `ClientState::default()`.
#[must_use]
pub fn classify_accepted_client(
    stream: &UnixStream,
    mode: ShellOwnershipMode,
    trust: Option<&ExternalShellTrustConfig>,
) -> ClientState {
    if mode != ShellOwnershipMode::ExternalSystemd {
        return ClientState::default();
    }
    let Some(trust) = trust else {
        warn!(
            "ExternalSystemd shell ownership active without ExternalShellTrustConfig; treating client as untrusted"
        );
        return ClientState::default();
    };
    match verify_external_shell_peer(stream, trust) {
        TrustDecision::TrustedShell { pid, exe } => {
            info!(
                pid,
                exe = %exe.display(),
                "authenticated external kylver-shell peer via SO_PEERCRED"
            );
            ClientState::trusted_external_shell(pid)
        }
        TrustDecision::Untrusted { reason } => {
            if let TrustRejectionReason::DeletedExecutable { ref exe } = reason {
                warn!(
                    exe = %exe.display(),
                    "rejected external shell peer running a deleted/upgraded executable; restart kylver.service and kylver-shell.service"
                );
            } else {
                debug!(?reason, "accepted regular (untrusted) Wayland client");
            }
            ClientState::default()
        }
    }
}

fn is_deleted_proc_exe(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().ends_with(b" (deleted)")
}

fn canonicalize_expected_exe(path: &Path) -> std::io::Result<PathBuf> {
    if path.components().count() == 1
        && let Some(path_env) = std::env::var_os("PATH")
    {
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(path);
            if candidate.is_file() {
                return std::fs::canonicalize(candidate);
            }
        }
    }
    std::fs::canonicalize(path)
}

fn cgroup_mentions_unit(cgroup_contents: &str, unit: &str) -> bool {
    cgroup_contents.lines().any(|line| {
        line.splitn(3, ':')
            .nth(2)
            .is_some_and(|path| path.split('/').any(|segment| segment == unit))
    })
}

/// Spawns the trusted out-of-process `kylver-shell` binary connected via a pre-authenticated
/// `UnixStream::pair()` (`WAYLAND_SOCKET`) with `ClientState::is_trusted_shell = true`.
///
/// Clears `FD_CLOEXEC` on the child socket descriptor using safe `rustix::io::fcntl_setfd` so the
/// child inherits the pre-connected Wayland descriptor without any `unsafe` code.
///
/// # Errors
/// Returns an error if creating the socket pair, clearing `FD_CLOEXEC`, spawning `kylver-shell`,
/// or inserting the trusted client into `display_handle` fails.
pub fn spawn_trusted_shell(
    display_handle: &DisplayHandle,
    binary_hint: Option<&Path>,
    socket_name: &str,
) -> anyhow::Result<(Client, Child)> {
    spawn_trusted_shell_with_args(display_handle, binary_hint, &[], socket_name, &[])
}

/// Spawns the trusted out-of-process `kylver-shell` binary for a live [`KylverState`], inheriting
/// the compositor's live effective `(XCURSOR_THEME, XCURSOR_SIZE)` configuration from
/// [`KylverState::effective_cursor_config`] alongside any `extra_env` session overrides.
///
/// # Errors
/// Returns an error if creating the socket pair, clearing `FD_CLOEXEC`, spawning `kylver-shell`,
/// or inserting the trusted client into `state.display_handle` fails.
pub fn spawn_trusted_shell_for_state(
    state: &KylverState,
    binary_hint: Option<&Path>,
    args: &[&str],
    extra_env: &[(String, String)],
) -> anyhow::Result<(Client, Child)> {
    let (cursor_theme, cursor_size) = state.effective_cursor_config();
    let mut merged_env: Vec<(String, String)> = Vec::with_capacity(extra_env.len() + 2);
    merged_env.extend(
        extra_env
            .iter()
            .filter(|(k, _)| k != "XCURSOR_THEME" && k != "XCURSOR_SIZE")
            .cloned(),
    );
    merged_env.push(("XCURSOR_THEME".to_owned(), cursor_theme));
    merged_env.push(("XCURSOR_SIZE".to_owned(), cursor_size.to_string()));
    spawn_trusted_shell_with_args(
        &state.display_handle,
        binary_hint,
        args,
        &state.socket_name,
        &merged_env,
    )
}

/// Spawns the trusted out-of-process `kylver-shell` binary with explicit CLI arguments and
/// additional session environment variables, connected via a pre-authenticated
/// `UnixStream::pair()` (`WAYLAND_SOCKET`) with `ClientState::is_trusted_shell = true`.
///
/// Entries in `extra_env` (such as `KYLVER_SOCKET`, `XDG_CURRENT_DESKTOP`, `XDG_SESSION_DESKTOP`,
/// `XCURSOR_THEME`, `XCURSOR_SIZE`, or keyring variables) are passed directly to `Command::env`
/// without mutating process-wide environment state. `WAYLAND_SOCKET` is always pinned to the newly
/// created socket-pair descriptor and cannot be overridden by `extra_env`.
///
/// # Errors
/// Returns an error if creating the socket pair, clearing `FD_CLOEXEC`, spawning `kylver-shell`,
/// or inserting the trusted client into `display_handle` fails.
pub fn spawn_trusted_shell_with_args(
    display_handle: &DisplayHandle,
    binary_hint: Option<&Path>,
    args: &[&str],
    socket_name: &str,
    extra_env: &[(String, String)],
) -> anyhow::Result<(Client, Child)> {
    let binary = resolve_shell_binary(binary_hint);
    let (parent, child_stream) =
        UnixStream::pair().context("failed to create UnixStream pair for kylver-shell")?;

    fcntl_setfd(&child_stream, FdFlags::empty())
        .context("failed to clear FD_CLOEXEC on kylver-shell WAYLAND_SOCKET")?;
    let child_fd = child_stream.as_raw_fd();

    let has_explicit_theme = extra_env.iter().any(|(k, _)| k == "XCURSOR_THEME");
    let has_explicit_size = extra_env.iter().any(|(k, _)| k == "XCURSOR_SIZE");
    let (xcursor_theme, cursor_size_px) = if has_explicit_theme && has_explicit_size {
        crate::cursor_theme::effective_cursor_config(&kylver_tokens::CursorConfig::default())
    } else {
        #[cfg(test)]
        let cfg = kylver_tokens::CursorConfig::default();
        #[cfg(not(test))]
        let cfg = kylver_tokens::InputConfigStore::load_default()
            .snapshot()
            .config
            .cursor;
        crate::cursor_theme::effective_cursor_config(&cfg)
    };
    let xcursor_theme = crate::xwayland::sanitize_cursor_theme(&xcursor_theme).to_owned();
    let xcursor_size = cursor_size_px.to_string();
    let mut cmd = crate::rlimit::command(&binary);
    cmd.args(args)
        .env("WAYLAND_SOCKET", child_fd.to_string())
        .env("WAYLAND_DISPLAY", socket_name)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XCURSOR_SIZE", xcursor_size)
        .env("XCURSOR_THEME", xcursor_theme)
        .env_remove("DISPLAY");
    for (key, value) in extra_env {
        if key != "WAYLAND_SOCKET" {
            cmd.env(key, value);
        }
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn trusted shell binary {}", binary.display()))?;

    // Drop the child end in the parent immediately so client exit produces immediate EOF.
    drop(child_stream);

    let mut dh = display_handle.clone();
    let client = match dh.insert_client(parent, Arc::new(ClientState::trusted_shell())) {
        Ok(client) => client,
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err)
                .context("failed to register trusted kylver-shell client on Wayland display");
        }
    };

    info!(
        binary = %binary.display(),
        pid = child.id(),
        ?args,
        wayland_display = socket_name,
        "spawned trusted out-of-process kylver-shell"
    );

    Ok((client, child))
}

/// Resolves the `kylver-shell` executable path in priority order:
/// 1. Explicit `binary_hint` if provided.
/// 2. Non-empty `KYLVER_SHELL_BIN` environment variable override (useful in dev scripts and tests).
/// 3. Sibling `kylver-shell` next to `std::env::current_exe()` (including `../kylver-shell` when
///    invoked from a Cargo integration test binary under `target/<profile>/deps/`).
/// 4. Fallback bare `"kylver-shell"` resolved via `$PATH`.
#[must_use]
pub fn resolve_shell_binary(binary_hint: Option<&Path>) -> PathBuf {
    if let Some(hint) = binary_hint {
        return hint.to_path_buf();
    }
    if let Some(env_bin) = std::env::var_os("KYLVER_SHELL_BIN").filter(|v| !v.is_empty()) {
        return PathBuf::from(env_bin);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("kylver-shell");
        if sibling.is_file() {
            return sibling;
        }
        // Handle Cargo test executable layouts (`target/<profile>/deps/<bin>` and
        // `target/<profile>/build/<pkg>/<hash>/out/<bin>`).
        for ancestor in dir.ancestors().skip(1).take(4) {
            let candidate = ancestor.join("kylver-shell");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from("kylver-shell")
}

/// Numeric Z-order rank for [`PanelLayer`] (higher renders and hit-tests in front).
#[must_use]
pub const fn panel_layer_rank(layer: PanelLayer) -> u8 {
    match layer {
        PanelLayer::Background => 0,
        PanelLayer::Bottom => 1,
        PanelLayer::Bar => 2,
        PanelLayer::Top => 3,
        PanelLayer::Overlay => 4,
        _ => 3,
    }
}

/// Deterministic Z-order and exclusive keyboard focus key for a shell panel (higher sorts in
/// front).
///
/// Within the same [`PanelLayer`], capture UI (`capture-overlay`, then `capture-hud`) always
/// stacks strictly above regular shell panels (such as `launcher`, `luau-modal`, or
/// `notification-toast`) regardless of creation order (`PanelId`). This guarantees that opening
/// screenshot/video capture while the Start Menu, a bar popup, or a modal is visible renders
/// `capture-overlay` on top and routes pointer hit-testing and exclusive keyboard focus cleanly
/// to `capture-overlay`.
#[must_use]
fn panel_stacking_key(panel: &ShellPanelRecord) -> (u8, u8, PanelId) {
    let capture_tier = match panel.panel_key.as_str() {
        crate::capture::CAPTURE_OVERLAY_PANEL_KEY => 2,
        crate::capture::CAPTURE_HUD_PANEL_KEY => 1,
        _ => 0,
    };
    (panel_layer_rank(panel.layer), capture_tier, panel.id)
}

/// Wire string name for [`PanelRole`] used in [`PanelSummary`].
#[must_use]
pub const fn panel_role_name(role: PanelRole) -> &'static str {
    match role {
        PanelRole::Bar => "bar",
        PanelRole::Launcher => "launcher",
        PanelRole::Panel => "panel",
        PanelRole::Modal => "modal",
        PanelRole::Hud => "hud",
        PanelRole::Notification => "notification",
        _ => "panel",
    }
}

/// Wire string name for [`PanelLayer`] used in [`PanelSummary`].
#[must_use]
pub const fn panel_layer_name(layer: PanelLayer) -> &'static str {
    match layer {
        PanelLayer::Background => "background",
        PanelLayer::Bottom => "bottom",
        PanelLayer::Bar => "bar",
        PanelLayer::Top => "top",
        PanelLayer::Overlay => "overlay",
        _ => "top",
    }
}

impl GlobalDispatch<KylverShellManagerV1, ()> for KylverState {
    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        client: &Client,
        resource: New<KylverShellManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let client_id = client.id();
        info!(
            ?client_id,
            "trusted kylver-shell bound kylver_shell_manager_v1"
        );
        state.shell.register_manager(client_id, manager.clone());

        let snapshot = state.compositor_snapshot();
        if let Ok(json) = serde_json::to_string(&snapshot) {
            state.shell.broadcast_state_snapshot(json);
        }
        let theme_toml = state.theme_toml_payload();
        if !theme_toml.is_empty() {
            send_theme_changed(&manager, &theme_toml);
        }
        if manager.version() >= 4 && state.core.is_locked() {
            manager.lock_state_changed(1, u32::from(state.is_session_lock_secure()));
        }
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::security_context::can_view_trusted_shell(&client)
    }
}

impl Dispatch<KylverShellManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &KylverShellManagerV1,
        request: kylver_shell_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            kylver_shell_manager_v1::Request::CreatePanel {
                id,
                surface,
                output,
                role,
                layer,
                panel_id,
            } => {
                let role = role.into_result().unwrap_or(PanelRole::Panel);
                let layer = layer.into_result().unwrap_or(PanelLayer::Top);
                let numeric_id = state.shell.allocate_panel_id();
                let panel_resource = data_init.init(id, numeric_id);

                let requested_output = if let Some(res) = output.as_ref() {
                    let Some(out) = state
                        .outputs
                        .output_by_resource(res)
                        .filter(|out| out.is_independent())
                    else {
                        panel_resource.closed();
                        return;
                    };
                    Some(out)
                } else {
                    None
                };
                let pinned_output_id = requested_output.map(|out| out.id);
                let target_output = requested_output
                    .or_else(|| state.focused_output())
                    .or_else(|| state.primary_output());

                let (out_w, out_h, scale_120, output_name) = if let Some(target) = target_output {
                    target.wl_output.enter(&surface);
                    let logical = target.logical_size();
                    (
                        u32::try_from(logical.width.max(1)).unwrap_or(1),
                        u32::try_from(logical.height.max(1)).unwrap_or(1),
                        target.info.scale_120.max(60),
                        target.info.name.clone(),
                    )
                } else {
                    let out_size = state.core.output_size();
                    let fallback_name = output
                        .as_ref()
                        .and_then(Output::from_resource)
                        .map(|out| out.name())
                        .unwrap_or_else(|| "kylver-0".to_owned());
                    (
                        u32::try_from(out_size.width.max(1)).unwrap_or(1),
                        u32::try_from(out_size.height.max(1)).unwrap_or(1),
                        120,
                        fallback_name,
                    )
                };

                let record = ShellPanelRecord {
                    id: numeric_id,
                    panel_key: panel_id.clone(),
                    surface,
                    resource: panel_resource.clone(),
                    client_id: client.id(),
                    role,
                    layer,
                    output_id: pinned_output_id,
                    output_name: Some(output_name.clone()),
                    geometry: PanelGeometry::default(),
                    exclusive_edge: Edge::None,
                    exclusive_size: 0,
                    keyboard_interactivity: KeyboardInteractivity::None,
                    visible: false,
                    ring_layout: None,
                    ring_fd: None,
                    pending_ring: None,
                    pending_commit: None,
                    superseded_atlas_commits: Vec::new(),
                    last_glass: PanelGlassSpec::default(),
                    wants_next_frame: false,
                    last_frame_seq: None,
                };
                state.shell.insert_panel(record);

                info!(
                    panel = %numeric_id,
                    panel_key = %panel_id,
                    role = panel_role_name(role),
                    layer = panel_layer_name(layer),
                    output = %output_name,
                    output_id = ?pinned_output_id,
                    scale_120,
                    "created kylver_shell_panel_v1"
                );

                panel_resource.configure(out_w, out_h, scale_120, output_name);
                state.sync_shell_exclusive_zone();
                state.push_shell_state_snapshot();
                state.needs_redraw = true;
            }
            kylver_shell_manager_v1::Request::SwitchWorkspace { workspace_id } => {
                state.dispatch(Action::SwitchWorkspace(workspace_id.max(1)));
            }
            kylver_shell_manager_v1::Request::CycleLayout => {
                state.dispatch(Action::CycleWorkspaceLayout);
            }
            kylver_shell_manager_v1::Request::SetLayout { layout_id } => {
                if let Err(err) = state.set_layout(&layout_id) {
                    warn!(layout_id = %layout_id, error = %err, "shell requested unknown layout");
                }
            }
            kylver_shell_manager_v1::Request::FocusWindow {
                window_id_lo,
                window_id_hi,
            } => {
                let id = WindowId(unpack_u64(window_id_lo, window_id_hi));
                let _ = state.focus_window(id);
            }
            kylver_shell_manager_v1::Request::CloseWindow {
                window_id_lo,
                window_id_hi,
            } => {
                let id = WindowId(unpack_u64(window_id_lo, window_id_hi));
                let _ = state.close_window(id);
            }
            kylver_shell_manager_v1::Request::ToggleFloat {
                window_id_lo,
                window_id_hi,
            } => {
                let id = WindowId(unpack_u64(window_id_lo, window_id_hi));
                if state.core.window(id).is_some() {
                    state.dispatch(Action::ToggleFloating { id });
                }
            }
            kylver_shell_manager_v1::Request::ReloadTheme => {
                let _ = state.reload_theme();
            }
            kylver_shell_manager_v1::Request::ShellReply {
                seq,
                ok,
                json_payload,
            } => {
                state.shell.record_shell_reply(seq, ok != 0, json_payload);
            }
            kylver_shell_manager_v1::Request::ShellReplyFd {
                seq,
                ok,
                memfd,
                byte_size,
            } => match read_shell_reply_memfd(memfd, byte_size) {
                Ok(json_payload) => {
                    state.shell.record_shell_reply(seq, ok != 0, json_payload);
                }
                Err(err) => {
                    warn!(
                        seq,
                        byte_size,
                        error = %err,
                        "failed to read kylver_shell_manager_v1.shell_reply_fd payload"
                    );
                    state.shell.record_shell_reply(
                        seq,
                        false,
                        format!("invalid shell_reply_fd payload: {err}"),
                    );
                }
            },
            kylver_shell_manager_v1::Request::CaptureRequest { action, args_json } => {
                state.execute_capture_wire_request(&action, &args_json);
            }
            kylver_shell_manager_v1::Request::QuitSession => {
                info!(
                    client_id = ?client.id(),
                    "trusted kylver-shell requested session logout via kylver_shell_manager_v1.quit_session"
                );
                state.dispatch(Action::Quit);
            }
            kylver_shell_manager_v1::Request::SetNightLight {
                enabled,
                temperature_k,
                mode,
            } => {
                info!(
                    client_id = ?client.id(),
                    enabled = enabled != 0,
                    temperature_k,
                    mode = %mode,
                    "updating Night Light via kylver_shell_manager_v1.set_night_light"
                );
                state.apply_shell_night_light(enabled != 0, temperature_k, &mode);
            }
            kylver_shell_manager_v1::Request::SetDpms { mode, output_name } => {
                let core_mode = match mode.into_result() {
                    Ok(WireDpmsMode::Off) => DpmsMode::Off,
                    Ok(WireDpmsMode::On) => DpmsMode::On,
                    Ok(WireDpmsMode::Toggle) => DpmsMode::Toggle,
                    _ => {
                        warn!(
                            client_id = ?client.id(),
                            ?mode,
                            output_name = %output_name,
                            "ignoring kylver_shell_manager_v1.set_dpms with unknown mode"
                        );
                        return;
                    }
                };
                info!(
                    client_id = ?client.id(),
                    mode = core_mode.as_str(),
                    output_name = %output_name,
                    "trusted kylver-shell requested DPMS update via kylver_shell_manager_v1.set_dpms"
                );
                let trimmed = output_name.trim();
                let target_output = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                state.request_dpms(core_mode, target_output);
            }
            kylver_shell_manager_v1::Request::RequestLock => {
                info!(
                    client_id = ?client.id(),
                    already_locked = state.core.is_locked(),
                    "trusted kylver-shell requested session lock via kylver_shell_manager_v1.request_lock"
                );
                state.dispatch(Action::LockSession);
            }
            kylver_shell_manager_v1::Request::SwitchKeyboardLayout { delta } => {
                debug!(
                    client_id = ?client.id(),
                    delta,
                    "trusted kylver-shell requested keyboard layout cycle via kylver_shell_manager_v1.switch_keyboard_layout"
                );
                state.dispatch(Action::CycleKeyboardLayout { delta });
            }
            kylver_shell_manager_v1::Request::SetKeyboardLayoutIndex { index } => {
                debug!(
                    client_id = ?client.id(),
                    index,
                    "trusted kylver-shell requested keyboard layout index via kylver_shell_manager_v1.set_keyboard_layout_index"
                );
                state.dispatch(Action::SetKeyboardLayoutIndex(index));
            }
            kylver_shell_manager_v1::Request::SyncAppCatalogFd { memfd, byte_size } => {
                match read_bounded_memfd(
                    memfd,
                    byte_size,
                    MAX_APP_CATALOG_BYTES,
                    "sync_app_catalog_fd",
                ) {
                    Ok(json_payload) => {
                        match serde_json::from_str::<Vec<AppCatalogWireEntry>>(&json_payload) {
                            Ok(entries) => {
                                debug!(
                                    client_id = ?client.id(),
                                    bytes = json_payload.len(),
                                    entries = entries.len(),
                                    "parsed synced app catalog payload from kylver-shell (v6)"
                                );
                                state.shell.set_app_catalog_json(json_payload);
                                state.on_shell_app_catalog_sync(entries);
                            }
                            Err(err) => {
                                warn!(
                                    client_id = ?client.id(),
                                    bytes = json_payload.len(),
                                    error = %err,
                                    "ignoring malformed kylver_shell_manager_v1.sync_app_catalog_fd JSON"
                                );
                            }
                        }
                    }
                    Err(err) => {
                        warn!(
                            client_id = ?client.id(),
                            byte_size,
                            error = %err,
                            "failed to read kylver_shell_manager_v1.sync_app_catalog_fd payload"
                        );
                    }
                }
            }
            kylver_shell_manager_v1::Request::SyncActivitySnapshot { json_payload } => {
                match serde_json::from_str::<ActivitySnapshot>(&json_payload) {
                    Ok(snapshot) => {
                        debug!(
                            client_id = ?client.id(),
                            active_media_pids = snapshot.active_media_pids.len(),
                            active_media_app_names = snapshot.active_media_app_names.len(),
                            dbus_service_pids = snapshot.dbus_service_pids.len(),
                            "received ActivitySnapshot via kylver_shell_manager_v1.sync_activity_snapshot"
                        );
                        state.on_shell_activity_snapshot(snapshot);
                    }
                    Err(err) => {
                        warn!(
                            client_id = ?client.id(),
                            error = %err,
                            "ignoring malformed kylver_shell_manager_v1.sync_activity_snapshot payload"
                        );
                    }
                }
            }
            kylver_shell_manager_v1::Request::Destroy => {
                state.shell.remove_manager(resource);
                if !state.shell.is_connected() {
                    state.on_shell_activity_disconnected();
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        client_id: ClientId,
        resource: &KylverShellManagerV1,
        _data: &(),
    ) {
        state.shell.remove_manager(resource);
        if !state.shell.is_connected() {
            state.on_shell_activity_disconnected();
        }
        let pruned = state.shell.remove_panels_for_client(&client_id);
        if !pruned.is_empty() {
            for panel in &pruned {
                state.prune_touch_points_for_surface(&panel.surface.id());
            }
            info!(
                ?client_id,
                pruned_panels = pruned.len(),
                "pruned shell panels after kylver_shell_manager_v1 disconnect"
            );
        }
        state.sync_shell_exclusive_zone();
        state.sync_shell_keyboard_focus();
        state.refresh_pointer_focus(state.elapsed_ms());
        state.recompute_idle_inhibition(Instant::now());
        state.needs_redraw = true;
    }
}

impl Dispatch<KylverShellPanelV1, PanelId> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &KylverShellPanelV1,
        request: kylver_shell_panel_v1::Request,
        panel_id: &PanelId,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            kylver_shell_panel_v1::Request::AttachRing { memfd, byte_size } => {
                let byte_size_usize = usize::try_from(byte_size).unwrap_or(usize::MAX);
                let retained_fd = memfd.try_clone().ok();
                match ShmRingReader::from_fd(memfd, byte_size_usize) {
                    Ok(reader) => {
                        let layout = *reader.layout();
                        if let Some(panel) = state.shell.panel_mut(*panel_id) {
                            panel.ring_layout = Some(layout);
                            panel.ring_fd = retained_fd.map(|fd| (fd, byte_size_usize));
                            panel.pending_ring = Some(reader);
                            for old in panel.superseded_atlas_commits.drain(..) {
                                if resource.is_alive() {
                                    resource.frame_done(old.slot_idx, old.frame_seq);
                                }
                            }
                            state.needs_redraw = true;
                            debug!(
                                panel = %panel_id,
                                byte_size,
                                max_instances = layout.max_instances(),
                                atlas_width = layout.atlas_width(),
                                atlas_max_height = layout.atlas_max_height(),
                                "attached validated memfd ring to shell panel"
                            );
                        }
                    }
                    Err(err) => {
                        warn!(
                            panel = %panel_id,
                            byte_size,
                            error = %err,
                            "rejected invalid memfd ring on kylver_shell_panel_v1.attach_ring"
                        );
                    }
                }
            }
            kylver_shell_panel_v1::Request::SetGeometry {
                x,
                y,
                width,
                height,
            } => {
                let mut changed = false;
                if let Some(panel) = state.shell.panel_mut(*panel_id) {
                    let next = PanelGeometry {
                        x,
                        y,
                        width,
                        height,
                    };
                    if panel.geometry != next {
                        panel.geometry = next;
                        changed = true;
                    }
                }
                if changed {
                    state.sync_shell_exclusive_zone();
                    state.sync_pointer_focus_if_changed(state.elapsed_ms());
                    state.push_shell_state_snapshot();
                    state.needs_redraw = true;
                }
            }
            kylver_shell_panel_v1::Request::SetExclusiveZone { edge, size } => {
                let edge = edge.into_result().unwrap_or(Edge::None);
                if let Some(panel) = state.shell.panel_mut(*panel_id) {
                    panel.exclusive_edge = edge;
                    panel.exclusive_size = size.max(0);
                }
                state.sync_shell_exclusive_zone();
                state.needs_redraw = true;
            }
            kylver_shell_panel_v1::Request::SetKeyboardInteractivity { mode } => {
                let mode = mode.into_result().unwrap_or(KeyboardInteractivity::None);
                if let Some(panel) = state.shell.panel_mut(*panel_id) {
                    panel.keyboard_interactivity = mode;
                }
                state.sync_shell_keyboard_focus();
            }
            kylver_shell_panel_v1::Request::SetVisible { visible } => {
                let visible = visible != 0;
                let mut changed = false;
                let mut is_capture_overlay = false;
                let mut dirty_panel_output: Option<(Option<OutputId>, Option<String>, bool)> = None;
                if let Some(panel) = state.shell.panel_mut(*panel_id)
                    && panel.visible != visible
                {
                    panel.visible = visible;
                    changed = true;
                    is_capture_overlay =
                        panel.panel_key == crate::capture::CAPTURE_OVERLAY_PANEL_KEY;
                    let is_capture_ui = is_capture_overlay
                        || panel.panel_key == crate::capture::CAPTURE_HUD_PANEL_KEY;
                    dirty_panel_output =
                        Some((panel.output_id, panel.output_name.clone(), is_capture_ui));
                }
                if changed {
                    let time_ms =
                        u32::try_from(state.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
                    if is_capture_overlay {
                        if visible {
                            state.prepare_seat_for_capture_overlay(time_ms);
                            state.capture.on_capture_overlay_shown();
                        } else {
                            state.capture.request_unfreeze();
                        }
                    }
                    state.sync_shell_exclusive_zone();
                    state.sync_shell_keyboard_focus();
                    state.refresh_pointer_focus(time_ms);
                    state.recompute_idle_inhibition(Instant::now());
                    if !state.core.is_locked()
                        && state.image_capture.has_damage_tracking_sessions()
                        && let Some((out_id, out_name, false)) = dirty_panel_output
                    {
                        if let Some(name) = out_id
                            .and_then(|oid| state.outputs.get(oid))
                            .map(|o| o.info.name.clone())
                            .or(out_name)
                        {
                            state.image_capture.mark_output_dirty(&name);
                        } else {
                            state.image_capture.mark_all_outputs_dirty();
                        }
                    }
                    state.push_shell_state_snapshot();
                    state.needs_redraw = true;
                }
            }
            kylver_shell_panel_v1::Request::CommitFrame {
                slot_idx,
                frame_seq,
                instance_count,
                atlas_dirty_y_start,
                atlas_dirty_y_end,
                atlas_width,
                atlas_height,
                glass_blur_px,
                glass_opacity_u8,
                wants_next_frame,
            } => {
                let meta = FrameCommitMeta {
                    slot_idx,
                    frame_seq,
                    instance_count,
                    atlas_dirty_y_start,
                    atlas_dirty_y_end,
                    atlas_width,
                    atlas_height,
                    glass: PanelGlassSpec {
                        blur_px: glass_blur_px,
                        opacity_u8: u8::try_from(glass_opacity_u8).unwrap_or(u8::MAX),
                    },
                    wants_next_frame: wants_next_frame != 0,
                };

                let headless_ack = !state.track_renderer_buffers;
                let mut capture_dirty_target: Option<(Option<OutputId>, Option<String>)> = None;
                if let Some(panel) = state.shell.panel_mut(*panel_id) {
                    if let Some(ref layout) = panel.ring_layout
                        && let Err(err) = layout.validate_commit(&meta)
                    {
                        warn!(
                            panel = %panel_id,
                            frame_seq,
                            error = %err,
                            "rejected out-of-bounds commit_frame metadata"
                        );
                        return;
                    }
                    panel.last_glass = meta.glass;
                    panel.wants_next_frame = meta.wants_next_frame;
                    if panel.visible
                        && panel.panel_key != crate::capture::CAPTURE_OVERLAY_PANEL_KEY
                        && panel.panel_key != crate::capture::CAPTURE_HUD_PANEL_KEY
                    {
                        capture_dirty_target = Some((panel.output_id, panel.output_name.clone()));
                    }
                    if headless_ack {
                        for old in panel.superseded_atlas_commits.drain(..) {
                            if resource.is_alive() {
                                resource.frame_done(old.slot_idx, old.frame_seq);
                            }
                        }
                        if let Some(prev) = panel.pending_commit.take()
                            && resource.is_alive()
                        {
                            resource.frame_done(prev.slot_idx, prev.frame_seq);
                        }
                        panel.last_frame_seq = Some(frame_seq);
                        resource.frame_done(slot_idx, frame_seq);
                    } else {
                        let evicted = crate::rune_surface::coalesce_pending_commit(
                            &mut panel.pending_commit,
                            &mut panel.superseded_atlas_commits,
                            meta,
                            panel.ring_layout.is_some(),
                        );
                        if resource.is_alive() {
                            for old in evicted {
                                resource.frame_done(old.slot_idx, old.frame_seq);
                            }
                        }
                        state.needs_redraw = true;
                    }
                }
                if !state.core.is_locked()
                    && state.image_capture.has_damage_tracking_sessions()
                    && let Some((out_id, out_name)) = capture_dirty_target
                {
                    if let Some(name) = out_id
                        .and_then(|oid| state.outputs.get(oid))
                        .map(|o| o.info.name.clone())
                        .or(out_name)
                    {
                        state.image_capture.mark_output_dirty(&name);
                    } else {
                        state.image_capture.mark_all_outputs_dirty();
                    }
                }
            }
            kylver_shell_panel_v1::Request::Destroy => {
                state.remove_shell_panel(*panel_id);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        _resource: &KylverShellPanelV1,
        panel_id: &PanelId,
    ) {
        state.remove_shell_panel(*panel_id);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::{fs::symlink, net::UnixStream},
        path::{Path, PathBuf},
        sync::Arc,
    };

    use kylver_core::Size;
    use kylver_protocol::{
        ipc::CompositorSnapshot,
        wayland::client::kylver_shell_manager_v1::{
            Event as ClientManagerEvent, KylverShellManagerV1 as ClientManager,
        },
    };
    use rustix::process::{Uid, getuid};
    use smithay::reexports::wayland_server::Display;
    use tempfile::TempDir;
    use wayland_client::{Connection, Dispatch, QueueHandle, protocol::wl_registry};

    use super::{
        ExternalShellTrustConfig, TrustDecision, TrustRejectionReason, cgroup_mentions_unit,
        classify_accepted_client, spawn_trusted_shell_with_args, verify_peer_identity,
    };
    use crate::{
        shell_supervisor::{ShellOwnershipMode, SupervisorStatus},
        state::{ClientState, KylverState},
    };

    #[test]
    fn verify_peer_identity_accepts_matching_uid_and_canonical_or_symlink_exe() {
        let dir = TempDir::new().expect("create tempdir");
        let shell_bin = dir.path().join("kylver-shell");
        fs::write(&shell_bin, b"#!/bin/sh\n").expect("write dummy shell binary");
        let shell_canon = fs::canonicalize(&shell_bin).expect("canonicalize shell binary");

        let uid = Uid::from_raw(1000);
        assert_eq!(
            verify_peer_identity(4242, uid, uid, &shell_bin, &shell_canon),
            TrustDecision::TrustedShell {
                pid: 4242,
                exe: shell_canon.clone(),
            }
        );

        // Symlink resolving to the canonical binary must also be accepted (e.g. /bin -> /usr/bin).
        let alias = dir.path().join("kylver-shell-link");
        symlink(&shell_bin, &alias).expect("create symlink to shell binary");
        assert_eq!(
            verify_peer_identity(4243, uid, uid, &alias, &shell_canon),
            TrustDecision::TrustedShell {
                pid: 4243,
                exe: shell_canon,
            }
        );
    }

    #[test]
    fn verify_peer_identity_rejects_uid_exe_symlink_dangling_and_deleted_mismatches() {
        let dir = TempDir::new().expect("create tempdir");
        let shell_bin = dir.path().join("kylver-shell");
        let other_bin = dir.path().join("other-client");
        fs::write(&shell_bin, b"shell").expect("write shell binary");
        fs::write(&other_bin, b"other").expect("write other binary");
        let shell_canon = fs::canonicalize(&shell_bin).expect("canonicalize shell");
        let other_canon = fs::canonicalize(&other_bin).expect("canonicalize other");

        let expected_uid = Uid::from_raw(1000);
        let wrong_uid = Uid::from_raw(1001);

        // 1. Wrong UID rejected.
        assert_eq!(
            verify_peer_identity(100, wrong_uid, expected_uid, &shell_bin, &shell_canon),
            TrustDecision::Untrusted {
                reason: TrustRejectionReason::UidMismatch {
                    actual: 1001,
                    expected: 1000,
                },
            }
        );

        // 2. Wrong executable rejected.
        assert_eq!(
            verify_peer_identity(101, expected_uid, expected_uid, &other_bin, &shell_canon),
            TrustDecision::Untrusted {
                reason: TrustRejectionReason::ExecutableMismatch {
                    actual: other_canon.clone(),
                    expected: shell_canon.clone(),
                },
            }
        );

        // 3. Symlink pointing to wrong executable rejected.
        let fake_link = dir.path().join("spoofed-kylver-shell");
        symlink(&other_bin, &fake_link).expect("create spoofed symlink");
        assert_eq!(
            verify_peer_identity(102, expected_uid, expected_uid, &fake_link, &shell_canon),
            TrustDecision::Untrusted {
                reason: TrustRejectionReason::ExecutableMismatch {
                    actual: other_canon,
                    expected: shell_canon.clone(),
                },
            }
        );

        // 4. Dangling symlink rejected.
        let dangling = dir.path().join("dangling-shell");
        symlink(dir.path().join("missing-target"), &dangling).expect("create dangling symlink");
        assert_eq!(
            verify_peer_identity(103, expected_uid, expected_uid, &dangling, &shell_canon),
            TrustDecision::Untrusted {
                reason: TrustRejectionReason::CanonicalizationFailed { path: dangling },
            }
        );

        // 5. Kernel ` (deleted)` proc exe link rejected (even if a file with that literal suffix
        //    were somehow present on disk).
        let deleted_synthetic = PathBuf::from(format!("{} (deleted)", shell_canon.display()));
        assert_eq!(
            verify_peer_identity(
                104,
                expected_uid,
                expected_uid,
                &deleted_synthetic,
                &shell_canon
            ),
            TrustDecision::Untrusted {
                reason: TrustRejectionReason::DeletedExecutable {
                    exe: deleted_synthetic,
                },
            }
        );

        let literal_deleted = dir.path().join("kylver-shell (deleted)");
        fs::write(&literal_deleted, b"deleted-suffix").expect("write literal deleted file");
        assert_eq!(
            verify_peer_identity(
                105,
                expected_uid,
                expected_uid,
                &literal_deleted,
                &shell_canon
            ),
            TrustDecision::Untrusted {
                reason: TrustRejectionReason::DeletedExecutable {
                    exe: literal_deleted,
                },
            }
        );
    }

    #[test]
    fn cgroup_mentions_unit_matches_exact_systemd_unit_segment() {
        let valid_v2 =
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/kylver-shell.service\n";
        assert!(cgroup_mentions_unit(valid_v2, "kylver-shell.service"));

        let valid_subgroup =
            "0::/user.slice/user-1000.slice/user@1000.service/kylver-shell.service/worker\n";
        assert!(cgroup_mentions_unit(valid_subgroup, "kylver-shell.service"));

        let spoofed_prefix =
            "0::/user.slice/user-1000.slice/user@1000.service/fake-kylver-shell.service\n";
        assert!(!cgroup_mentions_unit(
            spoofed_prefix,
            "kylver-shell.service"
        ));

        let other_unit = "0::/user.slice/user-1000.slice/user@1000.service/foot.service\n";
        assert!(!cgroup_mentions_unit(other_unit, "kylver-shell.service"));
    }

    #[test]
    fn classify_accepted_client_enforces_ownership_mode_and_peercred() {
        let current_exe = std::env::current_exe().expect("resolve current test executable");
        let current_uid = getuid();
        let current_pid = i32::try_from(std::process::id()).expect("current pid fits i32");

        let matching_trust = ExternalShellTrustConfig {
            expected_uid: current_uid,
            expected_exe: current_exe.clone(),
            require_systemd_unit: None,
        };

        let (server_sock, _client_sock) = UnixStream::pair().expect("create UnixStream pair");

        // CompositorOwned and Disabled must NEVER trust connections accepted on WAYLAND_DISPLAY.
        assert!(
            !classify_accepted_client(
                &server_sock,
                ShellOwnershipMode::CompositorOwned,
                Some(&matching_trust),
            )
            .is_trusted_shell
        );
        assert!(
            !classify_accepted_client(
                &server_sock,
                ShellOwnershipMode::Disabled,
                Some(&matching_trust),
            )
            .is_trusted_shell
        );

        // ExternalSystemd without trust config stays untrusted.
        assert!(
            !classify_accepted_client(&server_sock, ShellOwnershipMode::ExternalSystemd, None)
                .is_trusted_shell
        );

        // ExternalSystemd with matching UID + canonical exe authenticates peer via SO_PEERCRED.
        let trusted = classify_accepted_client(
            &server_sock,
            ShellOwnershipMode::ExternalSystemd,
            Some(&matching_trust),
        );
        assert!(trusted.is_trusted_shell);
        assert_eq!(trusted.trusted_shell_pid, Some(current_pid));

        // ExternalSystemd rejects mismatched UID.
        let wrong_uid = Uid::from_raw(current_uid.as_raw().wrapping_add(1));
        let bad_uid_trust = ExternalShellTrustConfig {
            expected_uid: wrong_uid,
            expected_exe: current_exe,
            require_systemd_unit: None,
        };
        assert!(
            !classify_accepted_client(
                &server_sock,
                ShellOwnershipMode::ExternalSystemd,
                Some(&bad_uid_trust),
            )
            .is_trusted_shell
        );

        // ExternalSystemd rejects mismatched executable.
        let dir = TempDir::new().expect("create tempdir");
        let different_exe = dir.path().join("not-this-test-binary");
        fs::write(&different_exe, b"other").expect("write other file");
        let bad_exe_trust = ExternalShellTrustConfig {
            expected_uid: current_uid,
            expected_exe: different_exe,
            require_systemd_unit: None,
        };
        assert!(
            !classify_accepted_client(
                &server_sock,
                ShellOwnershipMode::ExternalSystemd,
                Some(&bad_exe_trust),
            )
            .is_trusted_shell
        );
    }

    #[derive(Default)]
    struct ShellProtocolTestClient {
        advertised_manager_version: Option<u32>,
        manager: Option<ClientManager>,
        snapshots: Vec<String>,
        theme_updates: usize,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for ShellProtocolTestClient {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
                && interface == "kylver_shell_manager_v1"
            {
                state.advertised_manager_version = Some(version);
                state.manager =
                    Some(registry.bind::<ClientManager, _, _>(name, version.min(2), qh, ()));
            }
        }
    }

    impl Dispatch<ClientManager, ()> for ShellProtocolTestClient {
        fn event(
            state: &mut Self,
            _: &ClientManager,
            event: ClientManagerEvent,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                ClientManagerEvent::StateSnapshot { json_payload } => {
                    state.snapshots.push(json_payload);
                }
                ClientManagerEvent::StateSnapshotFd { memfd, byte_size } => {
                    let payload = super::read_shell_reply_memfd(memfd, byte_size)
                        .expect("read state_snapshot_fd");
                    state.snapshots.push(payload);
                }
                ClientManagerEvent::ThemeChanged { .. }
                | ClientManagerEvent::ThemeChangedFd { .. } => {
                    state.theme_updates += 1;
                }
                _ => {}
            }
        }
    }

    fn pump_shell_client(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        conn: &Connection,
        queue: &mut wayland_client::EventQueue<ShellProtocolTestClient>,
        client: &mut ShellProtocolTestClient,
    ) {
        for _ in 0..4 {
            let _ = conn.flush();
            display.dispatch_clients(state).expect("dispatch server");
            display.flush_clients().expect("flush server");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("dispatch client");
        }
    }

    #[test]
    fn manager_v2_quit_session_dispatches_action_quit_and_populates_snapshot_telemetry() {
        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-shell-v2-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        state.sync_shell_supervisor_telemetry(
            ShellOwnershipMode::CompositorOwned,
            SupervisorStatus::Running { pid: 9999 },
            2,
        );
        state.xwayland_restart_count = 1;

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted client");

        let conn = Connection::from_socket(client_sock).expect("connect client");
        let mut queue = conn.new_event_queue::<ShellProtocolTestClient>();
        let qh = queue.handle();
        let mut client = ShellProtocolTestClient::default();
        let _registry = conn.display().get_registry(&qh, ());

        pump_shell_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert_eq!(client.advertised_manager_version, Some(6));
        let manager = client
            .manager
            .clone()
            .expect("trusted client must bind kylver_shell_manager_v1");
        assert!(
            !client.snapshots.is_empty(),
            "initial bind must deliver a state_snapshot"
        );
        assert!(
            client.theme_updates >= 1,
            "initial bind must deliver theme_changed"
        );

        let snap: CompositorSnapshot =
            serde_json::from_str(&client.snapshots[0]).expect("parse CompositorSnapshot");
        assert_eq!(
            snap.shell_ownership_mode.as_deref(),
            Some("compositor-owned")
        );
        assert_eq!(snap.shell_supervisor_state.as_deref(), Some("running"));
        assert_eq!(snap.shell_restart_count, Some(2));
        assert_eq!(snap.xwayland_restart_count, Some(1));

        assert!(!state.should_quit);
        manager.quit_session();
        pump_shell_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            state.should_quit,
            "kylver_shell_manager_v1.quit_session must dispatch Action::Quit"
        );
    }

    #[test]
    fn reconnecting_trusted_shell_prunes_dead_manager_and_receives_fresh_snapshot_and_theme() {
        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-shell-reconnect-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // 1. Connect first trusted shell and observe initial snapshot + theme.
        {
            let (server_sock, client_sock) = UnixStream::pair().expect("socket pair 1");
            let _server_client = display
                .handle()
                .insert_client(
                    server_sock,
                    Arc::new(ClientState::trusted_external_shell(101)),
                )
                .expect("insert trusted client 1");

            let conn = Connection::from_socket(client_sock).expect("connect client 1");
            let mut queue = conn.new_event_queue::<ShellProtocolTestClient>();
            let qh = queue.handle();
            let mut client1 = ShellProtocolTestClient::default();
            let _registry = conn.display().get_registry(&qh, ());

            pump_shell_client(&mut display, &mut state, &conn, &mut queue, &mut client1);
            assert!(client1.manager.is_some());
            assert_eq!(client1.snapshots.len(), 1);
            assert_eq!(client1.theme_updates, 1);
            assert!(state.shell.is_connected());
        }

        // Dispatch disconnect of first shell.
        display
            .dispatch_clients(&mut state)
            .expect("dispatch disconnect");
        assert!(!state.shell.is_connected());

        // 2. Connect second trusted shell (simulating `systemctl --user restart kylver-shell.service`).
        let (server_sock2, client_sock2) = UnixStream::pair().expect("socket pair 2");
        let _server_client2 = display
            .handle()
            .insert_client(
                server_sock2,
                Arc::new(ClientState::trusted_external_shell(202)),
            )
            .expect("insert trusted client 2");

        let conn2 = Connection::from_socket(client_sock2).expect("connect client 2");
        let mut queue2 = conn2.new_event_queue::<ShellProtocolTestClient>();
        let qh2 = queue2.handle();
        let mut client2 = ShellProtocolTestClient::default();
        let _registry2 = conn2.display().get_registry(&qh2, ());

        pump_shell_client(&mut display, &mut state, &conn2, &mut queue2, &mut client2);
        assert!(client2.manager.is_some());
        assert_eq!(
            client2.snapshots.len(),
            1,
            "reconnected shell must immediately receive a fresh state_snapshot"
        );
        assert_eq!(
            client2.theme_updates, 1,
            "reconnected shell must immediately receive theme_changed"
        );
        assert!(state.shell.is_connected());
    }

    #[test]
    fn untrusted_client_cannot_see_kylver_shell_manager_global() {
        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-shell-untrusted-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert untrusted client");

        let conn = Connection::from_socket(client_sock).expect("connect untrusted client");
        let mut queue = conn.new_event_queue::<ShellProtocolTestClient>();
        let qh = queue.handle();
        let mut client = ShellProtocolTestClient::default();
        let _registry = conn.display().get_registry(&qh, ());

        pump_shell_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.advertised_manager_version, None);
        assert!(client.manager.is_none());
    }

    #[test]
    fn spawn_trusted_shell_with_args_passes_extra_env_without_clobbering_wayland_socket() {
        if !Path::new("/bin/sh").exists() {
            return;
        }
        let dir = TempDir::new().expect("create tempdir");
        let out_file = dir.path().join("env.txt");
        let script = format!(
            "printf 'DESKTOP=%s\\nSOCK=%s\\nWL=%s\\n' \"$XDG_CURRENT_DESKTOP\" \"$KYLVER_SOCKET\" \"$WAYLAND_SOCKET\" > '{}'",
            out_file.display()
        );

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let extra_env = vec![
            ("XDG_CURRENT_DESKTOP".to_owned(), "kylver".to_owned()),
            (
                "KYLVER_SOCKET".to_owned(),
                "/run/user/1000/kylver-wayland-1.sock".to_owned(),
            ),
            ("WAYLAND_SOCKET".to_owned(), "999999".to_owned()),
        ];

        let (_client, mut child) = spawn_trusted_shell_with_args(
            &display.handle(),
            Some(Path::new("/bin/sh")),
            &["-c", &script],
            "wayland-env-test",
            &extra_env,
        )
        .expect("spawn trusted shell helper");

        let status = child.wait().expect("wait helper");
        assert!(status.success(), "helper script failed: {status}");

        let contents = fs::read_to_string(&out_file).expect("read dumped env");
        assert!(contents.contains("DESKTOP=kylver\n"), "got: {contents}");
        assert!(
            contents.contains("SOCK=/run/user/1000/kylver-wayland-1.sock\n"),
            "got: {contents}"
        );
        assert!(
            !contents.contains("WL=999999\n"),
            "extra_env must never overwrite pre-authenticated WAYLAND_SOCKET: {contents}"
        );
    }

    #[test]
    fn per_output_panels_receive_real_scale_independent_insets_translated_hits_and_close_on_remove()
    {
        use std::collections::HashMap;

        use kylver_core::{Action, OutputId, OutputInsets};
        use kylver_protocol::{
            ipc::OutputSummary,
            wayland::client::{
                kylver_shell_manager_v1::{
                    Edge as ClientEdge, PanelLayer as ClientLayer, PanelRole as ClientRole,
                },
                kylver_shell_panel_v1::{
                    Event as ClientPanelEvent, KylverShellPanelV1 as ClientPanel,
                },
            },
        };
        use wayland_client::protocol::{wl_compositor, wl_output, wl_surface};

        #[derive(Default)]
        struct MultiPanelClient {
            compositor: Option<wl_compositor::WlCompositor>,
            manager: Option<ClientManager>,
            outputs: Vec<(u32, wl_output::WlOutput)>,
            output_names: HashMap<u32, String>,
            panel_configures: HashMap<String, Vec<(u32, u32, u32, String)>>,
            closed_panels: Vec<String>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for MultiPanelClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        "kylver_shell_manager_v1" => {
                            state.manager = Some(registry.bind(name, version.min(3), qh, ()));
                        }
                        "wl_output" => {
                            let out: wl_output::WlOutput =
                                registry.bind(name, version.min(4), qh, name);
                            state.outputs.push((name, out));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for MultiPanelClient {
            fn event(
                _: &mut Self,
                _: &wl_compositor::WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_surface::WlSurface, ()> for MultiPanelClient {
            fn event(
                _: &mut Self,
                _: &wl_surface::WlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_output::WlOutput, u32> for MultiPanelClient {
            fn event(
                state: &mut Self,
                _: &wl_output::WlOutput,
                event: wl_output::Event,
                &global_name: &u32,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let wl_output::Event::Name { name } = event {
                    state.output_names.insert(global_name, name);
                }
            }
        }
        impl Dispatch<ClientManager, ()> for MultiPanelClient {
            fn event(
                _: &mut Self,
                _: &ClientManager,
                _: ClientManagerEvent,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ClientPanel, String> for MultiPanelClient {
            fn event(
                state: &mut Self,
                _: &ClientPanel,
                event: ClientPanelEvent,
                panel_key: &String,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    ClientPanelEvent::Configure {
                        width,
                        height,
                        scale_120,
                        output_name,
                    } => {
                        state
                            .panel_configures
                            .entry(panel_key.clone())
                            .or_default()
                            .push((width, height, scale_120, output_name));
                    }
                    ClientPanelEvent::Closed => {
                        state.closed_panels.push(panel_key.clone());
                    }
                    _ => {}
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-multi-panel-test".to_owned(),
            Size::new(1440, 900),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // Add second output at x=1440 with physical 1920x1080 @ 1.5x (scale_120=180) => 1280x720 logical.
        let out2_id = state.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 120_000,
            scale_120: 180,
            x: 1440,
            y: 0,
            ..OutputSummary::default()
        });
        assert_eq!(out2_id, OutputId(2));

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell");

        let conn = Connection::from_socket(client_sock).expect("connect shell");
        let mut queue = conn.new_event_queue::<MultiPanelClient>();
        let qh = queue.handle();
        let mut client = MultiPanelClient::default();
        let _registry = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<MultiPanelClient>,
                    client: &mut MultiPanelClient| {
            for _ in 0..5 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            client.outputs.len(),
            2,
            "client must see 2 wl_output globals"
        );

        let wl_out1 = client
            .outputs
            .iter()
            .find(|(id, _)| client.output_names.get(id).map(String::as_str) == Some("kylver-0"))
            .map(|(_, o)| o.clone())
            .expect("wl_output for kylver-0");
        let wl_out2 = client
            .outputs
            .iter()
            .find(|(id, _)| client.output_names.get(id).map(String::as_str) == Some("DP-2"))
            .map(|(_, o)| o.clone())
            .expect("wl_output for DP-2");

        let compositor = client.compositor.clone().expect("compositor");
        let manager = client.manager.clone().expect("shell manager");

        // 1. Create bar pinned to kylver-0 (top exclusive zone 32).
        let s_bar1 = compositor.create_surface(&qh, ());
        let p_bar1 = manager.create_panel(
            &s_bar1,
            Some(&wl_out1),
            ClientRole::Bar,
            ClientLayer::Bar,
            "bar:kylver-0".to_owned(),
            &qh,
            "bar:kylver-0".to_owned(),
        );
        p_bar1.set_geometry(0, 0, 1440, 32);
        p_bar1.set_exclusive_zone(ClientEdge::Top, 32);
        p_bar1.set_visible(1);

        // 2. Create dock pinned to DP-2 (bottom exclusive zone 48).
        let s_dock2 = compositor.create_surface(&qh, ());
        let p_dock2 = manager.create_panel(
            &s_dock2,
            Some(&wl_out2),
            ClientRole::Bar,
            ClientLayer::Bar,
            "dock:DP-2".to_owned(),
            &qh,
            "dock:DP-2".to_owned(),
        );
        p_dock2.set_geometry(0, 672, 1280, 48);
        p_dock2.set_exclusive_zone(ClientEdge::Bottom, 48);
        p_dock2.set_visible(1);

        // 3. Create unpinned launcher (`output = None`).
        let s_launcher = compositor.create_surface(&qh, ());
        let p_launcher = manager.create_panel(
            &s_launcher,
            None,
            ClientRole::Launcher,
            ClientLayer::Overlay,
            "launcher".to_owned(),
            &qh,
            "launcher".to_owned(),
        );
        p_launcher.set_geometry(100, 100, 400, 300);
        p_launcher.set_visible(0);

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        // Verify real scale_120 & logical size delivered to DP-2 panel (180 = 1.5x, NOT 120).
        assert_eq!(
            client
                .panel_configures
                .get("dock:DP-2")
                .and_then(|v| v.last()),
            Some(&(1280, 720, 180, "DP-2".to_owned()))
        );
        assert_eq!(
            client
                .panel_configures
                .get("bar:kylver-0")
                .and_then(|v| v.last()),
            Some(&(1440, 900, 120, "kylver-0".to_owned()))
        );

        // Verify independent per-output exclusive insets in CoreState.
        assert_eq!(
            state.core.output(OutputId(1)).expect("out1").insets,
            OutputInsets::new(32, 0, 0, 0)
        );
        assert_eq!(
            state.core.output(out2_id).expect("out2").insets,
            OutputInsets::new(0, 48, 0, 0)
        );

        // Verify panel hit-testing translates by DP-2 logical_rect origin (1440, 0).
        state.pointer_location = (1480.0, 690.0).into();
        let (_, origin) = state
            .shell_panel_under_pointer()
            .expect("pointer at global (1480, 690) must hit dock:DP-2");
        assert_eq!(origin, (1440.0, 672.0).into());

        // Focus DP-2 -> unpinned launcher re-anchors to DP-2 with scale_120=180.
        state.dispatch(Action::FocusOutput { id: out2_id });
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            client
                .panel_configures
                .get("launcher")
                .and_then(|v| v.last()),
            Some(&(1280, 720, 180, "DP-2".to_owned()))
        );

        // Remove DP-2 -> pinned dock:DP-2 receives `closed`, unpinned launcher re-anchors to kylver-0.
        assert!(state.remove_output(out2_id).is_some());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            client.closed_panels.contains(&"dock:DP-2".to_owned()),
            "pinned panel on removed output must receive closed event"
        );
        assert!(
            !client.closed_panels.contains(&"launcher".to_owned()),
            "unpinned panel must re-anchor rather than close"
        );
        assert_eq!(
            client
                .panel_configures
                .get("launcher")
                .and_then(|v| v.last()),
            Some(&(1440, 900, 120, "kylver-0".to_owned()))
        );
    }

    #[test]
    fn manager_v4_set_dpms_request_lock_and_version_gated_broadcasts() {
        use std::os::fd::AsFd;

        use kylver_core::SessionLockPhase;
        use kylver_protocol::wayland::client::kylver_shell_manager_v1::DpmsMode as ClientDpmsMode;
        use rustix::fs::{MemfdFlags, memfd_create};
        use wayland_client::protocol::{
            wl_buffer, wl_compositor, wl_output, wl_shm, wl_shm_pool, wl_surface,
        };
        use wayland_protocols::ext::session_lock::v1::client::{
            ext_session_lock_manager_v1::{self, ExtSessionLockManagerV1},
            ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
            ext_session_lock_v1::{self, ExtSessionLockV1},
        };

        struct VersionedShellClient {
            max_bind_version: u32,
            advertised_version: Option<u32>,
            manager: Option<ClientManager>,
            dpms_events: Vec<(String, bool)>,
            lock_events: Vec<(bool, bool)>,
        }

        impl VersionedShellClient {
            fn new(max_bind_version: u32) -> Self {
                Self {
                    max_bind_version,
                    advertised_version: None,
                    manager: None,
                    dpms_events: Vec::new(),
                    lock_events: Vec::new(),
                }
            }
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for VersionedShellClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                    && interface == "kylver_shell_manager_v1"
                {
                    state.advertised_version = Some(version);
                    state.manager = Some(registry.bind::<ClientManager, _, _>(
                        name,
                        version.min(state.max_bind_version),
                        qh,
                        (),
                    ));
                }
            }
        }

        impl Dispatch<ClientManager, ()> for VersionedShellClient {
            fn event(
                state: &mut Self,
                _: &ClientManager,
                event: ClientManagerEvent,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    ClientManagerEvent::DpmsChanged {
                        output_name,
                        powered,
                    } => {
                        state.dpms_events.push((output_name, powered != 0));
                    }
                    ClientManagerEvent::LockStateChanged { locked, secure } => {
                        state.lock_events.push((locked != 0, secure != 0));
                    }
                    _ => {}
                }
            }
        }

        #[derive(Default)]
        struct LockerClient {
            compositor: Option<wl_compositor::WlCompositor>,
            shm: Option<wl_shm::WlShm>,
            output: Option<wl_output::WlOutput>,
            lock_mgr: Option<ExtSessionLockManagerV1>,
            locked: bool,
            configured: Option<(u32, u32, u32)>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for LockerClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        "wl_shm" => {
                            state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                        }
                        "wl_output" => {
                            state.output = Some(registry.bind(name, version.min(4), qh, ()));
                        }
                        "ext_session_lock_manager_v1" => {
                            state.lock_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for LockerClient {
            fn event(
                _: &mut Self,
                _: &wl_compositor::WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_surface::WlSurface, ()> for LockerClient {
            fn event(
                _: &mut Self,
                _: &wl_surface::WlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_shm::WlShm, ()> for LockerClient {
            fn event(
                _: &mut Self,
                _: &wl_shm::WlShm,
                _: wl_shm::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_shm_pool::WlShmPool, ()> for LockerClient {
            fn event(
                _: &mut Self,
                _: &wl_shm_pool::WlShmPool,
                _: wl_shm_pool::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_buffer::WlBuffer, ()> for LockerClient {
            fn event(
                _: &mut Self,
                _: &wl_buffer::WlBuffer,
                _: wl_buffer::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_output::WlOutput, ()> for LockerClient {
            fn event(
                _: &mut Self,
                _: &wl_output::WlOutput,
                _: wl_output::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ExtSessionLockManagerV1, ()> for LockerClient {
            fn event(
                _: &mut Self,
                _: &ExtSessionLockManagerV1,
                _: ext_session_lock_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ExtSessionLockV1, ()> for LockerClient {
            fn event(
                state: &mut Self,
                _: &ExtSessionLockV1,
                event: ext_session_lock_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if matches!(event, ext_session_lock_v1::Event::Locked) {
                    state.locked = true;
                }
            }
        }
        impl Dispatch<ExtSessionLockSurfaceV1, ()> for LockerClient {
            fn event(
                state: &mut Self,
                surf: &ExtSessionLockSurfaceV1,
                event: ext_session_lock_surface_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ext_session_lock_surface_v1::Event::Configure {
                    serial,
                    width,
                    height,
                } = event
                {
                    surf.ack_configure(serial);
                    state.configured = Some((serial, width, height));
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-shell-v4-test".to_owned(),
            Size::new(640, 480),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (v3_srv, v3_cli) = UnixStream::pair().expect("v3 socket pair");
        let _v3_handle = display
            .handle()
            .insert_client(v3_srv, Arc::new(ClientState::trusted_shell()))
            .expect("insert v3 shell");
        let v3_conn = Connection::from_socket(v3_cli).expect("connect v3 shell");
        let mut v3_queue = v3_conn.new_event_queue::<VersionedShellClient>();
        let v3_qh = v3_queue.handle();
        let mut v3_client = VersionedShellClient::new(3);
        let _v3_reg = v3_conn.display().get_registry(&v3_qh, ());

        let (v4_srv, v4_cli) = UnixStream::pair().expect("v4 socket pair");
        let _v4_handle = display
            .handle()
            .insert_client(v4_srv, Arc::new(ClientState::trusted_shell()))
            .expect("insert v4 shell");
        let v4_conn = Connection::from_socket(v4_cli).expect("connect v4 shell");
        let mut v4_queue = v4_conn.new_event_queue::<VersionedShellClient>();
        let v4_qh = v4_queue.handle();
        let mut v4_client = VersionedShellClient::new(4);
        let _v4_reg = v4_conn.display().get_registry(&v4_qh, ());

        let pump_shells = |display: &mut Display<KylverState>,
                           state: &mut KylverState,
                           v3_conn: &Connection,
                           v3_queue: &mut wayland_client::EventQueue<VersionedShellClient>,
                           v3_client: &mut VersionedShellClient,
                           v4_conn: &Connection,
                           v4_queue: &mut wayland_client::EventQueue<VersionedShellClient>,
                           v4_client: &mut VersionedShellClient| {
            for _ in 0..4 {
                let _ = v3_conn.flush();
                let _ = v4_conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = v3_queue.prepare_read() {
                    let _ = guard.read();
                }
                v3_queue
                    .dispatch_pending(v3_client)
                    .expect("dispatch v3 client");
                if let Some(guard) = v4_queue.prepare_read() {
                    let _ = guard.read();
                }
                v4_queue
                    .dispatch_pending(v4_client)
                    .expect("dispatch v4 client");
            }
        };

        pump_shells(
            &mut display,
            &mut state,
            &v3_conn,
            &mut v3_queue,
            &mut v3_client,
            &v4_conn,
            &mut v4_queue,
            &mut v4_client,
        );

        assert_eq!(v3_client.advertised_version, Some(6));
        assert_eq!(v4_client.advertised_version, Some(6));
        let v4_mgr = v4_client.manager.clone().expect("v4 manager bound");

        // 1. v4 set_dpms(Off, "DP-1") -> dispatches Action::SetDpms(Off), emits dpms_changed ONLY to v4.
        assert!(state.core.is_dpms_on());
        v4_mgr.set_dpms(ClientDpmsMode::Off, "DP-1".to_owned());
        pump_shells(
            &mut display,
            &mut state,
            &v3_conn,
            &mut v3_queue,
            &mut v3_client,
            &v4_conn,
            &mut v4_queue,
            &mut v4_client,
        );
        assert!(!state.core.is_dpms_on());
        assert_eq!(
            state.take_pending_dpms_apply(),
            Some((false, Some("DP-1".to_owned())))
        );
        assert_eq!(v4_client.dpms_events, vec![("DP-1".to_owned(), false)]);
        assert!(
            v3_client.dpms_events.is_empty(),
            "v3 managers MUST NOT receive v4 dpms_changed events"
        );

        // 2. v4 set_dpms(Toggle, "") -> flips DPMS back on for all enabled outputs (`kylver-0`).
        v4_mgr.set_dpms(ClientDpmsMode::Toggle, String::new());
        pump_shells(
            &mut display,
            &mut state,
            &v3_conn,
            &mut v3_queue,
            &mut v3_client,
            &v4_conn,
            &mut v4_queue,
            &mut v4_client,
        );
        assert!(state.core.is_dpms_on());
        assert_eq!(state.take_pending_dpms_apply(), Some((true, None)));
        assert_eq!(
            v4_client.dpms_events,
            vec![("DP-1".to_owned(), false), ("kylver-0".to_owned(), true)]
        );
        assert!(v3_client.dpms_events.is_empty());

        // 3. v4 request_lock() -> enters Locking and broadcasts lock_state_changed(true, false) ONLY to v4.
        v4_mgr.request_lock();
        pump_shells(
            &mut display,
            &mut state,
            &v3_conn,
            &mut v3_queue,
            &mut v3_client,
            &v4_conn,
            &mut v4_queue,
            &mut v4_client,
        );
        assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);
        assert_eq!(v4_client.lock_events, vec![(true, false)]);
        assert!(
            v3_client.lock_events.is_empty(),
            "v3 managers MUST NOT receive v4 lock_state_changed events"
        );

        // 4. Locker locks and commits a valid shm lock surface -> broadcasts (true, true);
        //    unlock_and_destroy -> broadcasts (false, false).
        let (lock_srv, lock_cli) = UnixStream::pair().expect("locker socket pair");
        let _lock_handle = display
            .handle()
            .insert_client(lock_srv, Arc::new(ClientState::default()))
            .expect("insert locker");
        let lock_conn = Connection::from_socket(lock_cli).expect("connect locker");
        let mut lock_queue = lock_conn.new_event_queue::<LockerClient>();
        let lock_qh = lock_queue.handle();
        let mut locker = LockerClient::default();
        let _lock_reg = lock_conn.display().get_registry(&lock_qh, ());

        let pump_all = |display: &mut Display<KylverState>,
                        state: &mut KylverState,
                        v3_conn: &Connection,
                        v3_queue: &mut wayland_client::EventQueue<VersionedShellClient>,
                        v3_client: &mut VersionedShellClient,
                        v4_conn: &Connection,
                        v4_queue: &mut wayland_client::EventQueue<VersionedShellClient>,
                        v4_client: &mut VersionedShellClient,
                        lock_conn: &Connection,
                        lock_queue: &mut wayland_client::EventQueue<LockerClient>,
                        locker: &mut LockerClient| {
            for _ in 0..4 {
                let _ = lock_conn.flush();
                let _ = v3_conn.flush();
                let _ = v4_conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = lock_queue.prepare_read() {
                    let _ = guard.read();
                }
                lock_queue
                    .dispatch_pending(locker)
                    .expect("dispatch locker");
                if let Some(guard) = v3_queue.prepare_read() {
                    let _ = guard.read();
                }
                v3_queue.dispatch_pending(v3_client).expect("dispatch v3");
                if let Some(guard) = v4_queue.prepare_read() {
                    let _ = guard.read();
                }
                v4_queue.dispatch_pending(v4_client).expect("dispatch v4");
            }
        };

        pump_all(
            &mut display,
            &mut state,
            &v3_conn,
            &mut v3_queue,
            &mut v3_client,
            &v4_conn,
            &mut v4_queue,
            &mut v4_client,
            &lock_conn,
            &mut lock_queue,
            &mut locker,
        );

        let lock_mgr = locker.lock_mgr.clone().expect("lock manager");
        let compositor = locker.compositor.clone().expect("compositor");
        let shm = locker.shm.clone().expect("shm");
        let output = locker.output.clone().expect("output");

        let lock = lock_mgr.lock(&lock_qh, ());
        let lock_wl_surf = compositor.create_surface(&lock_qh, ());
        let _lock_surf = lock.get_lock_surface(&lock_wl_surf, &output, &lock_qh, ());
        pump_all(
            &mut display,
            &mut state,
            &v3_conn,
            &mut v3_queue,
            &mut v3_client,
            &v4_conn,
            &mut v4_queue,
            &mut v4_client,
            &lock_conn,
            &mut lock_queue,
            &mut locker,
        );
        assert!(!locker.locked);
        assert!(state.mark_all_outputs_locked_frame_presented());
        pump_all(
            &mut display,
            &mut state,
            &v3_conn,
            &mut v3_queue,
            &mut v3_client,
            &v4_conn,
            &mut v4_queue,
            &mut v4_client,
            &lock_conn,
            &mut lock_queue,
            &mut locker,
        );
        assert!(locker.locked);
        let (_, w, h) = locker.configured.expect("lock surface configure");

        let stride = (w * 4) as i32;
        let byte_len = (w * h * 4) as usize;
        let fd = memfd_create(c"kylver-lock-v4-test", MemfdFlags::CLOEXEC).expect("memfd");
        let file = std::fs::File::from(fd);
        file.set_len(byte_len as u64).expect("set_len");
        let pool = shm.create_pool(file.as_fd(), byte_len as i32, &lock_qh, ());
        let buf = pool.create_buffer(
            0,
            w as i32,
            h as i32,
            stride,
            wl_shm::Format::Argb8888,
            &lock_qh,
            (),
        );
        lock_wl_surf.attach(Some(&buf), 0, 0);
        lock_wl_surf.commit();
        pump_all(
            &mut display,
            &mut state,
            &v3_conn,
            &mut v3_queue,
            &mut v3_client,
            &v4_conn,
            &mut v4_queue,
            &mut v4_client,
            &lock_conn,
            &mut lock_queue,
            &mut locker,
        );

        assert!(state.is_session_lock_secure());
        assert_eq!(v4_client.lock_events, vec![(true, false), (true, true)]);
        assert!(v3_client.lock_events.is_empty());

        lock.unlock_and_destroy();
        pump_all(
            &mut display,
            &mut state,
            &v3_conn,
            &mut v3_queue,
            &mut v3_client,
            &v4_conn,
            &mut v4_queue,
            &mut v4_client,
            &lock_conn,
            &mut lock_queue,
            &mut locker,
        );
        assert!(!state.core.is_locked());
        assert_eq!(
            v4_client.lock_events,
            vec![(true, false), (true, true), (false, false)]
        );
        assert!(v3_client.lock_events.is_empty());

        // 5. Crash path: lock + commit -> drop locker connection -> poll_session_lock emits (true, false).
        let lock2 = lock_mgr.lock(&lock_qh, ());
        let lock2_surf_wl = compositor.create_surface(&lock_qh, ());
        let _lock2_surf = lock2.get_lock_surface(&lock2_surf_wl, &output, &lock_qh, ());
        pump_all(
            &mut display,
            &mut state,
            &v3_conn,
            &mut v3_queue,
            &mut v3_client,
            &v4_conn,
            &mut v4_queue,
            &mut v4_client,
            &lock_conn,
            &mut lock_queue,
            &mut locker,
        );
        assert!(state.mark_all_outputs_locked_frame_presented());
        lock2_surf_wl.attach(Some(&buf), 0, 0);
        lock2_surf_wl.commit();
        pump_all(
            &mut display,
            &mut state,
            &v3_conn,
            &mut v3_queue,
            &mut v3_client,
            &v4_conn,
            &mut v4_queue,
            &mut v4_client,
            &lock_conn,
            &mut lock_queue,
            &mut locker,
        );
        assert!(state.is_session_lock_secure());

        drop(lock_queue);
        drop(lock_conn);
        pump_shells(
            &mut display,
            &mut state,
            &v3_conn,
            &mut v3_queue,
            &mut v3_client,
            &v4_conn,
            &mut v4_queue,
            &mut v4_client,
        );
        let _ = state.poll_session_lock();
        pump_shells(
            &mut display,
            &mut state,
            &v3_conn,
            &mut v3_queue,
            &mut v3_client,
            &v4_conn,
            &mut v4_queue,
            &mut v4_client,
        );
        assert_eq!(
            state.core.session_lock_phase(),
            SessionLockPhase::LockedCrashed
        );
        assert_eq!(
            v4_client.lock_events,
            vec![
                (true, false),
                (true, true),
                (false, false),
                (true, false),
                (true, true),
                (true, false),
            ]
        );
        assert!(v3_client.lock_events.is_empty());
    }

    #[test]
    fn manager_v4_deduplicates_dpms_trims_output_name_and_delivers_initial_lock_state_on_bind() {
        use kylver_protocol::wayland::client::kylver_shell_manager_v1::DpmsMode as ClientDpmsMode;

        #[derive(Default)]
        struct V4Client {
            manager: Option<ClientManager>,
            dpms_events: Vec<(String, bool)>,
            lock_events: Vec<(bool, bool)>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for V4Client {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                    && interface == "kylver_shell_manager_v1"
                {
                    state.manager =
                        Some(registry.bind::<ClientManager, _, _>(name, version.min(4), qh, ()));
                }
            }
        }

        impl Dispatch<ClientManager, ()> for V4Client {
            fn event(
                state: &mut Self,
                _: &ClientManager,
                event: ClientManagerEvent,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    ClientManagerEvent::DpmsChanged {
                        output_name,
                        powered,
                    } => state.dpms_events.push((output_name, powered != 0)),
                    ClientManagerEvent::LockStateChanged { locked, secure } => {
                        state.lock_events.push((locked != 0, secure != 0));
                    }
                    _ => {}
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-shell-v4-dedup-test".to_owned(),
            Size::new(640, 480),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (srv, cli) = UnixStream::pair().expect("socket pair");
        let _handle = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell");
        let conn = Connection::from_socket(cli).expect("connect shell");
        let mut queue = conn.new_event_queue::<V4Client>();
        let qh = queue.handle();
        let mut client = V4Client::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<V4Client>,
                    client: &mut V4Client| {
            for _ in 0..4 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let mgr = client.manager.clone().expect("v4 manager");

        // Repeated identical SetDpms(Off) with whitespace-padded output_name must trim to "DP-1"
        // and emit only ONE dpms_changed event.
        mgr.set_dpms(ClientDpmsMode::Off, "  DP-1  ".to_owned());
        mgr.set_dpms(ClientDpmsMode::Off, "DP-1".to_owned());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.dpms_events, vec![("DP-1".to_owned(), false)]);

        // Repeated identical SetDpms(On) must also emit only ONE dpms_changed event.
        mgr.set_dpms(ClientDpmsMode::On, "DP-1".to_owned());
        mgr.set_dpms(ClientDpmsMode::On, "  DP-1\t".to_owned());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            client.dpms_events,
            vec![("DP-1".to_owned(), false), ("DP-1".to_owned(), true)]
        );

        // Lock the session, then bind a second v4 shell client -> must immediately receive initial
        // lock_state_changed(true, false) upon bind.
        state.dispatch(kylver_core::Action::LockSession);
        let (srv2, cli2) = UnixStream::pair().expect("socket pair 2");
        let _handle2 = display
            .handle()
            .insert_client(srv2, Arc::new(ClientState::trusted_shell()))
            .expect("insert second trusted shell");
        let conn2 = Connection::from_socket(cli2).expect("connect second shell");
        let mut queue2 = conn2.new_event_queue::<V4Client>();
        let qh2 = queue2.handle();
        let mut client2 = V4Client::default();
        let _reg2 = conn2.display().get_registry(&qh2, ());
        pump(&mut display, &mut state, &conn2, &mut queue2, &mut client2);

        assert_eq!(
            client2.lock_events,
            vec![(true, false)],
            "v4 manager binding while locked must immediately receive initial lock_state_changed"
        );
    }

    #[test]
    fn manager_v5_keyboard_layout_switching_and_snapshot_broadcast() {
        use kylver_protocol::ipc::CompositorSnapshot;
        use kylver_tokens::{InputConfig, InputConfigStore, KeyboardConfig};

        #[derive(Default)]
        struct V5ShellClient {
            advertised_version: Option<u32>,
            manager: Option<ClientManager>,
            snapshots: Vec<CompositorSnapshot>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for V5ShellClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                    && interface == "kylver_shell_manager_v1"
                {
                    state.advertised_version = Some(version);
                    state.manager =
                        Some(registry.bind::<ClientManager, _, _>(name, version.min(5), qh, ()));
                }
            }
        }

        impl Dispatch<ClientManager, ()> for V5ShellClient {
            fn event(
                state: &mut Self,
                _: &ClientManager,
                event: ClientManagerEvent,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    ClientManagerEvent::StateSnapshot { json_payload } => {
                        if let Ok(snap) = serde_json::from_str::<CompositorSnapshot>(&json_payload)
                        {
                            state.snapshots.push(snap);
                        }
                    }
                    ClientManagerEvent::StateSnapshotFd { memfd, byte_size } => {
                        if let Ok(json_payload) = super::read_shell_reply_memfd(memfd, byte_size)
                            && let Ok(snap) =
                                serde_json::from_str::<CompositorSnapshot>(&json_payload)
                        {
                            state.snapshots.push(snap);
                        }
                    }
                    _ => {}
                }
            }
        }

        let mut display = Display::<KylverState>::new().expect("create display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-v5-kbd-test".to_owned(),
            kylver_core::Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.headless_mode = true;
        state.set_input_store(InputConfigStore::in_memory(InputConfig {
            keyboard: KeyboardConfig {
                layout: "us,de,fr".to_owned(),
                ..KeyboardConfig::default()
            },
            ..InputConfig::default()
        }));

        let (srv, cli) = UnixStream::pair().expect("socket pair");
        let _handle = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell");
        let conn = Connection::from_socket(cli).expect("connect shell");
        let mut queue = conn.new_event_queue::<V5ShellClient>();
        let qh = queue.handle();
        let mut client = V5ShellClient::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<V5ShellClient>,
                    client: &mut V5ShellClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.advertised_version, Some(6));
        let mgr = client.manager.clone().expect("v5 manager bound");

        let initial = client.snapshots.last().expect("initial snapshot");
        assert_eq!(initial.input.keyboard.active_index, 0);
        assert_eq!(initial.input.keyboard.active_short_code, "US");
        assert_eq!(initial.input.keyboard.layouts.len(), 3);

        // 1. v5 switch_keyboard_layout(+1) cycles to index 1 ("DE").
        mgr.switch_keyboard_layout(1);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.xkb_runtime.active_layout_index(), 1);
        let after_next = client.snapshots.last().expect("snapshot after +1");
        assert_eq!(after_next.input.keyboard.active_index, 1);
        assert_eq!(after_next.input.keyboard.active_short_code, "DE");

        // 2. v5 set_keyboard_layout_index(2) activates index 2 ("FR").
        mgr.set_keyboard_layout_index(2);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.xkb_runtime.active_layout_index(), 2);
        let after_set = client.snapshots.last().expect("snapshot after set(2)");
        assert_eq!(after_set.input.keyboard.active_index, 2);
        assert_eq!(after_set.input.keyboard.active_short_code, "FR");

        // 3. v5 switch_keyboard_layout(-1) works even while session is locked.
        state.dispatch(kylver_core::Action::LockSession);
        assert!(state.core.is_locked());
        mgr.switch_keyboard_layout(-1);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.xkb_runtime.active_layout_index(), 1);
        let after_locked_prev = client.snapshots.last().expect("snapshot after locked -1");
        assert_eq!(after_locked_prev.input.keyboard.active_index, 1);
        assert_eq!(after_locked_prev.input.keyboard.active_short_code, "DE");
    }

    #[test]
    fn hardware_keys_lockscreen_allowlist_repeat_filtering_workspaces_and_keyboard_locks() {
        use kylver_core::{Action, WindowId};
        use kylver_luau::{KeybindOverrides, LockscreenKeybindPolicy};
        use kylver_protocol::ipc::CompositorSnapshot;
        use smithay::backend::input::{KeyState, Keycode};

        #[derive(Default)]
        struct HardwareShellClient {
            manager: Option<ClientManager>,
            shell_commands: Vec<(u32, String, String, String)>,
            bar_commands: Vec<String>,
            snapshots: Vec<CompositorSnapshot>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for HardwareShellClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                    && interface == "kylver_shell_manager_v1"
                {
                    state.manager =
                        Some(registry.bind::<ClientManager, _, _>(name, version.min(5), qh, ()));
                }
            }
        }

        impl Dispatch<ClientManager, ()> for HardwareShellClient {
            fn event(
                state: &mut Self,
                _: &ClientManager,
                event: ClientManagerEvent,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    ClientManagerEvent::ShellCommand {
                        seq,
                        target,
                        action,
                        args_json,
                    } => {
                        state.shell_commands.push((seq, target, action, args_json));
                    }
                    ClientManagerEvent::BarCommand { action } => {
                        state.bar_commands.push(action);
                    }
                    ClientManagerEvent::StateSnapshot { json_payload } => {
                        if let Ok(snap) = serde_json::from_str::<CompositorSnapshot>(&json_payload)
                        {
                            state.snapshots.push(snap);
                        }
                    }
                    ClientManagerEvent::StateSnapshotFd { memfd, byte_size } => {
                        if let Ok(json_payload) = super::read_shell_reply_memfd(memfd, byte_size)
                            && let Ok(snap) =
                                serde_json::from_str::<CompositorSnapshot>(&json_payload)
                        {
                            state.snapshots.push(snap);
                        }
                    }
                    _ => {}
                }
            }
        }

        let workflows_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
        let mut display = Display::<KylverState>::new().expect("create display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-hw-keys-test".to_owned(),
            kylver_core::Size::new(1280, 720),
            false,
            None,
            Some(&workflows_root),
            None,
        )
        .expect("init KylverState");
        state.headless_mode = true;

        let (srv, cli) = UnixStream::pair().expect("socket pair");
        let _handle = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell");
        let conn = Connection::from_socket(cli).expect("connect shell");
        let mut queue = conn.new_event_queue::<HardwareShellClient>();
        let qh = queue.handle();
        let mut client = HardwareShellClient::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<HardwareShellClient>,
                    client: &mut HardwareShellClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(client.manager.is_some(), "shell manager must bind");

        // Linux evdev + 8 = XKB keycodes:
        // Super_L = 125+8=133, Shift_L = 42+8=50, Return = 28+8=36, V = 47+8=55,
        // '6'..'9' = 7..=10 + 8 = 15..=18,
        // XF86AudioMute = 113+8=121, XF86AudioRaiseVolume = 115+8=123,
        // XF86MonBrightnessUp = 225+8=233, CapsLock = 58+8=66, NumLock = 69+8=77.
        const KEY_SUPER_L: u32 = 125 + 8;
        const KEY_SHIFT_L: u32 = 42 + 8;
        const KEY_RETURN: u32 = 28 + 8;
        const KEY_V: u32 = 47 + 8;
        const KEY_B: u32 = 48 + 8;
        const KEY_P: u32 = 25 + 8;
        const KEY_1: u32 = 2 + 8;
        const KEY_6: u32 = 7 + 8;
        const KEY_9: u32 = 10 + 8;
        const KEY_MUTE: u32 = 113 + 8;
        const KEY_VOL_UP: u32 = 115 + 8;
        const KEY_BRIGHT_UP: u32 = 225 + 8;
        const KEY_CAPSLOCK: u32 = 58 + 8;
        const KEY_NUMLOCK: u32 = 69 + 8;

        // 1. Mod+6..9 and Mod+Shift+9 work via handle_key_event on bundled workflows/keybinds.
        let win_id = WindowId(42);
        state.dispatch(Action::WindowAdded { id: win_id });
        assert_eq!(state.core.active_workspace(), 1);
        state.handle_key_event(Keycode::new(KEY_SUPER_L), KeyState::Pressed, 10);
        state.handle_key_event(Keycode::new(KEY_6), KeyState::Pressed, 11);
        state.handle_key_event(Keycode::new(KEY_6), KeyState::Released, 12);
        assert_eq!(state.core.active_workspace(), 6);
        state.handle_key_event(Keycode::new(KEY_1), KeyState::Pressed, 13);
        state.handle_key_event(Keycode::new(KEY_1), KeyState::Released, 14);
        assert_eq!(state.core.active_workspace(), 1);
        state.handle_key_event(Keycode::new(KEY_SHIFT_L), KeyState::Pressed, 15);
        state.handle_key_event(Keycode::new(KEY_9), KeyState::Pressed, 16);
        state.handle_key_event(Keycode::new(KEY_9), KeyState::Released, 17);
        state.handle_key_event(Keycode::new(KEY_SHIFT_L), KeyState::Released, 18);
        state.handle_key_event(Keycode::new(KEY_SUPER_L), KeyState::Released, 19);
        assert_eq!(state.core.workspace_window_order(9), vec![win_id]);

        // 2. Hardware XF86 keys + Mod+Shift+B/P/V emit shell_command(seq=0) / bar_command with ZERO process spawns.
        client.shell_commands.clear();
        client.bar_commands.clear();
        state.spawned_commands.clear();

        // Press XF86AudioRaiseVolume + repeat while held (both must fire).
        state.handle_key_event(Keycode::new(KEY_VOL_UP), KeyState::Pressed, 20);
        state.handle_key_event(Keycode::new(KEY_VOL_UP), KeyState::Pressed, 21);
        state.handle_key_event(Keycode::new(KEY_VOL_UP), KeyState::Released, 22);

        // Press XF86AudioMute + repeat while held (only initial press fires).
        state.handle_key_event(Keycode::new(KEY_MUTE), KeyState::Pressed, 23);
        state.handle_key_event(Keycode::new(KEY_MUTE), KeyState::Pressed, 24);
        state.handle_key_event(Keycode::new(KEY_MUTE), KeyState::Released, 25);

        // Press XF86MonBrightnessUp.
        state.handle_key_event(Keycode::new(KEY_BRIGHT_UP), KeyState::Pressed, 26);
        state.handle_key_event(Keycode::new(KEY_BRIGHT_UP), KeyState::Released, 27);

        // Press Mod+Shift+B (bar toggle) and Mod+Shift+P (power menu).
        state.handle_key_event(Keycode::new(KEY_SUPER_L), KeyState::Pressed, 28);
        state.handle_key_event(Keycode::new(KEY_SHIFT_L), KeyState::Pressed, 29);
        state.handle_key_event(Keycode::new(KEY_B), KeyState::Pressed, 30);
        state.handle_key_event(Keycode::new(KEY_B), KeyState::Released, 31);
        state.handle_key_event(Keycode::new(KEY_P), KeyState::Pressed, 32);
        state.handle_key_event(Keycode::new(KEY_P), KeyState::Released, 33);
        state.handle_key_event(Keycode::new(KEY_SHIFT_L), KeyState::Released, 34);
        state.handle_key_event(Keycode::new(KEY_SUPER_L), KeyState::Released, 35);

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            state.spawned_commands.is_empty(),
            "hardware & shell keys must NEVER spawn OS processes: {:?}",
            state.spawned_commands
        );
        assert_eq!(client.bar_commands, vec!["toggle".to_owned()]);
        assert_eq!(
            client.shell_commands,
            vec![
                (
                    0,
                    "audio".to_owned(),
                    "volume-step".to_owned(),
                    "[5]".to_owned()
                ),
                (
                    0,
                    "audio".to_owned(),
                    "volume-step".to_owned(),
                    "[5]".to_owned()
                ),
                (
                    0,
                    "audio".to_owned(),
                    "toggle-mute".to_owned(),
                    "[]".to_owned()
                ),
                (
                    0,
                    "brightness".to_owned(),
                    "display-step".to_owned(),
                    "[5]".to_owned()
                ),
                (
                    0,
                    "luau-modal".to_owned(),
                    "open".to_owned(),
                    r#"["menu.power",{}]"#.to_owned()
                ),
            ]
        );

        // 3. Caps Lock & Num Lock toggles update CompositorSnapshot.keyboard_locks and push snapshots.
        assert!(!state.keyboard_locks.caps_lock && !state.keyboard_locks.num_lock);
        state.handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Pressed, 40);
        state.handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Released, 41);
        state.handle_key_event(Keycode::new(KEY_NUMLOCK), KeyState::Pressed, 42);
        state.handle_key_event(Keycode::new(KEY_NUMLOCK), KeyState::Released, 43);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(state.keyboard_locks.caps_lock);
        assert!(state.keyboard_locks.num_lock);
        let latest_snap = client.snapshots.last().expect("snapshot after lock keys");
        assert!(latest_snap.keyboard_locks.caps_lock);
        assert!(latest_snap.keyboard_locks.num_lock);

        // 4. Locked session: XF86AudioMute passes when enabled, blocked when allow_audio_keys = false,
        //    while Mod+Return and Mod+Shift+V are strictly blocked.
        state.dispatch(Action::LockSession);
        assert!(state.is_session_locked());
        client.shell_commands.clear();
        state.spawned_commands.clear();

        // Allowed audio mute while locked.
        state.handle_key_event(Keycode::new(KEY_MUTE), KeyState::Pressed, 50);
        state.handle_key_event(Keycode::new(KEY_MUTE), KeyState::Released, 51);

        // Blocked Mod+Return and Mod+Shift+V while locked.
        state.handle_key_event(Keycode::new(KEY_SUPER_L), KeyState::Pressed, 52);
        state.handle_key_event(Keycode::new(KEY_RETURN), KeyState::Pressed, 53);
        state.handle_key_event(Keycode::new(KEY_RETURN), KeyState::Released, 54);
        state.handle_key_event(Keycode::new(KEY_SHIFT_L), KeyState::Pressed, 55);
        state.handle_key_event(Keycode::new(KEY_V), KeyState::Pressed, 56);
        state.handle_key_event(Keycode::new(KEY_V), KeyState::Released, 57);
        state.handle_key_event(Keycode::new(KEY_SHIFT_L), KeyState::Released, 58);
        state.handle_key_event(Keycode::new(KEY_SUPER_L), KeyState::Released, 59);

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            state.spawned_commands.is_empty(),
            "Mod+Return must be blocked while locked"
        );
        assert_eq!(
            client.shell_commands,
            vec![(
                0,
                "audio".to_owned(),
                "toggle-mute".to_owned(),
                "[]".to_owned()
            )],
            "only allowlisted XF86AudioMute should dispatch while locked"
        );

        // Disable allow_audio_keys in workflow overrides -> XF86AudioMute must now be blocked too!
        client.shell_commands.clear();
        state.workflow_registry.set_overrides(KeybindOverrides {
            lockscreen: LockscreenKeybindPolicy {
                allow_audio_keys: false,
                allow_media_keys: true,
                allow_brightness_keys: true,
            },
            ..KeybindOverrides::default()
        });
        state.handle_key_event(Keycode::new(KEY_MUTE), KeyState::Pressed, 60);
        state.handle_key_event(Keycode::new(KEY_MUTE), KeyState::Released, 61);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            client.shell_commands.is_empty(),
            "XF86AudioMute must be blocked while locked when allow_audio_keys = false"
        );
    }

    #[test]
    fn compositor_key_repeat_timer_repeats_held_volume_stops_on_release_or_lock_policy_and_ignores_seq_zero_replies()
     {
        use kylver_core::Action;
        use kylver_luau::{KeybindOverrides, LockscreenKeybindPolicy};
        use kylver_tokens::{InputConfig, InputConfigStore, KeyboardConfig};
        use smithay::backend::input::{KeyState, Keycode};
        use std::time::{Duration, Instant};

        #[derive(Default)]
        struct RepeatShellClient {
            manager: Option<ClientManager>,
            shell_commands: Vec<(u32, String, String, String)>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for RepeatShellClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                    && interface == "kylver_shell_manager_v1"
                {
                    state.manager =
                        Some(registry.bind::<ClientManager, _, _>(name, version.min(5), qh, ()));
                }
            }
        }

        impl Dispatch<ClientManager, ()> for RepeatShellClient {
            fn event(
                state: &mut Self,
                _: &ClientManager,
                event: ClientManagerEvent,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ClientManagerEvent::ShellCommand {
                    seq,
                    target,
                    action,
                    args_json,
                } = event
                {
                    state.shell_commands.push((seq, target, action, args_json));
                }
            }
        }

        let workflows_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
        let mut display = Display::<KylverState>::new().expect("create display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-key-repeat-timer-test".to_owned(),
            kylver_core::Size::new(1280, 720),
            false,
            None,
            Some(&workflows_root),
            None,
        )
        .expect("init KylverState");
        state.headless_mode = true;
        // Configure deterministic repeat_delay = 250ms, repeat_rate = 20 Hz (50ms interval).
        state.set_input_store(InputConfigStore::in_memory(InputConfig {
            keyboard: KeyboardConfig {
                repeat_delay: 250,
                repeat_rate: 20,
                ..KeyboardConfig::default()
            },
            ..InputConfig::default()
        }));

        let (srv, cli) = UnixStream::pair().expect("socket pair");
        let _handle = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell");
        let conn = Connection::from_socket(cli).expect("connect shell");
        let mut queue = conn.new_event_queue::<RepeatShellClient>();
        let qh = queue.handle();
        let mut client = RepeatShellClient::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<RepeatShellClient>,
                    client: &mut RepeatShellClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let mgr = client.manager.clone().expect("shell manager bound");

        // Non-blocking hardening check: unsolicited `shell_reply(seq=0, ...)` must be dropped
        // instead of accumulating in `completed_replies`.
        mgr.shell_reply(0, 1, "{}".to_owned());
        mgr.shell_reply(7, 1, r#"{"ok":true}"#.to_owned());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let replies = state.shell.take_shell_replies();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].seq, 7);

        const KEY_MUTE: u32 = 113 + 8;
        const KEY_VOL_UP: u32 = 115 + 8;
        let t0 = Instant::now();

        // 1. Holding discrete XF86AudioMute must NEVER arm the repeat timer.
        state.handle_key_event_at(Keycode::new(KEY_MUTE), KeyState::Pressed, 10, t0);
        assert_eq!(state.next_key_repeat_deadline(t0), None);
        assert!(!state.poll_key_repeat(t0 + Duration::from_secs(1)));
        state.handle_key_event_at(
            Keycode::new(KEY_MUTE),
            KeyState::Released,
            11,
            t0 + Duration::from_millis(20),
        );
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            client.shell_commands,
            vec![(
                0,
                "audio".to_owned(),
                "toggle-mute".to_owned(),
                "[]".to_owned()
            )],
            "discrete XF86AudioMute must fire exactly once with zero repeat ticks"
        );
        client.shell_commands.clear();

        // 2. Holding XF86AudioRaiseVolume arms timer at repeat_delay (250ms) and fires at 20 Hz (50ms).
        let t1 = t0 + Duration::from_millis(50);
        state.handle_key_event_at(Keycode::new(KEY_VOL_UP), KeyState::Pressed, 20, t1);
        assert_eq!(
            state.next_key_repeat_deadline(t1),
            Some(Duration::from_millis(250))
        );
        // Before repeat_delay elapses: no repeat tick.
        assert!(!state.poll_key_repeat(t1 + Duration::from_millis(249)));
        // At +250ms: first repeat tick fires, next scheduled in 50ms.
        assert!(state.poll_key_repeat(t1 + Duration::from_millis(250)));
        assert_eq!(
            state.next_key_repeat_deadline(t1 + Duration::from_millis(250)),
            Some(Duration::from_millis(50))
        );
        // At +350ms (+100ms later): two more ticks fire (at +300ms and +350ms).
        assert!(state.poll_key_repeat(t1 + Duration::from_millis(350)));
        // Releasing the key disarms the repeat timer immediately.
        state.handle_key_event_at(
            Keycode::new(KEY_VOL_UP),
            KeyState::Released,
            21,
            t1 + Duration::from_millis(360),
        );
        assert_eq!(
            state.next_key_repeat_deadline(t1 + Duration::from_millis(360)),
            None
        );
        assert!(!state.poll_key_repeat(t1 + Duration::from_millis(500)));

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        // 1 initial press + 3 repeat ticks = 4 volume-step commands.
        assert_eq!(client.shell_commands.len(), 4);
        assert!(client.shell_commands.iter().all(|(seq, tgt, act, args)| {
            *seq == 0 && tgt == "audio" && act == "volume-step" && args == "[5]"
        }));

        // 3. Held volume key while locked stops repeating immediately if `allow_audio_keys = false`.
        client.shell_commands.clear();
        state.dispatch(Action::LockSession);
        assert!(state.is_session_locked());
        let t2 = t1 + Duration::from_millis(600);
        state.handle_key_event_at(Keycode::new(KEY_VOL_UP), KeyState::Pressed, 30, t2);
        assert!(state.next_key_repeat_deadline(t2).is_some());
        // One repeat tick succeeds while allow_audio_keys == true.
        assert!(state.poll_key_repeat(t2 + Duration::from_millis(250)));

        // Disable allow_audio_keys -> next repeat poll must disarm and emit nothing.
        state.workflow_registry.set_overrides(KeybindOverrides {
            lockscreen: LockscreenKeybindPolicy {
                allow_audio_keys: false,
                allow_media_keys: true,
                allow_brightness_keys: true,
            },
            ..KeybindOverrides::default()
        });
        assert!(!state.poll_key_repeat(t2 + Duration::from_millis(300)));
        assert_eq!(
            state.next_key_repeat_deadline(t2 + Duration::from_millis(300)),
            None
        );
        state.handle_key_event_at(
            Keycode::new(KEY_VOL_UP),
            KeyState::Released,
            31,
            t2 + Duration::from_millis(310),
        );
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            client.shell_commands.len(),
            2,
            "expected initial locked press + 1 repeat before policy disabled audio keys"
        );
    }

    #[test]
    fn sync_app_catalog_fd_drives_empty_desktop_ghost_launch_and_disconnected_fallback() {
        use std::fs::File;
        use std::io::Write as _;
        use std::os::fd::AsFd as _;

        use kylver_core::{Action, CloseOverviewMode, OverviewItemId};
        use kylver_protocol::ipc::AppCatalogWireEntry;
        use rustix::fs::{MemfdFlags, memfd_create};
        use wayland_client::Proxy;

        #[derive(Default)]
        struct GhostShellClient {
            manager: Option<ClientManager>,
            launched_apps: Vec<(String, u32)>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for GhostShellClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                    && interface == "kylver_shell_manager_v1"
                {
                    state.manager =
                        Some(registry.bind::<ClientManager, _, _>(name, version.min(6), qh, ()));
                }
            }
        }

        impl Dispatch<ClientManager, ()> for GhostShellClient {
            fn event(
                state: &mut Self,
                _: &ClientManager,
                event: ClientManagerEvent,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ClientManagerEvent::LaunchDesktopApp {
                    desktop_id,
                    target_workspace,
                } = event
                {
                    state.launched_apps.push((desktop_id, target_workspace));
                }
            }
        }

        let mut display = Display::<KylverState>::new().expect("create display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-ghost-launch-test".to_owned(),
            kylver_core::Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("create state");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell");
        let conn = Connection::from_socket(client_sock).expect("client connection");
        let mut queue = conn.new_event_queue::<GhostShellClient>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = GhostShellClient::default();

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<GhostShellClient>,
                    client: &mut GhostShellClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let manager = client.manager.clone().expect("bound v6 manager");
        assert!(manager.version() >= 6);

        // 1. Push app catalog over sync_app_catalog_fd (v6).
        let catalog = vec![
            AppCatalogWireEntry {
                desktop_id: "org.gimp.GIMP".to_owned(),
                name: "GIMP".to_owned(),
                generic_name: "Image Editor".to_owned(),
                app_id: "gimp".to_owned(),
                keywords: vec!["photo".to_owned(), "draw".to_owned()],
                exec_basename: "gimp".to_owned(),
                icon_name: "gimp".to_owned(),
                icon_path: Some("/usr/share/icons/gimp.png".to_owned()),
                pinned: true,
                recent_rank: 3,
                exec_argv: vec!["/bin/true".to_owned(), "--gimp-fallback".to_owned()],
                terminal: false,
            },
            AppCatalogWireEntry {
                desktop_id: "org.mozilla.firefox".to_owned(),
                name: "Firefox".to_owned(),
                generic_name: "Web Browser".to_owned(),
                app_id: "firefox".to_owned(),
                keywords: vec!["web".to_owned()],
                exec_basename: "firefox".to_owned(),
                icon_name: "firefox".to_owned(),
                icon_path: None,
                pinned: false,
                recent_rank: 1,
                exec_argv: vec!["/bin/true".to_owned(), "--firefox-fallback".to_owned()],
                terminal: false,
            },
            AppCatalogWireEntry {
                desktop_id: "htop".to_owned(),
                name: "htop".to_owned(),
                generic_name: "Process Viewer".to_owned(),
                app_id: "htop".to_owned(),
                keywords: vec!["monitor".to_owned()],
                exec_basename: "htop".to_owned(),
                icon_name: "htop".to_owned(),
                icon_path: None,
                pinned: false,
                recent_rank: 0,
                exec_argv: vec!["/bin/true".to_owned(), "--htop".to_owned()],
                terminal: true,
            },
        ];
        let payload = serde_json::to_vec(&catalog).expect("serialize catalog");
        let owned_fd = memfd_create(c"test-catalog", MemfdFlags::CLOEXEC).expect("memfd");
        let mut mem_file = File::from(owned_fd);
        mem_file.write_all(&payload).expect("write catalog memfd");
        manager.sync_app_catalog_fd(mem_file.as_fd(), payload.len() as u32);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert_eq!(state.core.app_catalog().len(), 3);
        assert_eq!(
            state
                .ghost_app_meta("org.gimp.GIMP")
                .expect("cached gimp meta")
                .exec_argv,
            vec!["/bin/true", "--gimp-fallback"]
        );
        assert!(
            state
                .ghost_app_meta("htop")
                .expect("cached htop meta")
                .terminal
        );

        // 2. Switch to workspace 3 on empty desktop (0 windows), open Mod+O, type "gimp",
        //    verify ghost card is auto-selected, and press Enter -> launch_desktop_app(ws=3)!
        state.dispatch(Action::SwitchWorkspace(3));
        assert_eq!(state.core.active_workspace(), 3);
        state.dispatch(Action::OpenOverview);
        assert!(state.core.is_overview_active());
        state.dispatch(Action::OverviewSetFilter("gimp".to_owned()));
        assert_eq!(
            state.core.overview().selected_item,
            Some(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))
        );
        state.dispatch(Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        });
        assert!(!state.core.is_overview_active());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert_eq!(
            client.launched_apps,
            vec![("org.gimp.GIMP".to_owned(), 3)],
            "Confirm on selected ghost card must send launch_desktop_app targeting origin_workspace"
        );

        // 2b. Workspace affinity: user switches to WS 1 before GIMP finishes starting up;
        //     when GIMP maps and reports app_id="gimp", it routes to WS 3 automatically!
        state.dispatch(Action::SwitchWorkspace(1));
        assert_eq!(state.core.active_workspace(), 1);
        let slow_win = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: slow_win });
        assert_eq!(state.core.window(slow_win).expect("slow_win").workspace, 1);
        state.dispatch(Action::WindowMetadataChanged {
            id: slow_win,
            app_id: "gimp".to_owned(),
            title: "GNU Image Manipulation Program".to_owned(),
        });
        assert_eq!(
            state.core.window(slow_win).expect("slow_win").workspace,
            3,
            "slow-starting ghost app must route to the launch target workspace (WS 3)"
        );

        // 3. Reject oversized (> 2 MiB) and malformed sync_app_catalog_fd payloads without
        //    clobbering the valid synced catalog.
        let bad_fd = memfd_create(c"test-bad-catalog", MemfdFlags::CLOEXEC).expect("bad memfd");
        let mut bad_file = File::from(bad_fd);
        bad_file.write_all(b"not-valid-json").expect("write bad");
        manager.sync_app_catalog_fd(bad_file.as_fd(), 14);
        let huge_fd = memfd_create(c"test-huge-catalog", MemfdFlags::CLOEXEC).expect("huge memfd");
        manager.sync_app_catalog_fd(huge_fd.as_fd(), (super::MAX_APP_CATALOG_BYTES as u32) + 1);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            state.core.app_catalog().len(),
            3,
            "malformed/oversized catalog payloads must not overwrite existing catalog"
        );

        // 4. Disconnect kylver-shell -> ghost card Enter falls back to spawning cached exec_argv,
        //    and Terminal=true entries wrap exec_argv with `terminal_cmd -e <argv...>`!
        manager.destroy();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(!state.shell.is_connected());

        state.spawned_commands.clear();
        state.dispatch(Action::OpenOverview);
        state.dispatch(Action::OverviewSetFilter("firefox".to_owned()));
        state.dispatch(Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        });
        assert_eq!(
            state.spawned_commands,
            vec![(
                "/bin/true".to_owned(),
                vec!["--firefox-fallback".to_owned()]
            )],
            "when kylver-shell is disconnected, ghost launch must fall back to cached exec_argv"
        );

        state.terminal_cmd = "alacritty".to_owned();
        state.spawned_commands.clear();
        state.dispatch(Action::OpenOverview);
        state.dispatch(Action::OverviewSetFilter("htop".to_owned()));
        state.dispatch(Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        });
        assert_eq!(
            state.spawned_commands,
            vec![(
                "alacritty".to_owned(),
                vec!["-e".to_owned(), "/bin/true".to_owned(), "--htop".to_owned()]
            )],
            "Terminal=true disconnected fallback must wrap exec_argv with configured terminal `-e`"
        );
    }

    #[test]
    fn superseded_atlas_commits_are_bounded_without_ring_and_defer_frame_done_until_consumed_or_evicted()
     {
        use kylver_protocol::{
            shm_ring::{RING_SLOTS, RingLayout, ShmRingWriter},
            wayland::client::{
                kylver_shell_manager_v1::{
                    Event as ClientManagerEvent, KylverShellManagerV1 as ClientManager,
                    PanelLayer as ClientLayer, PanelRole as ClientRole,
                },
                kylver_shell_panel_v1::{
                    Event as ClientPanelEvent, KylverShellPanelV1 as ClientPanel,
                },
            },
        };
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{wl_compositor, wl_registry, wl_surface},
        };

        #[derive(Default)]
        struct PanelCommitClient {
            compositor: Option<wl_compositor::WlCompositor>,
            manager: Option<ClientManager>,
            frame_dones: Vec<(u32, u32)>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for PanelCommitClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        "kylver_shell_manager_v1" => {
                            state.manager = Some(registry.bind(name, version.min(3), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for PanelCommitClient {
            fn event(
                _: &mut Self,
                _: &wl_compositor::WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_surface::WlSurface, ()> for PanelCommitClient {
            fn event(
                _: &mut Self,
                _: &wl_surface::WlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ClientManager, ()> for PanelCommitClient {
            fn event(
                _: &mut Self,
                _: &ClientManager,
                _: ClientManagerEvent,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ClientPanel, ()> for PanelCommitClient {
            fn event(
                state: &mut Self,
                _: &ClientPanel,
                event: ClientPanelEvent,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ClientPanelEvent::FrameDone {
                    slot_idx,
                    frame_seq,
                } = event
                {
                    state.frame_dones.push((slot_idx, frame_seq));
                }
            }
        }

        fn pump(
            display: &mut Display<KylverState>,
            state: &mut KylverState,
            conn: &Connection,
            queue: &mut wayland_client::EventQueue<PanelCommitClient>,
            client: &mut PanelCommitClient,
        ) {
            for _ in 0..8 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("server dispatch");
                display.flush_clients().expect("server flush");
                let _ = queue.dispatch_pending(client);
                if let Some(guard) = conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = queue.dispatch_pending(client);
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-superseded-bounds-test".to_owned(),
            Size::new(1280, 720),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell");

        let conn = Connection::from_socket(client_sock).expect("connect shell");
        let mut queue = conn.new_event_queue::<PanelCommitClient>();
        let qh = queue.handle();
        let mut client = PanelCommitClient::default();
        let _registry = conn.display().get_registry(&qh, ());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let manager = client.manager.clone().expect("kylver_shell_manager_v1");
        let surface = compositor.create_surface(&qh, ());
        let panel = manager.create_panel(
            &surface,
            None,
            ClientRole::Bar,
            ClientLayer::Top,
            "bar:bounds-test".to_owned(),
            &qh,
            (),
        );
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        // 1. Without an attached ring (`ring_layout == None`), bursting commits with arbitrary
        //    distinct `slot_idx` values MUST NOT grow `superseded_atlas_commits` at all and must
        //    acknowledge each superseded commit immediately.
        for (i, slot_idx) in [0_u32, 1, 2, 7, 42, u32::MAX].into_iter().enumerate() {
            let seq = (i + 1) as u32;
            panel.commit_frame(slot_idx, seq, 0, 0, 32, 2048, 128, 0, 255, 0);
        }
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let rec = state.shell.panels().next().expect("panel record");
        assert!(
            rec.superseded_atlas_commits.is_empty(),
            "superseded_atlas_commits must remain empty when ring_layout is None, got {:?}",
            rec.superseded_atlas_commits
        );
        assert_eq!(rec.pending_commit.map(|c| c.frame_seq), Some(6));
        assert_eq!(
            client.frame_dones,
            vec![(0, 1), (1, 2), (2, 3), (7, 4), (42, 5)]
        );
        client.frame_dones.clear();

        // 2. Attach a valid ring -> flush stale pending commit first via ack_headless_shell_frames.
        state.ack_headless_shell_frames();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.frame_dones, vec![(u32::MAX, 6)]);
        client.frame_dones.clear();

        let layout = RingLayout::new(64, 2048, 128).expect("ring layout");
        let writer = ShmRingWriter::create("shell-bounds-test", layout).expect("writer");
        panel.attach_ring(writer.as_fd(), writer.byte_size_u32());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        // 3. Burst Commit 10 (slot 0, dirty 0..32) + Commit 11 (slot 1, dirty 0..0):
        //    Commit 10 must be retained (capped at RING_SLOTS - 1) and MUST NOT receive premature
        //    `frame_done` while unread!
        panel.commit_frame(0, 10, 0, 0, 32, 2048, 128, 0, 255, 0);
        panel.commit_frame(1, 11, 0, 0, 0, 2048, 128, 0, 255, 0);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let rec = state.shell.panels().next().expect("panel record");
        assert_eq!(rec.superseded_atlas_commits.len(), 1);
        assert!(rec.superseded_atlas_commits.len() <= RING_SLOTS.saturating_sub(1));
        assert_eq!(rec.superseded_atlas_commits[0].frame_seq, 10);
        assert_eq!(rec.pending_commit.map(|c| c.frame_seq), Some(11));
        assert!(
            client.frame_dones.is_empty(),
            "retained superseded commit must not emit premature frame_done: {:?}",
            client.frame_dones
        );

        // 4. Overwriting slot 0 with Commit 12 (slot 0, dirty 32..48) must evict Commit 10 and
        //    immediately acknowledge both evicted Commit 10 and non-dirty Commit 11 in order.
        panel.commit_frame(0, 12, 0, 32, 48, 2048, 128, 0, 255, 0);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let rec = state.shell.panels().next().expect("panel record");
        assert!(rec.superseded_atlas_commits.is_empty());
        assert_eq!(rec.pending_commit.map(|c| c.frame_seq), Some(12));
        assert_eq!(client.frame_dones, vec![(0, 10), (1, 11)]);
        client.frame_dones.clear();

        // 5. Retain Commit 12 by superseding with Commit 13 (slot 1), then re-attach a ring:
        //    `attach_ring` must drain `superseded_atlas_commits` and emit Commit 12's `frame_done`.
        panel.commit_frame(1, 13, 0, 0, 0, 2048, 128, 0, 255, 0);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(client.frame_dones.is_empty());
        let writer2 = ShmRingWriter::create("shell-bounds-test-2", layout).expect("writer2");
        panel.attach_ring(writer2.as_fd(), writer2.byte_size_u32());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let rec = state.shell.panels().next().expect("panel record");
        assert!(rec.superseded_atlas_commits.is_empty());
        assert_eq!(client.frame_dones, vec![(0, 12)]);
    }

    #[test]
    fn capture_overlay_stacks_above_launcher_and_modal_regardless_of_creation_order() {
        use kylver_core::Size;
        use kylver_protocol::wayland::client::{
            kylver_shell_manager_v1::{
                KeyboardInteractivity as ClientKb, KylverShellManagerV1 as ClientMgr,
                PanelLayer as ClientLayer, PanelRole as ClientRole,
            },
            kylver_shell_panel_v1::KylverShellPanelV1 as ClientPanel,
        };
        use smithay::reexports::wayland_server::Display;
        use wayland_client::{
            Connection, Dispatch as ClientDispatch, QueueHandle,
            protocol::{wl_compositor::WlCompositor, wl_registry::WlRegistry, wl_surface},
        };

        #[derive(Default)]
        struct StackingClient {
            compositor: Option<WlCompositor>,
            manager: Option<ClientMgr>,
        }

        impl ClientDispatch<WlRegistry, ()> for StackingClient {
            fn event(
                state: &mut Self,
                registry: &WlRegistry,
                event: wayland_client::protocol::wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wayland_client::protocol::wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind::<WlCompositor, _, _>(
                                name,
                                version.min(6),
                                qh,
                                (),
                            ));
                        }
                        "kylver_shell_manager_v1" => {
                            state.manager = Some(registry.bind::<ClientMgr, _, _>(
                                name,
                                version.min(4),
                                qh,
                                (),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        wayland_client::delegate_noop!(StackingClient: ignore WlCompositor);
        wayland_client::delegate_noop!(StackingClient: ignore wl_surface::WlSurface);
        wayland_client::delegate_noop!(StackingClient: ignore ClientMgr);
        wayland_client::delegate_noop!(StackingClient: ignore ClientPanel);

        fn pump(
            display: &mut Display<KylverState>,
            state: &mut KylverState,
            conn: &Connection,
            queue: &mut wayland_client::EventQueue<StackingClient>,
            client: &mut StackingClient,
        ) {
            for _ in 0..8 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("server dispatch");
                display.flush_clients().expect("server flush");
                let _ = queue.dispatch_pending(client);
                if let Some(guard) = conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = queue.dispatch_pending(client);
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-capture-stacking-test".to_owned(),
            Size::new(1280, 720),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell");

        let conn = Connection::from_socket(client_sock).expect("connect shell");
        let mut queue = conn.new_event_queue::<StackingClient>();
        let qh = queue.handle();
        let mut client = StackingClient::default();
        let _registry = conn.display().get_registry(&qh, ());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let manager = client.manager.clone().expect("kylver_shell_manager_v1");

        // Deliberately mount `capture-overlay` and `capture-hud` FIRST so they receive LOWER
        // `PanelId`s than `launcher`, `luau-modal`, and `luau-panel`.
        let cap_overlay_surf = compositor.create_surface(&qh, ());
        let cap_overlay = manager.create_panel(
            &cap_overlay_surf,
            None,
            ClientRole::Modal,
            ClientLayer::Overlay,
            crate::capture::CAPTURE_OVERLAY_PANEL_KEY.to_owned(),
            &qh,
            (),
        );
        cap_overlay.set_geometry(0, 0, 1280, 720);

        let cap_hud_surf = compositor.create_surface(&qh, ());
        let cap_hud = manager.create_panel(
            &cap_hud_surf,
            None,
            ClientRole::Hud,
            ClientLayer::Overlay,
            crate::capture::CAPTURE_HUD_PANEL_KEY.to_owned(),
            &qh,
            (),
        );
        cap_hud.set_geometry(0, 0, 1280, 720);

        let launcher_surf = compositor.create_surface(&qh, ());
        let launcher = manager.create_panel(
            &launcher_surf,
            None,
            ClientRole::Launcher,
            ClientLayer::Overlay,
            "launcher".to_owned(),
            &qh,
            (),
        );
        launcher.set_geometry(0, 0, 1280, 720);

        let modal_surf = compositor.create_surface(&qh, ());
        let modal = manager.create_panel(
            &modal_surf,
            None,
            ClientRole::Modal,
            ClientLayer::Overlay,
            "luau-modal".to_owned(),
            &qh,
            (),
        );
        modal.set_geometry(0, 0, 1280, 720);

        let popup_surf = compositor.create_surface(&qh, ());
        let popup = manager.create_panel(
            &popup_surf,
            None,
            ClientRole::Panel,
            ClientLayer::Top,
            "luau-panel".to_owned(),
            &qh,
            (),
        );
        popup.set_geometry(0, 0, 1280, 720);

        // Open Start Menu + bar popup + modal + capture-hud + capture-overlay simultaneously.
        launcher.set_keyboard_interactivity(ClientKb::Exclusive);
        launcher.set_visible(1);
        modal.set_keyboard_interactivity(ClientKb::Exclusive);
        modal.set_visible(1);
        popup.set_keyboard_interactivity(ClientKb::OnDemand);
        popup.set_visible(1);
        cap_hud.set_keyboard_interactivity(ClientKb::None);
        cap_hud.set_visible(1);
        cap_overlay.set_keyboard_interactivity(ClientKb::Exclusive);
        cap_overlay.set_visible(1);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let keys_front_to_back: Vec<&str> = state
            .shell
            .visible_panels_front_to_back()
            .into_iter()
            .map(|p| p.panel_key.as_str())
            .collect();
        assert_eq!(
            keys_front_to_back,
            vec![
                crate::capture::CAPTURE_OVERLAY_PANEL_KEY,
                crate::capture::CAPTURE_HUD_PANEL_KEY,
                "luau-modal",
                "launcher",
                "luau-panel",
            ],
            "capture-overlay and capture-hud must stack strictly above launcher/modal/popup regardless of PanelId"
        );

        let cap_overlay_server_surf = state
            .shell
            .panels()
            .find(|p| p.panel_key == crate::capture::CAPTURE_OVERLAY_PANEL_KEY)
            .expect("capture-overlay record")
            .surface
            .clone();
        let launcher_server_surf = state
            .shell
            .panels()
            .find(|p| p.panel_key == "launcher")
            .expect("launcher record")
            .surface
            .clone();

        assert_eq!(
            state.shell.exclusive_keyboard_surface(),
            Some(cap_overlay_server_surf.clone()),
            "capture-overlay must win exclusive_keyboard_surface over higher-ID launcher/modal"
        );
        assert_eq!(
            state.keyboard.current_focus(),
            Some(crate::focus::FocusTarget::ShellPanel(
                cap_overlay_server_surf.clone()
            )),
            "seat keyboard focus must move onto capture-overlay"
        );

        state.pointer_location = (400.0, 300.0).into();
        assert_eq!(
            state.shell_panel_under_pointer().map(|(target, _)| target),
            Some(crate::focus::FocusTarget::ShellPanel(
                cap_overlay_server_surf
            )),
            "pointer hit-testing must hit capture-overlay above launcher and modal"
        );

        // Closing capture-overlay (and modal) restores keyboard & pointer focus cleanly to launcher.
        cap_overlay.set_keyboard_interactivity(ClientKb::None);
        cap_overlay.set_visible(0);
        modal.set_keyboard_interactivity(ClientKb::None);
        modal.set_visible(0);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert_eq!(
            state.shell.exclusive_keyboard_surface(),
            Some(launcher_server_surf.clone()),
            "exclusive keyboard focus must return cleanly to Start Menu after capture closes"
        );
        assert_eq!(
            state.keyboard.current_focus(),
            Some(crate::focus::FocusTarget::ShellPanel(
                launcher_server_surf.clone()
            )),
            "seat keyboard focus must return cleanly to Start Menu after capture closes"
        );
        assert_eq!(
            state.shell_panel_under_pointer().map(|(target, _)| target),
            Some(crate::focus::FocusTarget::ShellPanel(launcher_server_surf)),
            "pointer hit-testing must return to Start Menu after capture closes"
        );

        // Closing Start Menu leaves no stuck exclusive keyboard focus.
        launcher.set_keyboard_interactivity(ClientKb::None);
        launcher.set_visible(0);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.shell.exclusive_keyboard_surface(), None);
        assert_eq!(state.keyboard.current_focus(), None);
    }

    #[test]
    fn shell_panel_hit_testing_honors_wl_surface_input_region() {
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;

        use kylver_core::Size;
        use kylver_protocol::wayland::client::{
            kylver_shell_manager_v1::{
                KylverShellManagerV1 as ClientMgr, PanelLayer as ClientLayer,
                PanelRole as ClientRole,
            },
            kylver_shell_panel_v1::KylverShellPanelV1 as ClientPanel,
        };
        use smithay::reexports::wayland_server::Display;
        use wayland_client::protocol::{
            wl_compositor::WlCompositor, wl_region::WlRegion, wl_registry, wl_surface,
        };
        use wayland_client::{Connection, Dispatch, QueueHandle};

        #[derive(Default)]
        struct InputRegionClient {
            compositor: Option<WlCompositor>,
            manager: Option<ClientMgr>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for InputRegionClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind::<WlCompositor, _, _>(
                                name,
                                version.min(6),
                                qh,
                                (),
                            ));
                        }
                        "kylver_shell_manager_v1" => {
                            state.manager = Some(registry.bind::<ClientMgr, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        wayland_client::delegate_noop!(InputRegionClient: ignore WlCompositor);
        wayland_client::delegate_noop!(InputRegionClient: ignore wl_surface::WlSurface);
        wayland_client::delegate_noop!(InputRegionClient: ignore WlRegion);
        wayland_client::delegate_noop!(InputRegionClient: ignore ClientMgr);
        wayland_client::delegate_noop!(InputRegionClient: ignore ClientPanel);

        fn pump(
            display: &mut Display<KylverState>,
            state: &mut KylverState,
            conn: &Connection,
            queue: &mut wayland_client::EventQueue<InputRegionClient>,
            client: &mut InputRegionClient,
        ) {
            for _ in 0..8 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("server dispatch");
                display.flush_clients().expect("server flush");
                let _ = queue.dispatch_pending(client);
                if let Some(guard) = conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = queue.dispatch_pending(client);
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-panel-input-region-test".to_owned(),
            Size::new(1280, 720),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell");

        let conn = Connection::from_socket(client_sock).expect("connect shell");
        let mut queue = conn.new_event_queue::<InputRegionClient>();
        let qh = queue.handle();
        let mut client = InputRegionClient::default();
        let _registry = conn.display().get_registry(&qh, ());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let manager = client.manager.clone().expect("kylver_shell_manager_v1");

        // Docked top bar `(0, 0, 1280, 32)`.
        let bar_surf = compositor.create_surface(&qh, ());
        let bar = manager.create_panel(
            &bar_surf,
            None,
            ClientRole::Bar,
            ClientLayer::Bar,
            "bar:HEADLESS-1".to_owned(),
            &qh,
            (),
        );
        bar.set_geometry(0, 0, 1280, 32);
        bar.set_visible(1);

        // Full-screen Overlay notification toast surface `(0, 0, 1280, 720)`.
        let toast_surf = compositor.create_surface(&qh, ());
        let toast = manager.create_panel(
            &toast_surf,
            None,
            ClientRole::Notification,
            ClientLayer::Overlay,
            "notifications-toast".to_owned(),
            &qh,
            (),
        );
        toast.set_geometry(0, 0, 1280, 720);
        toast.set_visible(1);

        // Offset Top panel `(100, 100, 300, 200)` with a surface-local input region `(20, 30, 100, 50)`
        // corresponding to output-local `(120..220, 130..180)`.
        let offset_surf = compositor.create_surface(&qh, ());
        let offset_panel = manager.create_panel(
            &offset_surf,
            None,
            ClientRole::Panel,
            ClientLayer::Top,
            "offset-panel".to_owned(),
            &qh,
            (),
        );
        offset_panel.set_geometry(100, 100, 300, 200);
        let offset_region = compositor.create_region(&qh, ());
        offset_region.add(20, 30, 100, 50);
        offset_surf.set_input_region(Some(&offset_region));
        offset_surf.commit();
        offset_region.destroy();
        offset_panel.set_visible(1);

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let bar_server_surf = state
            .shell
            .panels()
            .find(|p| p.panel_key == "bar:HEADLESS-1")
            .expect("bar record")
            .surface
            .clone();
        let toast_server_surf = state
            .shell
            .panels()
            .find(|p| p.panel_key == "notifications-toast")
            .expect("toast record")
            .surface
            .clone();
        let offset_server_surf = state
            .shell
            .panels()
            .find(|p| p.panel_key == "offset-panel")
            .expect("offset-panel record")
            .surface
            .clone();

        // 1. Before setting an input region (`None`), Wayland default intercepts everywhere.
        state.pointer_location = (500.0, 400.0).into();
        assert_eq!(
            state.shell_panel_under_pointer().map(|(t, _)| t),
            Some(crate::focus::FocusTarget::ShellPanel(
                toast_server_surf.clone()
            ))
        );

        // 2. Empty wl_region makes full-screen notification overlay completely click-through.
        let empty = compositor.create_region(&qh, ());
        toast_surf.set_input_region(Some(&empty));
        toast_surf.commit();
        empty.destroy();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        state.pointer_location = (500.0, 400.0).into();
        assert_eq!(state.shell_panel_under_pointer(), None);
        state.pointer_location = (200.0, 16.0).into();
        assert_eq!(
            state.shell_panel_under_pointer().map(|(t, _)| t),
            Some(crate::focus::FocusTarget::ShellPanel(
                bar_server_surf.clone()
            ))
        );

        // 3. Bounded 2-card toast input region: cards hit toast; gap, bar, desktop, and offset
        //    panel pass straight through the Overlay notification surface.
        let cards = compositor.create_region(&qh, ());
        cards.add(886, 52, 380, 90);
        cards.add(886, 152, 380, 90);
        toast_surf.set_input_region(Some(&cards));
        toast_surf.commit();
        cards.destroy();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        // Inside toast card 1 & card 2 -> hits notifications-toast.
        for pt in [
            (886.0, 52.0),
            (1050.0, 95.0),
            (1265.9, 141.9),
            (950.0, 190.0),
        ] {
            state.pointer_location = pt.into();
            assert_eq!(
                state.shell_panel_under_pointer().map(|(t, _)| t),
                Some(crate::focus::FocusTarget::ShellPanel(
                    toast_server_surf.clone()
                )),
                "point {pt:?} inside toast card must hit notifications-toast"
            );
        }
        // Gap between toast cards `(y = 142..152)` & desktop outside cards -> passes through!
        for pt in [
            (950.0, 146.0),
            (885.9, 90.0),
            (1266.0, 90.0),
            (500.0, 400.0),
        ] {
            state.pointer_location = pt.into();
            assert_eq!(
                state.shell_panel_under_pointer(),
                None,
                "point {pt:?} outside toast cards must pass through"
            );
        }
        // Bar behind notification overlay remains interactive.
        state.pointer_location = (200.0, 16.0).into();
        assert_eq!(
            state.shell_panel_under_pointer().map(|(t, _)| t),
            Some(crate::focus::FocusTarget::ShellPanel(bar_server_surf))
        );

        // 4. Offset panel translates output-local point to surface-local before checking input_region.
        state.pointer_location = (150.0, 150.0).into();
        assert_eq!(
            state.shell_panel_under_pointer().map(|(t, _)| t),
            Some(crate::focus::FocusTarget::ShellPanel(offset_server_surf)),
            "point inside offset panel's surface-local input region must hit offset-panel"
        );
        state.pointer_location = (110.0, 110.0).into();
        assert_eq!(
            state.shell_panel_under_pointer(),
            None,
            "point inside offset panel geometry but outside its input region must pass through"
        );

        // 5. Resetting input_region to None restores full-geometry hit-testing.
        toast_surf.set_input_region(None);
        toast_surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        state.pointer_location = (500.0, 400.0).into();
        assert_eq!(
            state.shell_panel_under_pointer().map(|(t, _)| t),
            Some(crate::focus::FocusTarget::ShellPanel(toast_server_surf))
        );
    }
}
